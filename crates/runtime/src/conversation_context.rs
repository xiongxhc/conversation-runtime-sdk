use std::sync::Arc;

use conversation_memory::MemoryContextProvider;
use conversation_model_adapters::today;
use conversation_protocol::{
    ConversationContextExchange, ConversationMode, ExecutionLocation, GenerationId, PersonaProfile,
    RuntimeError, RuntimeErrorKind, RuntimeStage, SessionId, SpeakerTag, TurnId,
};
use tokio::sync::Mutex;

use crate::{ConversationQualityController, ResolvedConversationQuality};

#[derive(Clone)]
pub struct ConversationContext {
    lifecycle: Arc<Mutex<ConversationLifecycle>>,
    quality: Arc<Mutex<ConversationQualityController>>,
    memory: Option<Arc<dyn MemoryContextProvider>>,
    speaker_identity: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConversationTurnSource {
    Text,
    Voice { session_id: SessionId },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConversationTurnIdentity {
    turn_id: TurnId,
    generation_id: GenerationId,
}

impl ConversationTurnIdentity {
    pub const fn turn_id(self) -> TurnId {
        self.turn_id
    }

    pub const fn generation_id(self) -> GenerationId {
        self.generation_id
    }
}

pub struct PreparedConversationTurn {
    identity: ConversationTurnIdentity,
    transcript: String,
    resolved: ResolvedConversationQuality,
}

impl PreparedConversationTurn {
    pub const fn identity(&self) -> ConversationTurnIdentity {
        self.identity
    }

    pub fn resolved(&self) -> &ResolvedConversationQuality {
        &self.resolved
    }

    pub(crate) fn transcript(&self) -> &str {
        &self.transcript
    }

    /// The guidance for this turn, with the day it is.
    pub(crate) fn turn_guidance(&self) -> String {
        format!("{} Today is {}.", self.resolved.turn_guidance(), today())
    }
}

#[derive(Default)]
struct ConversationLifecycle {
    sequence: u64,
    active: Option<ActiveConversationTurn>,
    last_seed: Option<AppliedContextSeed>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct AppliedContextSeed {
    operation_id: String,
    exchanges: Vec<ConversationContextExchange>,
}

struct ActiveConversationTurn {
    identity: ConversationTurnIdentity,
    _source: ConversationTurnSource,
    finalizing: bool,
}

impl ConversationContext {
    pub fn new(quality: ConversationQualityController) -> Self {
        Self {
            lifecycle: Arc::new(Mutex::new(ConversationLifecycle::default())),
            quality: Arc::new(Mutex::new(quality)),
            memory: None,
            speaker_identity: false,
        }
    }

    /// Marks speaker identity as on. Typed turns then count as the owner speaking: they
    /// retrieve only the owner's memories.
    pub fn with_speaker_identity(mut self) -> Self {
        self.speaker_identity = true;
        self
    }

    pub const fn speaker_identity_enabled(&self) -> bool {
        self.speaker_identity
    }

    pub fn with_memory_provider(
        mut self,
        provider: Arc<dyn MemoryContextProvider>,
        language_execution: ExecutionLocation,
    ) -> Result<Self, RuntimeError> {
        if provider.execution_location() != ExecutionLocation::Local
            || language_execution != ExecutionLocation::Local
        {
            return Err(RuntimeError::new(
                RuntimeErrorKind::Configuration,
                RuntimeStage::Memory,
                "memory context requires local memory and language execution",
            ));
        }
        self.memory = Some(provider);
        Ok(self)
    }

    /// Mutates the live persona and default conversation mode, starting fresh
    /// in-session context when either value changes. Rejected while a turn is
    /// pending in the quality controller, so a mutation can never land
    /// mid-turn.
    pub async fn apply_persona(
        &self,
        persona: PersonaProfile,
        mode: ConversationMode,
    ) -> Result<(), RuntimeError> {
        let mut quality = self.quality.lock().await;
        quality.set_persona(persona, mode)
    }

    pub async fn persona_snapshot(&self) -> (PersonaProfile, ConversationMode) {
        let quality = self.quality.lock().await;
        (quality.saved_persona().clone(), quality.default_mode())
    }

    pub async fn active_turn(&self) -> Option<ConversationTurnIdentity> {
        self.lifecycle
            .lock()
            .await
            .active
            .as_ref()
            .map(|active| active.identity)
    }

    pub async fn seed_completed_history(
        &self,
        operation_id: &str,
        exchanges: &[ConversationContextExchange],
    ) -> Result<(), RuntimeError> {
        let mut lifecycle = self.lifecycle.lock().await;
        if lifecycle.active.is_some() {
            return Err(runtime_error(
                "conversation history cannot be seeded while a turn is active",
            ));
        }
        if operation_id.is_empty() || operation_id.len() > 64 {
            return Err(runtime_error(
                "context seed operation identifier must contain between 1 and 64 UTF-8 bytes",
            ));
        }
        if let Some(last_seed) = lifecycle.last_seed.as_ref() {
            if last_seed.operation_id == operation_id {
                return if last_seed.exchanges == exchanges {
                    Ok(())
                } else {
                    Err(runtime_error(
                        "context seed operation identifier was reused with different content",
                    ))
                };
            }
        }

        let mut quality = self.quality.lock().await;
        quality.replace_completed_history(exchanges)?;
        lifecycle.last_seed = Some(AppliedContextSeed {
            operation_id: operation_id.to_owned(),
            exchanges: exchanges.to_vec(),
        });
        Ok(())
    }

    pub async fn begin_turn(
        &self,
        source: ConversationTurnSource,
        transcript: impl Into<String>,
    ) -> Result<PreparedConversationTurn, RuntimeError> {
        let transcript = transcript.into();
        let identity = self.reserve_turn(source).await?;
        let resolved = {
            let mut quality = self.quality.lock().await;
            quality.resolve_turn(identity.turn_id, transcript.clone(), None)
        };

        match resolved {
            Ok(Some(resolved)) => Ok(PreparedConversationTurn {
                identity,
                transcript,
                resolved,
            }),
            Ok(None) => {
                self.release_turn(identity).await;
                Err(runtime_error(
                    "a conversation turn transcript cannot be empty",
                ))
            }
            Err(error) => {
                self.release_turn(identity).await;
                Err(error)
            }
        }
    }

    pub async fn complete_turn(
        &self,
        identity: ConversationTurnIdentity,
        assistant: impl Into<String>,
    ) -> Result<(), RuntimeError> {
        self.begin_outcome(identity, false).await?;
        let result = {
            let mut quality = self.quality.lock().await;
            quality.complete_turn(identity.turn_id, assistant)
        };
        self.finish_outcome(identity, result).await
    }

    /// Records who said a pending turn, so later turns see the tag in history.
    pub async fn label_turn(
        &self,
        identity: ConversationTurnIdentity,
        speaker: SpeakerTag,
    ) -> Result<(), RuntimeError> {
        self.quality
            .lock()
            .await
            .label_pending_turn(identity.turn_id, speaker)
    }

    /// Ends a failed turn and forgets it.
    pub async fn discard_turn(
        &self,
        identity: ConversationTurnIdentity,
    ) -> Result<(), RuntimeError> {
        self.abandon_turn(identity, |quality| quality.discard_turn(identity.turn_id))
            .await
    }

    /// Ends a turn the person cut off, remembering what they said and what they had `heard` or
    /// read of the reply.
    pub async fn interrupt_turn(
        &self,
        identity: ConversationTurnIdentity,
        heard: &str,
    ) -> Result<(), RuntimeError> {
        self.abandon_turn(identity, |quality| {
            quality.interrupt_turn(identity.turn_id, heard)
        })
        .await
    }

    async fn abandon_turn(
        &self,
        identity: ConversationTurnIdentity,
        abandon: impl FnOnce(&mut ConversationQualityController) -> Result<(), RuntimeError>,
    ) -> Result<(), RuntimeError> {
        let reclaimed = self.begin_outcome(identity, true).await?;
        let result = {
            let mut quality = self.quality.lock().await;
            let result = abandon(&mut quality);
            // A reclaimed finalization may already have consumed the pending
            // quality turn before it was interrupted; the outcome still holds.
            if reclaimed {
                result.or(Ok(()))
            } else {
                result
            }
        };
        self.finish_outcome(identity, result).await
    }

    #[doc(hidden)]
    pub async fn begin_outcome_for_test(&self, identity: ConversationTurnIdentity) {
        self.begin_outcome(identity, false)
            .await
            .expect("test turn accepts an initial outcome claim");
    }

    #[doc(hidden)]
    pub fn with_test_sequence_for_test(self, sequence: u64) -> Self {
        self.lifecycle
            .try_lock()
            .expect("new conversation context lifecycle is uncontended")
            .sequence = sequence;
        self
    }

    pub(crate) fn memory_provider(&self) -> Option<Arc<dyn MemoryContextProvider>> {
        self.memory.as_ref().map(Arc::clone)
    }

    async fn reserve_turn(
        &self,
        source: ConversationTurnSource,
    ) -> Result<ConversationTurnIdentity, RuntimeError> {
        let mut lifecycle = self.lifecycle.lock().await;
        if let Some(active) = lifecycle.active.as_ref() {
            return Err(runtime_error(format!(
                "turn {} generation {} is still active",
                active.identity.turn_id, active.identity.generation_id
            )));
        }
        let sequence = lifecycle
            .sequence
            .checked_add(1)
            .ok_or_else(|| runtime_error("conversation turn sequence overflow"))?;
        let identity = ConversationTurnIdentity {
            turn_id: TurnId::new(sequence),
            generation_id: GenerationId::new(sequence),
        };
        lifecycle.sequence = sequence;
        lifecycle.active = Some(ActiveConversationTurn {
            identity,
            _source: source,
            finalizing: false,
        });
        Ok(identity)
    }

    /// Claims the active turn for finalization. With `reclaim_interrupted`, a
    /// turn already marked finalizing is reclaimed instead of rejected — so a
    /// discard can recover a finalization whose task was aborted between
    /// `begin_outcome` and `finish_outcome` — and `Ok(true)` reports the
    /// reclaim.
    async fn begin_outcome(
        &self,
        identity: ConversationTurnIdentity,
        reclaim_interrupted: bool,
    ) -> Result<bool, RuntimeError> {
        let mut lifecycle = self.lifecycle.lock().await;
        match lifecycle.active.as_mut() {
            Some(active) if active.identity == identity && !active.finalizing => {
                active.finalizing = true;
                Ok(false)
            }
            Some(active) if active.identity == identity && reclaim_interrupted => Ok(true),
            Some(active) if active.identity == identity => Err(runtime_error(
                "conversation turn outcome is already being finalized",
            )),
            Some(active) => Err(runtime_error(format!(
                "turn {} generation {} is active, not turn {} generation {}",
                active.identity.turn_id,
                active.identity.generation_id,
                identity.turn_id,
                identity.generation_id
            ))),
            None => Err(runtime_error("there is no active conversation turn")),
        }
    }

    async fn finish_outcome(
        &self,
        identity: ConversationTurnIdentity,
        result: Result<(), RuntimeError>,
    ) -> Result<(), RuntimeError> {
        let mut lifecycle = self.lifecycle.lock().await;
        match result {
            Ok(()) => {
                if lifecycle
                    .active
                    .as_ref()
                    .is_some_and(|active| active.identity == identity && active.finalizing)
                {
                    lifecycle.active = None;
                    Ok(())
                } else {
                    Err(runtime_error(
                        "conversation turn ownership changed during finalization",
                    ))
                }
            }
            Err(error) => {
                if lifecycle
                    .active
                    .as_ref()
                    .is_some_and(|active| active.identity == identity)
                {
                    lifecycle.active = None;
                }
                Err(error)
            }
        }
    }

    async fn release_turn(&self, identity: ConversationTurnIdentity) {
        let mut lifecycle = self.lifecycle.lock().await;
        if lifecycle
            .active
            .as_ref()
            .is_some_and(|active| active.identity == identity)
        {
            lifecycle.active = None;
        }
    }
}

fn runtime_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::new(
        RuntimeErrorKind::InvalidState,
        RuntimeStage::Runtime,
        message,
    )
}
