use std::sync::Arc;

use conversation_model_adapters::{
    AdapterError, GenerationLanguageModel, GenerationLanguageRequest, GenerationTextDelta,
    MockContinuousAudioOutput, MockStreamingSpeechSynthesizer,
};
use conversation_protocol::{
    ConversationContextExchange, ConversationMode, ConversationRole, GenerationId, PersonaProfile,
    ResponseControls, RuntimeErrorKind, RuntimeEvent, RuntimeStage, TurnId,
};
use conversation_runtime::{
    ConversationContext, ConversationQualityController, ConversationTurnSource,
    StreamingTurnEventStream, StreamingTurnRuntime,
};
use tokio::sync::{mpsc, Barrier, Notify};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn context_allocates_monotonic_ids_and_rejects_a_second_active_turn() {
    let context = ConversationContext::new(quality());

    let first = context
        .begin_turn(ConversationTurnSource::Text, "first")
        .await
        .unwrap();
    assert_eq!(first.identity().turn_id(), TurnId::new(1));
    assert_eq!(first.identity().generation_id(), GenerationId::new(1));
    assert!(context
        .begin_turn(ConversationTurnSource::Text, "second")
        .await
        .is_err());

    context
        .complete_turn(first.identity(), "answer")
        .await
        .unwrap();

    let second = context
        .begin_turn(ConversationTurnSource::Text, "second")
        .await
        .unwrap();
    assert_eq!(second.identity().turn_id(), TurnId::new(2));
    assert_eq!(second.identity().generation_id(), GenerationId::new(2));
}

#[tokio::test]
async fn failed_turns_are_forgotten_and_interrupted_ones_keep_what_was_heard() {
    let context = ConversationContext::new(quality());

    let failed = context
        .begin_turn(ConversationTurnSource::Text, "failed user text")
        .await
        .unwrap();
    context.discard_turn(failed.identity()).await.unwrap();

    let cancelled = context
        .begin_turn(ConversationTurnSource::Text, "cancelled user text")
        .await
        .unwrap();
    context
        .interrupt_turn(cancelled.identity(), "heard part")
        .await
        .unwrap();

    let completed = context
        .begin_turn(ConversationTurnSource::Text, "completed user text")
        .await
        .unwrap();
    context
        .complete_turn(completed.identity(), "completed assistant text")
        .await
        .unwrap();

    let next = context
        .begin_turn(ConversationTurnSource::Text, "next user text")
        .await
        .unwrap();
    let history = next.resolved().history_messages();
    let history = history
        .iter()
        .map(|message| (message.role(), message.text()))
        .collect::<Vec<_>>();
    assert_eq!(
        history,
        [
            (ConversationRole::User, "cancelled user text"),
            (ConversationRole::Assistant, "heard part…"),
            (ConversationRole::User, "completed user text"),
            (ConversationRole::Assistant, "completed assistant text"),
        ]
    );
}

#[tokio::test]
async fn sequence_overflow_returns_a_typed_error_without_reserving_a_turn() {
    let context = ConversationContext::new(quality()).with_test_sequence_for_test(u64::MAX);

    let error = context
        .begin_turn(ConversationTurnSource::Text, "overflow")
        .await
        .err()
        .expect("sequence overflow should reject turn allocation");

    assert_eq!(error.kind(), RuntimeErrorKind::InvalidState);
    assert_eq!(error.stage(), RuntimeStage::Runtime);
    assert_eq!(context.active_turn().await, None);
}

#[tokio::test]
async fn discard_reclaims_an_interrupted_finalization() {
    let context = ConversationContext::new(quality());
    let turn = context
        .begin_turn(ConversationTurnSource::Text, "interrupted finalization")
        .await
        .unwrap();
    context.begin_outcome_for_test(turn.identity()).await;

    let error = context
        .complete_turn(turn.identity(), "late answer")
        .await
        .unwrap_err();
    assert_eq!(
        error.message(),
        "conversation turn outcome is already being finalized"
    );

    context.interrupt_turn(turn.identity(), "").await.unwrap();
    assert_eq!(context.active_turn().await, None);

    let next = context
        .begin_turn(ConversationTurnSource::Text, "next")
        .await
        .unwrap();
    assert_eq!(next.identity().turn_id(), TurnId::new(2));
    context.discard_turn(next.identity()).await.unwrap();
}

#[tokio::test]
async fn failed_completion_releases_the_context_for_a_new_turn() {
    let context = ConversationContext::new(quality());
    let first = context
        .begin_turn(ConversationTurnSource::Text, "first")
        .await
        .unwrap();

    assert!(context.complete_turn(first.identity(), "").await.is_err());
    assert_eq!(context.active_turn().await, None);

    let second = context
        .begin_turn(ConversationTurnSource::Text, "second")
        .await
        .unwrap();
    assert_eq!(second.identity().turn_id(), TurnId::new(2));
}

#[tokio::test]
async fn text_and_voice_starts_admit_only_one_context_claimant() {
    let context = ConversationContext::new(quality());
    let barrier = Arc::new(Barrier::new(3));

    let text_attempt = {
        let context = context.clone();
        let barrier = barrier.clone();
        tokio::spawn(async move {
            barrier.wait().await;
            context
                .begin_turn(ConversationTurnSource::Text, "typed")
                .await
        })
    };
    let voice_attempt = {
        let context = context.clone();
        let barrier = barrier.clone();
        tokio::spawn(async move {
            barrier.wait().await;
            context
                .begin_turn(
                    ConversationTurnSource::Voice {
                        session_id: conversation_protocol::SessionId::new(1),
                    },
                    "spoken",
                )
                .await
        })
    };

    barrier.wait().await;
    let text_result = text_attempt.await.unwrap();
    let voice_result = voice_attempt.await.unwrap();

    let successful_claim = match (text_result, voice_result) {
        (Ok(text), Err(error)) | (Err(error), Ok(text)) => {
            assert_eq!(error.kind(), RuntimeErrorKind::InvalidState);
            text
        }
        (Ok(_), Ok(_)) => panic!("both text and voice claims succeeded"),
        (Err(text_error), Err(voice_error)) => {
            panic!("both text and voice claims failed: {text_error:?}, {voice_error:?}")
        }
    };

    assert_eq!(successful_claim.identity().turn_id(), TurnId::new(1));
    assert_eq!(
        successful_claim.identity().generation_id(),
        GenerationId::new(1)
    );
    assert_eq!(
        context.active_turn().await,
        Some(successful_claim.identity())
    );

    context
        .discard_turn(successful_claim.identity())
        .await
        .unwrap();
    assert_eq!(context.active_turn().await, None);

    let next_claim = context
        .begin_turn(ConversationTurnSource::Text, "next")
        .await
        .unwrap();
    assert_eq!(next_claim.identity().turn_id(), TurnId::new(2));
    assert_eq!(next_claim.identity().generation_id(), GenerationId::new(2));
    context.discard_turn(next_claim.identity()).await.unwrap();
}

#[tokio::test]
async fn words_spoken_before_a_cancelled_reply_reach_a_later_typed_turn() {
    let context = ConversationContext::new(quality());
    let language = Arc::new(BlockingLanguage::default());
    let runtime = StreamingTurnRuntime::new(
        context.clone(),
        language.clone(),
        Arc::new(MockStreamingSpeechSynthesizer::new([])),
        Arc::new(MockContinuousAudioOutput::new()),
    );
    let mut voice = runtime
        .start_turn(
            ConversationTurnSource::Voice {
                session_id: conversation_protocol::SessionId::new(1),
            },
            "spoken but cancelled",
        )
        .await
        .unwrap();
    let identity = voice.identity();
    language.started.notified().await;
    runtime
        .interrupt(identity.turn_id(), identity.generation_id())
        .await
        .unwrap();
    let events = drain(&mut voice).await;
    assert!(events
        .iter()
        .any(|event| matches!(event, RuntimeEvent::TurnCancelled { .. })));
    assert_eq!(context.active_turn().await, None);

    let text = context
        .begin_turn(ConversationTurnSource::Text, "typed after cancellation")
        .await
        .unwrap();
    let history = text.resolved().history_messages();
    assert_eq!(history[0].text(), "spoken but cancelled");
    assert_eq!(history[1].text(), "…", "no part of the reply was heard");
    context.discard_turn(text.identity()).await.unwrap();
}

#[tokio::test]
async fn apply_persona_round_trips_through_persona_snapshot() {
    let context = ConversationContext::new(quality());

    let (initial_persona, initial_mode) = context.persona_snapshot().await;
    assert_eq!(initial_persona, PersonaProfile::default());
    assert_eq!(initial_mode, ConversationMode::DirectAnswer);

    let new_persona = PersonaProfile::new(
        conversation_protocol::PersonaLevel::new(15).unwrap(),
        conversation_protocol::PersonaLevel::new(15).unwrap(),
        conversation_protocol::PersonaLevel::new(15).unwrap(),
        conversation_protocol::PersonaLevel::new(15).unwrap(),
        conversation_protocol::PersonaLevel::new(15).unwrap(),
        conversation_protocol::PersonaLevel::new(15).unwrap(),
        conversation_protocol::PersonaLevel::new(75).unwrap(),
        conversation_protocol::PersonaLevel::new(15).unwrap(),
    );
    context
        .apply_persona(new_persona.clone(), ConversationMode::Companionship)
        .await
        .unwrap();

    let (snapshot_persona, snapshot_mode) = context.persona_snapshot().await;
    assert_eq!(snapshot_persona, new_persona);
    assert_eq!(snapshot_mode, ConversationMode::Companionship);
}

#[tokio::test]
async fn apply_persona_is_rejected_while_a_turn_is_active() {
    let context = ConversationContext::new(quality());
    let turn = context
        .begin_turn(ConversationTurnSource::Text, "pending")
        .await
        .unwrap();

    let error = context
        .apply_persona(PersonaProfile::default(), ConversationMode::Brainstorming)
        .await
        .unwrap_err();
    assert!(error.message().contains("pending"));

    context.discard_turn(turn.identity()).await.unwrap();
    context
        .apply_persona(PersonaProfile::default(), ConversationMode::Brainstorming)
        .await
        .unwrap();
}

#[tokio::test]
async fn context_seed_is_idempotent_only_for_the_last_operation_and_same_content() {
    let context = ConversationContext::new(quality());
    let original = [ConversationContextExchange::new("seed user", "seed assistant").unwrap()];

    context
        .seed_completed_history("continue-1", &original)
        .await
        .unwrap();
    context
        .seed_completed_history("continue-1", &original)
        .await
        .unwrap();

    let conflicting = [ConversationContextExchange::new("other user", "other assistant").unwrap()];
    let error = context
        .seed_completed_history("continue-1", &conflicting)
        .await
        .unwrap_err();
    assert!(error.message().contains("operation"));

    let next = context
        .begin_turn(ConversationTurnSource::Text, "live user")
        .await
        .unwrap();
    let history = next.resolved().history_messages();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].text(), "seed user");
    assert_eq!(history[1].text(), "seed assistant");
    context.discard_turn(next.identity()).await.unwrap();

    context
        .seed_completed_history("continue-2", &conflicting)
        .await
        .unwrap();
    let after_new_operation = context
        .begin_turn(ConversationTurnSource::Text, "next live user")
        .await
        .unwrap();
    let history = after_new_operation.resolved().history_messages();
    assert_eq!(history[0].text(), "other user");
    assert_eq!(history[1].text(), "other assistant");
}

#[tokio::test]
async fn context_seed_rejects_active_turn_and_preserves_persona_history_and_sequence() {
    let context = ConversationContext::new(quality());
    let first = context
        .begin_turn(ConversationTurnSource::Text, "existing user")
        .await
        .unwrap();
    context
        .complete_turn(first.identity(), "existing assistant")
        .await
        .unwrap();
    let active = context
        .begin_turn(ConversationTurnSource::Text, "active user")
        .await
        .unwrap();
    let (persona, mode) = context.persona_snapshot().await;

    let seed = [ConversationContextExchange::new("seed user", "seed assistant").unwrap()];
    let error = context
        .seed_completed_history("continue-active", &seed)
        .await
        .unwrap_err();
    assert!(error.message().contains("active"));
    assert_eq!(context.persona_snapshot().await, (persona, mode));

    context
        .complete_turn(active.identity(), "active assistant")
        .await
        .unwrap();
    context
        .seed_completed_history("continue-idle", &seed)
        .await
        .unwrap();
    let next = context
        .begin_turn(ConversationTurnSource::Text, "post-seed user")
        .await
        .unwrap();
    assert_eq!(next.identity().turn_id(), TurnId::new(3));
    assert_eq!(next.identity().generation_id(), GenerationId::new(3));
    let history = next.resolved().history_messages();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].text(), "seed user");
    assert_eq!(history[1].text(), "seed assistant");
}

#[derive(Default)]
struct BlockingLanguage {
    started: Arc<Notify>,
}

impl GenerationLanguageModel for BlockingLanguage {
    fn stream(
        &self,
        _request: GenerationLanguageRequest,
        cancellation: CancellationToken,
    ) -> mpsc::Receiver<Result<GenerationTextDelta, AdapterError>> {
        let (sender, receiver) = mpsc::channel(1);
        let started = Arc::clone(&self.started);
        tokio::spawn(async move {
            started.notify_one();
            cancellation.cancelled().await;
            drop(sender);
        });
        receiver
    }
}

async fn drain(stream: &mut StreamingTurnEventStream) -> Vec<RuntimeEvent> {
    let mut events = Vec::new();
    while let Some(event) = stream.recv().await {
        events.push(event);
    }
    events
}

fn quality() -> ConversationQualityController {
    ConversationQualityController::new(
        PersonaProfile::default(),
        ResponseControls::default(),
        ConversationMode::DirectAnswer,
    )
}
