use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::future::{pending, Future};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use conversation_model_adapters::{
    AdapterError, CaptureEvent, FinalizedUtterance, GenerationLanguageModel, PlaybackReceipt,
    RecognitionEvent, StreamingSpeechSynthesizer, VoiceCaptureControl, VoiceInputEvent,
    VoiceIoFactory, VoiceIoSession,
};
use conversation_protocol::{
    ConversationContextExchange, GenerationId, PlaybackState, PrivacySummary, RecordingLimit,
    RecordingLimitState, RecoveryDisposition, RuntimeError, RuntimeErrorKind, RuntimeEvent,
    RuntimeStage, RuntimeTimingMilestone, SessionId, TurnId, UnixTimestampMillis, VoiceActivity,
    VoiceResponseMode, VoiceSessionEvent, VoiceSessionPolicy, VoiceTimingMilestone,
};
use tokio::sync::{mpsc, oneshot, watch, Mutex};
use tokio::task::{JoinError, JoinHandle};
use tokio_util::sync::CancellationToken;

use crate::recording_safety::{CaptureHealthMonitor, CaptureHealthReport};
use crate::session_recording::SessionRecorder;
use crate::transcript_cleanup::{
    clean_final_transcript, TranscriptCleanup, TranscriptCleanupCounters, TranscriptCleanupStats,
};

use crate::{
    validate_voice_policy, ConversationContext, ConversationTurnSource, SessionClock,
    SessionSpeakerIdentity, SpeakerIdentityStage, StreamingTurnEventStream, StreamingTurnRuntime,
    TurnFinalizationDeadline, TurnFinalizer, TurnVoiceRequest,
};

const SESSION_EVENT_BUFFER_SIZE: usize = 32;
const SESSION_COMMAND_BUFFER_SIZE: usize = 8;
const RELIABLE_EVENT_RESERVE: usize = 4;
const MAX_PENDING_RELIABLE_EVENTS: usize = SESSION_EVENT_BUFFER_SIZE;
/// Replies stop producing well before input does, so that speech over the reply being played is
/// still heard, and its flush still sent, while the client is behind.
const MAX_PENDING_EVENTS_FOR_REPLIES: usize = MAX_PENDING_RELIABLE_EVENTS / 2;
const MAX_PENDING_PARTIAL_SEGMENTS: usize = SESSION_EVENT_BUFFER_SIZE;
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(2);
const LATE_RECOGNITION_SETTLE_MS: u64 = 120;
/// How often a voice turn held back by a typed turn looks for the shared context to be free.
const TYPED_TURN_POLL: Duration = Duration::from_millis(50);
const MAX_PENDING_SEGMENTS: usize = 32;
/// Recorder notices are few and bounded (each limit warns and stops at most a handful of times,
/// health reports only on change or doubling), so this never fills in practice; if it did, the
/// recorder would drop a notice rather than wait on the loop.
const RECORDER_NOTICE_BUFFER_SIZE: usize = 32;
/// How often the capture recorder looks at an open capture gap.
const CAPTURE_HEALTH_TICK: Duration = Duration::from_secs(1);
/// Voice-loop input the capture recorder holds for a loop that is busy. Capture frames are never
/// held (they are recorded, not forwarded), so this bounds only recognition, activity and
/// playback events; beyond it the oldest are dropped and the loop is told once.
const MAX_UNFORWARDED_INPUT_EVENTS: usize = 256;
const DROPPED_INPUT_MESSAGE: &str = "voice input events were dropped while the session was busy";

static NEXT_RUN_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub struct VoiceSessionAdapters {
    voice_io: Arc<dyn VoiceIoFactory>,
    language_model: Arc<dyn GenerationLanguageModel>,
    speech_synthesizer: Arc<dyn StreamingSpeechSynthesizer>,
    recorder: Option<Arc<Mutex<SessionRecorder>>>,
    speaker_identity: Option<Arc<SpeakerIdentityStage>>,
    speech_by_sentence: bool,
}

impl VoiceSessionAdapters {
    pub fn new(
        voice_io: Arc<dyn VoiceIoFactory>,
        language_model: Arc<dyn GenerationLanguageModel>,
        speech_synthesizer: Arc<dyn StreamingSpeechSynthesizer>,
    ) -> Self {
        Self {
            voice_io,
            language_model,
            speech_synthesizer,
            recorder: None,
            speaker_identity: None,
            speech_by_sentence: false,
        }
    }

    /// Sends each sentence of a reply to the synthesizer as soon as it ends. For a synthesizer
    /// that makes all of its sound before sending any, this is what lets speech start early; one
    /// that streams sounds more natural with the longer stretches it gets otherwise.
    pub fn with_speech_by_sentence(mut self) -> Self {
        self.speech_by_sentence = true;
        self
    }

    /// Identifies each voice turn's speaker before memory retrieval. Starting a session
    /// refuses when its identity cannot start.
    pub fn with_speaker_identity(mut self, stage: Arc<SpeakerIdentityStage>) -> Self {
        self.speaker_identity = Some(stage);
        self
    }

    /// Records this session's capture media. The recorder is created before the session starts
    /// — that is where a missing key refuses the session — and is shared with whoever finalizes
    /// it, so a recording outlives the loop that fed it.
    pub fn with_recorder(mut self, recorder: Arc<Mutex<SessionRecorder>>) -> Self {
        self.recorder = Some(recorder);
        self
    }
}

#[derive(Clone)]
pub struct VoiceSessionRuntime {
    context: ConversationContext,
    adapters: VoiceSessionAdapters,
    active: Arc<Mutex<Option<ActiveSession>>>,
    transcript_cleanup: Arc<TranscriptCleanupCounters>,
}

#[derive(Clone)]
struct ActiveSession {
    session_id: SessionId,
    commands: mpsc::Sender<SessionCommand>,
}

impl VoiceSessionRuntime {
    pub fn new(context: ConversationContext, adapters: VoiceSessionAdapters) -> Self {
        Self {
            context,
            adapters,
            active: Arc::new(Mutex::new(None)),
            transcript_cleanup: Arc::default(),
        }
    }

    /// Content-free totals of what final-transcript cleanup removed or dropped.
    pub fn transcript_cleanup_stats(&self) -> TranscriptCleanupStats {
        self.transcript_cleanup.snapshot()
    }

    pub async fn start(
        &self,
        policy: VoiceSessionPolicy,
    ) -> Result<VoiceSessionEventStream, RuntimeError> {
        self.start_with_response_mode(policy, VoiceResponseMode::Automatic)
            .await
    }

    pub async fn start_with_response_mode(
        &self,
        policy: VoiceSessionPolicy,
        response_mode: VoiceResponseMode,
    ) -> Result<VoiceSessionEventStream, RuntimeError> {
        let privacy = validate_voice_policy(&policy)?;
        let session_id = policy.session_id();
        let mut active = self.active.lock().await;
        if let Some(current) = active.as_ref() {
            return Err(runtime_error(format!(
                "voice session {} is still active",
                current.session_id
            )));
        }

        let (event_sender, event_receiver) = mpsc::channel(SESSION_EVENT_BUFFER_SIZE);
        let (terminal_sender, terminal_receiver) = oneshot::channel();
        let (command_sender, command_receiver) = mpsc::channel(SESSION_COMMAND_BUFFER_SIZE);
        let cancellation = CancellationToken::new();
        *active = Some(ActiveSession {
            session_id,
            commands: command_sender,
        });
        drop(active);

        let active_sessions = Arc::clone(&self.active);
        let context = self.context.clone();
        let adapters = self.adapters.clone();
        let task_cancellation = cancellation.clone();
        let transcript_cleanup = Arc::clone(&self.transcript_cleanup);
        tokio::spawn(async move {
            let terminal = run_voice_session(VoiceSessionRun {
                policy,
                privacy,
                context,
                adapters,
                commands: command_receiver,
                events: event_sender,
                cancellation: task_cancellation,
                response_mode,
                transcript_cleanup,
            })
            .await;

            let mut active = active_sessions.lock().await;
            if active
                .as_ref()
                .is_some_and(|current| current.session_id == session_id)
            {
                *active = None;
            }
            drop(active);
            let _ = terminal_sender.send(terminal);
        });

        Ok(VoiceSessionEventStream {
            events: event_receiver,
            terminal: Some(terminal_receiver),
            prefetched: None,
            events_closed: false,
            cancellation,
        })
    }

    pub async fn barge_in(
        &self,
        turn_id: TurnId,
        generation_id: GenerationId,
    ) -> Result<(), RuntimeError> {
        let commands = self.active_commands().await?;
        let (completion, completed) = oneshot::channel();
        commands
            .send(SessionCommand::BargeIn {
                turn_id,
                generation_id,
                completion,
            })
            .await
            .map_err(|_| runtime_error("voice session command channel closed"))?;
        completed
            .await
            .map_err(|_| runtime_error("voice session ended before barge-in completed"))
    }

    pub async fn shutdown(&self) -> Result<(), RuntimeError> {
        let commands = self.active_commands().await?;
        let (completion, completed) = oneshot::channel();
        commands
            .send(SessionCommand::Shutdown { completion })
            .await
            .map_err(|_| runtime_error("voice session command channel closed"))?;
        completed
            .await
            .map_err(|_| runtime_error("voice session ended before shutdown completed"))
    }

    pub async fn authorize_response(
        &self,
        session_id: SessionId,
        segment_id: u64,
        context_exchanges: Vec<ConversationContextExchange>,
    ) -> Result<TurnId, RuntimeError> {
        let commands = self.active_commands().await?;
        let (completion, completed) = oneshot::channel();
        commands
            .send(SessionCommand::AuthorizeResponse {
                session_id,
                segment_id,
                context_exchanges,
                completion,
            })
            .await
            .map_err(|_| runtime_error("voice session command channel closed"))?;
        completed
            .await
            .map_err(|_| runtime_error("voice session ended before authorization completed"))?
    }

    pub async fn skip_response(
        &self,
        session_id: SessionId,
        segment_id: u64,
        reason: String,
    ) -> Result<(), RuntimeError> {
        let commands = self.active_commands().await?;
        let (completion, completed) = oneshot::channel();
        commands
            .send(SessionCommand::SkipResponse {
                session_id,
                segment_id,
                reason,
                completion,
            })
            .await
            .map_err(|_| runtime_error("voice session command channel closed"))?;
        completed
            .await
            .map_err(|_| runtime_error("voice session ended before skip completed"))?
    }

    pub async fn pause_capture(&self) -> Result<(), RuntimeError> {
        self.capture_command(true).await
    }

    pub async fn resume_capture(&self) -> Result<(), RuntimeError> {
        self.capture_command(false).await
    }

    async fn capture_command(&self, pause: bool) -> Result<(), RuntimeError> {
        let commands = self.active_commands().await?;
        let (completion, completed) = oneshot::channel();
        let command = if pause {
            SessionCommand::PauseCapture { completion }
        } else {
            SessionCommand::ResumeCapture { completion }
        };
        commands
            .send(command)
            .await
            .map_err(|_| runtime_error("voice session command channel closed"))?;
        completed
            .await
            .map_err(|_| runtime_error("voice session ended before capture control completed"))?
    }

    async fn active_commands(&self) -> Result<mpsc::Sender<SessionCommand>, RuntimeError> {
        self.active
            .lock()
            .await
            .as_ref()
            .map(|active| active.commands.clone())
            .ok_or_else(|| runtime_error("there is no active voice session"))
    }
}

pub struct VoiceSessionEventStream {
    events: mpsc::Receiver<VoiceSessionEvent>,
    terminal: Option<oneshot::Receiver<VoiceSessionEvent>>,
    prefetched: Option<VoiceSessionEvent>,
    events_closed: bool,
    cancellation: CancellationToken,
}

impl VoiceSessionEventStream {
    pub async fn recv(&mut self) -> Option<VoiceSessionEvent> {
        if let Some(event) = self.prefetched.take() {
            return Some(event);
        }
        if !self.events_closed {
            if let Some(event) = self.events.recv().await {
                return Some(event);
            }
            self.events_closed = true;
        }

        let terminal = self.terminal.as_mut()?.await.ok();
        self.terminal = None;
        terminal
    }

    /// Waits until the voice I/O and input path have actually started, while preserving the
    /// startup event for the normal event consumer. A caller can therefore avoid disclosing a
    /// credential for an asynchronously failed startup without changing event ordering.
    pub async fn wait_until_started(&mut self, session_id: SessionId) -> Result<(), RuntimeError> {
        match self.recv().await {
            Some(
                event @ VoiceSessionEvent::SessionStarted {
                    session_id: started_session_id,
                    ..
                },
            ) if started_session_id == session_id => {
                self.prefetched = Some(event);
                Ok(())
            }
            _ => Err(runtime_error("voice session did not complete startup")),
        }
    }
}

impl fmt::Debug for VoiceSessionEventStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VoiceSessionEventStream")
            .finish_non_exhaustive()
    }
}

impl Drop for VoiceSessionEventStream {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

enum SessionCommand {
    BargeIn {
        turn_id: TurnId,
        generation_id: GenerationId,
        completion: oneshot::Sender<()>,
    },
    PauseCapture {
        completion: oneshot::Sender<Result<(), RuntimeError>>,
    },
    ResumeCapture {
        completion: oneshot::Sender<Result<(), RuntimeError>>,
    },
    AuthorizeResponse {
        session_id: SessionId,
        segment_id: u64,
        context_exchanges: Vec<ConversationContextExchange>,
        completion: oneshot::Sender<Result<TurnId, RuntimeError>>,
    },
    SkipResponse {
        session_id: SessionId,
        segment_id: u64,
        reason: String,
        completion: oneshot::Sender<Result<(), RuntimeError>>,
    },
    Shutdown {
        completion: oneshot::Sender<()>,
    },
}

struct VoiceSessionRun {
    policy: VoiceSessionPolicy,
    privacy: PrivacySummary,
    context: ConversationContext,
    adapters: VoiceSessionAdapters,
    commands: mpsc::Receiver<SessionCommand>,
    events: mpsc::Sender<VoiceSessionEvent>,
    cancellation: CancellationToken,
    response_mode: VoiceResponseMode,
    transcript_cleanup: Arc<TranscriptCleanupCounters>,
}

async fn run_voice_session(run: VoiceSessionRun) -> VoiceSessionEvent {
    let VoiceSessionRun {
        policy,
        privacy,
        context,
        adapters,
        mut commands,
        events,
        cancellation,
        response_mode,
        transcript_cleanup,
    } = run;
    let session_id = policy.session_id();
    let speaker_identity = match adapters
        .speaker_identity
        .as_ref()
        .map(|stage| stage.start_session(session_id))
        .transpose()
    {
        Ok(identity) => identity,
        Err(_) => {
            return session_failure(
                session_id,
                RuntimeError::new(
                    RuntimeErrorKind::Configuration,
                    RuntimeStage::Memory,
                    "speaker identity could not start for this voice session",
                ),
            );
        }
    };
    // Where the host decides on every answer, a session may only be recorded, and then nothing at
    // all goes to the model.
    if response_mode == VoiceResponseMode::Automatic {
        adapters.language_model.prepare();
    }
    let VoiceIoSession {
        input,
        capture,
        output,
        completion,
    } = match adapters
        .voice_io
        .start(session_id, cancellation.clone())
        .await
    {
        Ok(session) => session,
        Err(error) => {
            return session_failure(session_id, voice_io_error(error));
        }
    };

    let input_events = tokio::select! {
        biased;
        shutdown = wait_for_startup_shutdown(&mut commands) => {
            cancellation.cancel();
            let cleanup_error = await_completion_cleanup(completion).await.err();
            let _ = shutdown.send(());
            return match cleanup_error {
                Some(error) => session_failure(session_id, error),
                None => VoiceSessionEvent::SessionEnded { session_id },
            };
        }
        result = input.start(session_id, cancellation.clone()) => match result {
            Ok(input_events) => input_events,
            Err(error) => {
                cancellation.cancel();
                if let Err(cleanup_error) = await_completion_cleanup(completion).await {
                    return session_failure(session_id, cleanup_error);
                }
                return session_failure(
                    session_id,
                    voice_io_error(error),
                );
            }
        }
    };

    if events
        .send(VoiceSessionEvent::SessionStarted {
            session_id,
            privacy,
        })
        .await
        .is_err()
    {
        cancellation.cancel();
        let _ = await_completion_cleanup(completion).await;
        return VoiceSessionEvent::SessionEnded { session_id };
    }

    let recorder = adapters.recorder;
    let turn_runtime = StreamingTurnRuntime::new(
        context.clone(),
        adapters.language_model,
        adapters.speech_synthesizer,
        output.clone(),
    )
    .with_speech_by_sentence(adapters.speech_by_sentence);
    VoiceLoop::new(
        policy,
        VoiceLoopDependencies {
            input_events,
            capture,
            completion,
            turn_runtime,
            commands,
            events,
            cancellation,
            recorder,
            response_mode,
            context,
            speaker_identity,
        },
    )
    .with_transcript_cleanup(transcript_cleanup)
    .run()
    .await
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum VoiceLoopState {
    Listening,
    Responding {
        turn_id: TurnId,
        generation_id: GenerationId,
    },
    Ending,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CaptureState {
    Active,
    Pausing,
    Paused,
    Resuming,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CaptureOperationKind {
    Pause,
    Resume,
}

struct PendingCaptureOperation {
    kind: CaptureOperationKind,
    cancellation: CancellationToken,
    task: JoinHandle<Result<(), AdapterError>>,
    completion: oneshot::Sender<Result<(), RuntimeError>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PlaybackLifecycle {
    AwaitingAcceptance {
        generation_id: GenerationId,
        pending_rendered: Option<PlaybackReceipt>,
    },
    Accepted {
        generation_id: GenerationId,
    },
    Rendered {
        generation_id: GenerationId,
    },
    /// The transport discarded the generation's written audio. Terminal: a later accepted
    /// or rendered signal for the same generation is stale and never reported.
    Flushed {
        generation_id: GenerationId,
    },
}

struct VoiceLoop {
    session_id: SessionId,
    /// Tells this voice session from earlier ones, which may share its session identifier,
    /// segment numbers and conversation context.
    run_id: u64,
    final_silence_ms: u64,
    final_silence: Duration,
    input: mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>,
    capture: Arc<dyn VoiceCaptureControl>,
    capture_state: CaptureState,
    capture_operation: Option<PendingCaptureOperation>,
    completion: Option<JoinHandle<Result<(), AdapterError>>>,
    turn_runtime: StreamingTurnRuntime,
    turn_events: Option<StreamingTurnEventStream>,
    commands: mpsc::Receiver<SessionCommand>,
    events: mpsc::Sender<VoiceSessionEvent>,
    cancellation: CancellationToken,
    clock: SessionClock,
    deadline: TurnFinalizationDeadline,
    finalizer: TurnFinalizer,
    state: VoiceLoopState,
    active_segment_id: Option<u64>,
    finalization_due: bool,
    reliable_events: VecDeque<VoiceSessionEvent>,
    partials: BTreeMap<u64, String>,
    playback: Option<PlaybackLifecycle>,
    /// The last ended turn whose accepted audio may still be playing. Rendered receipts are per
    /// frame, so only a flush or a newer turn's audio settles it.
    unplayed_tail: Option<GenerationId>,
    capture_recorder: Option<CaptureRecorder>,
    response_mode: VoiceResponseMode,
    first_audio_received: bool,
    pending_segments: BTreeMap<u64, PendingSegment>,
    pending_order: VecDeque<u64>,
    automatic_responses: VecDeque<(u64, String)>,
    last_finalized_segment: u64,
    context: ConversationContext,
    transcript_cleanup: Arc<TranscriptCleanupCounters>,
    speaker_identity: Option<SessionSpeakerIdentity>,
    /// The companion was interrupted, so the next turn's speech began during a response.
    barge_in_pending: bool,
    /// Speech has started and not ended. Queued replies wait for it to be over; whatever can
    /// lose the end event also clears this, so a lost event never holds them for good.
    user_speaking: bool,
}

struct VoiceLoopDependencies {
    input_events: mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>,
    capture: Arc<dyn VoiceCaptureControl>,
    completion: JoinHandle<Result<(), AdapterError>>,
    turn_runtime: StreamingTurnRuntime,
    commands: mpsc::Receiver<SessionCommand>,
    events: mpsc::Sender<VoiceSessionEvent>,
    cancellation: CancellationToken,
    recorder: Option<Arc<Mutex<SessionRecorder>>>,
    response_mode: VoiceResponseMode,
    context: ConversationContext,
    speaker_identity: Option<SessionSpeakerIdentity>,
}

enum PendingSegment {
    /// The turn's words, and how many engine-final segments they join.
    Pending(String, usize),
    Authorized(TurnId),
    Skipped,
}

impl VoiceLoop {
    fn new(policy: VoiceSessionPolicy, dependencies: VoiceLoopDependencies) -> Self {
        let VoiceLoopDependencies {
            input_events: input,
            capture,
            completion,
            turn_runtime,
            commands,
            events,
            cancellation,
            recorder,
            response_mode,
            context,
            speaker_identity,
        } = dependencies;
        let final_silence_ms = policy.final_silence_ms();
        let (input, capture_recorder) = match recorder {
            Some(recorder) => {
                let (input, capture_recorder) = CaptureRecorder::spawn(input, recorder);
                (input, Some(capture_recorder))
            }
            None => (input, None),
        };
        Self {
            session_id: policy.session_id(),
            run_id: NEXT_RUN_ID.fetch_add(1, Ordering::Relaxed),
            final_silence_ms,
            final_silence: Duration::from_millis(final_silence_ms),
            input,
            capture,
            capture_state: CaptureState::Active,
            capture_operation: None,
            completion: Some(completion),
            turn_runtime,
            turn_events: None,
            commands,
            events,
            cancellation,
            clock: SessionClock::new(),
            deadline: TurnFinalizationDeadline::new(),
            finalizer: TurnFinalizer::new(final_silence_ms)
                .expect("validated policy has a non-zero final silence duration"),
            state: VoiceLoopState::Listening,
            active_segment_id: None,
            finalization_due: false,
            reliable_events: VecDeque::new(),
            partials: BTreeMap::new(),
            playback: None,
            unplayed_tail: None,
            capture_recorder,
            response_mode,
            first_audio_received: false,
            pending_segments: BTreeMap::new(),
            pending_order: VecDeque::new(),
            automatic_responses: VecDeque::new(),
            last_finalized_segment: 0,
            context,
            transcript_cleanup: Arc::default(),
            speaker_identity,
            barge_in_pending: false,
            user_speaking: false,
        }
    }

    /// The identity request for a turn starting now, when this session identifies speakers.
    fn voice_request(
        &mut self,
        segment_id: u64,
        text: &str,
        final_segments: usize,
    ) -> Option<(SessionSpeakerIdentity, TurnVoiceRequest)> {
        let barge_in = std::mem::take(&mut self.barge_in_pending);
        let identity = self.speaker_identity.clone()?;
        Some((
            identity,
            TurnVoiceRequest {
                segment_id,
                transcript: text.to_owned(),
                final_segments,
                barge_in,
                at: wall_clock_now(),
            },
        ))
    }

    fn with_transcript_cleanup(mut self, counters: Arc<TranscriptCleanupCounters>) -> Self {
        self.transcript_cleanup = counters;
        self
    }

    /// Every recognized final passes here before it is published or can start a turn.
    /// `None` means nothing speech-like is left, so the final is dropped. Only
    /// content-free counts are recorded.
    fn clean_final(&self, text: String) -> Option<String> {
        let cleanup = clean_final_transcript(&text);
        self.transcript_cleanup.record(&cleanup);
        match cleanup {
            TranscriptCleanup::Unchanged => Some(text),
            TranscriptCleanup::Cleaned { text, .. } => Some(text),
            TranscriptCleanup::Dropped { .. } => None,
        }
    }

    async fn run(mut self) -> VoiceSessionEvent {
        let mut exit = self.run_until_exit().await;
        let mut deferred_failure = None;
        if let LoopExit::Fatal(error) = exit {
            if self.records_after_failure() {
                exit = self.record_until_stopped(error.clone()).await;
                deferred_failure = Some(error);
            } else {
                exit = LoopExit::Fatal(error);
            }
        }
        let mut cleanup_error = self.cleanup_capture_operation().await.err();
        if !self.automatic_responses.is_empty() {
            cleanup_error.get_or_insert_with(|| {
                runtime_error("voice session ended with unadmitted automatic responses")
            });
        }
        if let Err(error) = self.cleanup_active_turn().await {
            cleanup_error.get_or_insert(error);
        }
        self.state = VoiceLoopState::Ending;
        if let Some(capture_recorder) = self.capture_recorder.take() {
            capture_recorder.stop().await;
        }
        self.cancellation.cancel();
        if let Some(completion) = self.completion.take() {
            if let Err(error) = await_completion_cleanup(completion).await {
                cleanup_error.get_or_insert(error);
            }
        }

        match exit {
            LoopExit::Shutdown(completion) => {
                let _ = completion.send(());
                self.deliver_waiting_events().await;
                match cleanup_error.or(deferred_failure) {
                    Some(error) => session_failure(self.session_id, error),
                    None => VoiceSessionEvent::SessionEnded {
                        session_id: self.session_id,
                    },
                }
            }
            LoopExit::ConsumerDropped => match cleanup_error {
                Some(error) => session_failure(self.session_id, error),
                None => VoiceSessionEvent::SessionEnded {
                    session_id: self.session_id,
                },
            },
            LoopExit::Fatal(error) => {
                self.deliver_waiting_events().await;
                session_failure(self.session_id, cleanup_error.unwrap_or(error))
            }
        }
    }

    fn replies_may_produce(&self) -> bool {
        self.reliable_events.len() < MAX_PENDING_EVENTS_FOR_REPLIES
    }

    /// Hands a client that fell behind the reliable events still queued for it, among them the
    /// end of a turn that the session's own end cut short.
    async fn deliver_waiting_events(&mut self) {
        let waiting = std::mem::take(&mut self.reliable_events);
        let _ = cleanup_with_timeout("voice event delivery", async {
            for event in waiting {
                if self.events.send(event).await.is_err() {
                    return;
                }
            }
        })
        .await;
    }

    async fn run_until_exit(&mut self) -> LoopExit {
        loop {
            if !self.flush_pending_events() {
                return LoopExit::ConsumerDropped;
            }
            let pending_delivery = self.pending_delivery();
            let has_pending_delivery = pending_delivery.is_some();
            let poll_producers = self.reliable_events.len()
                < MAX_PENDING_RELIABLE_EVENTS.saturating_sub(RELIABLE_EVENT_RESERVE);
            let poll_replies = self.replies_may_produce();
            let signal = tokio::select! {
                biased;
                _ = self.cancellation.cancelled() => LoopSignal::ConsumerDropped,
                _ = self.events.closed() => LoopSignal::ConsumerDropped,
                command = self.commands.recv() => LoopSignal::Command(command),
                capture = wait_for_capture_operation(&mut self.capture_operation),
                    if self.capture_operation.is_some() => LoopSignal::Capture(capture),
                completion = wait_for_completion(&mut self.completion),
                    if self.completion.is_some() => LoopSignal::Completion(completion),
                notice = wait_for_recorder_notice(&mut self.capture_recorder),
                    if poll_producers => LoopSignal::Recorder(notice),
                _ = wait_for_free_context(&self.context),
                    if poll_replies && self.state == VoiceLoopState::Listening
                        && self.turn_events.is_none() && !self.user_speaking
                        && !self.automatic_responses.is_empty()
                    => LoopSignal::AutomaticResponse,
                input = self.input.recv(),
                    if poll_producers => LoopSignal::Input(input),
                turn = recv_turn_event(&mut self.turn_events),
                    if poll_replies && self.turn_events.is_some() => LoopSignal::Turn(turn),
                _ = self.deadline.wait(),
                    if poll_replies => LoopSignal::Deadline,
                delivery = deliver_pending_event(
                    self.events.clone(),
                    self.session_id,
                    pending_delivery,
                ), if has_pending_delivery => LoopSignal::Delivery(delivery),
            };

            let exit = match signal {
                LoopSignal::ConsumerDropped => Some(LoopExit::ConsumerDropped),
                LoopSignal::Command(command) => self.handle_command(command).await,
                LoopSignal::Capture(capture) => self.handle_capture_completion(capture).await,
                LoopSignal::Completion(completion) => {
                    self.completion.take();
                    Some(LoopExit::Fatal(completion_failure(completion)))
                }
                LoopSignal::Input(input) => self.handle_input(input).await,
                LoopSignal::Recorder(notice) => self.report_recorder_notice(notice).await,
                LoopSignal::AutomaticResponse => self
                    .start_queued_automatic_response()
                    .await
                    .err()
                    .map(LoopExit::Fatal),
                LoopSignal::Turn(turn) => self.handle_turn_event(turn).await,
                LoopSignal::Deadline => self.handle_deadline().await,
                LoopSignal::Delivery(delivery) => {
                    if let Some(delivery) = delivery {
                        self.remove_pending_delivery(delivery);
                        None
                    } else {
                        Some(LoopExit::ConsumerDropped)
                    }
                }
            };
            if let Some(exit) = exit {
                return exit;
            }
        }
    }

    async fn handle_command(&mut self, command: Option<SessionCommand>) -> Option<LoopExit> {
        match command {
            Some(SessionCommand::BargeIn {
                turn_id,
                generation_id,
                completion,
            }) => {
                let exit = self.handle_barge_in(turn_id, generation_id).await;
                let _ = completion.send(());
                exit
            }
            Some(SessionCommand::PauseCapture { completion }) => {
                self.start_capture_operation(CaptureOperationKind::Pause, completion);
                None
            }
            Some(SessionCommand::ResumeCapture { completion }) => {
                self.start_capture_operation(CaptureOperationKind::Resume, completion);
                None
            }
            Some(SessionCommand::AuthorizeResponse {
                session_id,
                segment_id,
                context_exchanges,
                completion,
            }) => {
                let result = self
                    .authorize_segment(session_id, segment_id, context_exchanges)
                    .await;
                let _ = completion.send(result);
                None
            }
            Some(SessionCommand::SkipResponse {
                session_id,
                segment_id,
                reason,
                completion,
            }) => {
                let result = self.skip_segment(session_id, segment_id, reason).await;
                let _ = completion.send(result);
                None
            }
            Some(SessionCommand::Shutdown { completion }) => Some(LoopExit::Shutdown(completion)),
            None => Some(LoopExit::Shutdown(closed_completion())),
        }
    }

    async fn authorize_segment(
        &mut self,
        session_id: SessionId,
        segment_id: u64,
        context_exchanges: Vec<ConversationContextExchange>,
    ) -> Result<TurnId, RuntimeError> {
        if self.response_mode != VoiceResponseMode::ExternalGate || session_id != self.session_id {
            return Err(runtime_error(
                "voice response authorization is not available for this session",
            ));
        }
        if let Some(PendingSegment::Authorized(turn_id)) = self.pending_segments.get(&segment_id) {
            return Ok(*turn_id);
        }
        if self.state != VoiceLoopState::Listening || self.turn_events.is_some() {
            return Err(runtime_error(
                "voice response authorization cannot replace an active response",
            ));
        }
        let Some(PendingSegment::Pending(text, final_segments)) =
            self.pending_segments.get(&segment_id)
        else {
            return Err(runtime_error("voice response segment is not pending"));
        };
        let (text, final_segments) = (text.clone(), *final_segments);
        self.context
            .seed_completed_history(
                &format!("voice-authorize-{}-{segment_id}", self.run_id),
                &context_exchanges,
            )
            .await?;
        self.start_segment_response(segment_id, text, final_segments, true)
            .await
    }

    async fn start_segment_response(
        &mut self,
        segment_id: u64,
        text: String,
        final_segments: usize,
        external_gate: bool,
    ) -> Result<TurnId, RuntimeError> {
        if self.state != VoiceLoopState::Listening || self.turn_events.is_some() {
            return Err(runtime_error(
                "voice response cannot replace an active response",
            ));
        }
        let voice = self.voice_request(segment_id, &text, final_segments);
        let started = self
            .turn_runtime
            .start_turn_with_voice(
                ConversationTurnSource::Voice {
                    session_id: self.session_id,
                },
                text.clone(),
                voice,
            )
            .await?;
        let identity = started.identity();
        let turn_id = identity.turn_id();
        let generation_id = identity.generation_id();
        if external_gate {
            self.pending_segments
                .insert(segment_id, PendingSegment::Authorized(turn_id));
        }
        let mut turn_events = started.into_events();
        if !self
            .publish_reliable(VoiceSessionEvent::ResponseAuthorized {
                session_id: self.session_id,
                segment_id,
                turn_id,
            })
            .await
        {
            let _ = self
                .turn_runtime
                .abort_turn(turn_id, generation_id, &mut turn_events)
                .await;
            if external_gate {
                self.pending_segments
                    .insert(segment_id, PendingSegment::Pending(text, final_segments));
            }
            return Err(runtime_error(
                "voice session event stream closed during authorization",
            ));
        }
        // Reliable linkage has succeeded. Own the started turn before any
        // subsequent publication can fail, so fatal cleanup can abort/reap it.
        self.turn_events = Some(turn_events);
        self.state = VoiceLoopState::Responding {
            turn_id,
            generation_id,
        };
        self.playback = Some(PlaybackLifecycle::AwaitingAcceptance {
            generation_id,
            pending_rendered: None,
        });
        if !self.publish_best_effort(VoiceSessionEvent::Timing {
            session_id: self.session_id,
            turn_id: Some(turn_id),
            milestone: VoiceTimingMilestone::ResponseAuthorized,
            elapsed_ms: self.clock.now_ms(),
        }) {
            return Err(runtime_error(
                "voice session event stream closed during authorization timing",
            ));
        }
        Ok(turn_id)
    }

    async fn skip_segment(
        &mut self,
        session_id: SessionId,
        segment_id: u64,
        reason: String,
    ) -> Result<(), RuntimeError> {
        if self.response_mode != VoiceResponseMode::ExternalGate || session_id != self.session_id {
            return Err(runtime_error(
                "voice response authorization is not available for this session",
            ));
        }
        let Some(PendingSegment::Pending(..)) = self.pending_segments.get(&segment_id) else {
            return Err(runtime_error("voice response segment is not pending"));
        };
        self.pending_segments
            .insert(segment_id, PendingSegment::Skipped);
        if !self
            .publish_reliable(VoiceSessionEvent::ResponseSkipped {
                session_id: self.session_id,
                segment_id,
                reason,
            })
            .await
        {
            return Err(runtime_error(
                "voice session event stream closed during skip",
            ));
        }
        Ok(())
    }

    fn start_capture_operation(
        &mut self,
        kind: CaptureOperationKind,
        completion: oneshot::Sender<Result<(), RuntimeError>>,
    ) {
        let valid = matches!(
            (self.capture_state, kind),
            (CaptureState::Active, CaptureOperationKind::Pause)
                | (CaptureState::Paused, CaptureOperationKind::Resume)
        );
        if !valid || self.capture_operation.is_some() {
            let _ = completion.send(Err(runtime_error(match kind {
                CaptureOperationKind::Pause => "voice capture is not active",
                CaptureOperationKind::Resume => "voice capture is not paused",
            })));
            return;
        }

        self.capture_state = match kind {
            CaptureOperationKind::Pause => CaptureState::Pausing,
            CaptureOperationKind::Resume => CaptureState::Resuming,
        };
        self.sync_recorder_capture_activity();
        let capture = self.capture.clone();
        let session_id = self.session_id;
        let cancellation = CancellationToken::new();
        let operation_cancellation = cancellation.clone();
        let task = tokio::spawn(async move {
            match kind {
                CaptureOperationKind::Pause => {
                    capture.pause(session_id, operation_cancellation).await
                }
                CaptureOperationKind::Resume => {
                    capture.resume(session_id, operation_cancellation).await
                }
            }
        });
        self.capture_operation = Some(PendingCaptureOperation {
            kind,
            cancellation,
            task,
            completion,
        });
    }

    async fn handle_capture_completion(
        &mut self,
        result: Result<Result<(), AdapterError>, JoinError>,
    ) -> Option<LoopExit> {
        let operation = self
            .capture_operation
            .take()
            .expect("completed capture operation remains registered");
        match result {
            Ok(Ok(())) => {
                self.capture_state = match operation.kind {
                    CaptureOperationKind::Pause => CaptureState::Paused,
                    CaptureOperationKind::Resume => CaptureState::Active,
                };
                self.user_speaking &= operation.kind != CaptureOperationKind::Pause;
                self.sync_recorder_capture_activity();
                let event = match operation.kind {
                    CaptureOperationKind::Pause => VoiceSessionEvent::CapturePaused {
                        session_id: self.session_id,
                    },
                    CaptureOperationKind::Resume => VoiceSessionEvent::CaptureResumed {
                        session_id: self.session_id,
                    },
                };
                if !self.publish_reliable(event).await {
                    let error =
                        runtime_error("voice session event stream closed during capture control");
                    let _ = operation.completion.send(Err(error));
                    return Some(LoopExit::ConsumerDropped);
                }
                let _ = operation.completion.send(Ok(()));
                None
            }
            Ok(Err(error)) => {
                self.restore_capture_state(operation.kind);
                let _ = operation.completion.send(Err(adapter_runtime_error(
                    RuntimeStage::AudioCapture,
                    error,
                )));
                None
            }
            Err(_) => {
                self.restore_capture_state(operation.kind);
                let _ = operation.completion.send(Err(adapter_message(
                    RuntimeStage::AudioCapture,
                    "voice capture control task failed",
                )));
                None
            }
        }
    }

    fn restore_capture_state(&mut self, kind: CaptureOperationKind) {
        self.capture_state = match kind {
            CaptureOperationKind::Pause => CaptureState::Active,
            CaptureOperationKind::Resume => CaptureState::Paused,
        };
        self.sync_recorder_capture_activity();
    }

    /// Capture health measures gaps only while capture is meant to be running, so a deliberate
    /// pause is never reported as a stalled device.
    fn sync_recorder_capture_activity(&self) {
        if let Some(recorder) = self.capture_recorder.as_ref() {
            recorder.set_capture_active(self.capture_state == CaptureState::Active);
        }
    }

    async fn cleanup_capture_operation(&mut self) -> Result<(), RuntimeError> {
        let Some(mut operation) = self.capture_operation.take() else {
            return Ok(());
        };
        operation.cancellation.cancel();
        let result = cleanup_with_timeout("voice capture control", &mut operation.task).await;
        if result.is_err() {
            operation.task.abort();
            let _ = operation.task.await;
        }
        self.restore_capture_state(operation.kind);
        let _ = operation
            .completion
            .send(Err(runtime_error("voice capture control cancelled")));
        result.map(|_| ())
    }

    async fn handle_input(
        &mut self,
        input: Option<Result<VoiceInputEvent, AdapterError>>,
    ) -> Option<LoopExit> {
        match input {
            Some(Ok(VoiceInputEvent::DeviceStatus(status))) => {
                if self
                    .publish_reliable(VoiceSessionEvent::DeviceStatus {
                        session_id: self.session_id,
                        input_label: status.input_label().to_owned(),
                        output_label: status.output_label().to_owned(),
                    })
                    .await
                {
                    None
                } else {
                    Some(LoopExit::ConsumerDropped)
                }
            }
            Some(Ok(VoiceInputEvent::Activity(activity))) => self.handle_activity(activity).await,
            Some(Ok(VoiceInputEvent::Recognition(RecognitionEvent::FinalizedUtterance(
                utterance,
            )))) => self
                .admit_finalized_utterance(utterance)
                .await
                .err()
                .map(LoopExit::Fatal),
            Some(Ok(VoiceInputEvent::Recognition(RecognitionEvent::Hypothesis(hypothesis)))) => {
                let is_engine_final = hypothesis.is_engine_final();
                let segment_id = hypothesis.segment_id();
                let text = hypothesis.text().to_owned();
                let now_ms = self.clock.now_ms();
                if !self.finalizer.observe_hypothesis(hypothesis, now_ms) {
                    return None;
                }
                self.active_segment_id = Some(segment_id);
                if !is_engine_final && !self.publish_partial(segment_id, text) {
                    return Some(LoopExit::ConsumerDropped);
                }
                if is_engine_final && self.state == VoiceLoopState::Listening {
                    if let Some(remaining_ms) = self.finalizer.remaining_silence_ms(now_ms) {
                        let delay_ms = if remaining_ms == 0 {
                            LATE_RECOGNITION_SETTLE_MS
                        } else {
                            remaining_ms
                        };
                        self.deadline.arm_after(Duration::from_millis(delay_ms));
                    }
                }
                None
            }
            Some(Ok(VoiceInputEvent::Playback(receipt)))
                if receipt.state() == PlaybackState::Rendered =>
            {
                self.handle_rendered_playback(receipt).await
            }
            Some(Ok(VoiceInputEvent::Playback(receipt)))
                if receipt.state() == PlaybackState::Flushed =>
            {
                self.handle_flushed_playback(receipt).await
            }
            Some(Ok(VoiceInputEvent::Playback(_))) => Some(LoopExit::Fatal(adapter_message(
                RuntimeStage::VoiceSidecar,
                "voice input playback state is unsupported",
            ))),
            Some(Ok(VoiceInputEvent::Capture(CaptureEvent::Discontinuity { .. }))) => {
                self.deadline.disarm();
                self.finalization_due = false;
                self.active_segment_id = None;
                self.user_speaking = false;
                self.finalizer.observe_discontinuity();
                None
            }
            Some(Ok(VoiceInputEvent::Capture(CaptureEvent::Frame(_)))) => self.observe_audio(),
            // Recording consumes these before the loop sees its input; reaching here means the
            // session records nothing.
            Some(Ok(VoiceInputEvent::CaptureMetadata(_))) => None,
            Some(Ok(VoiceInputEvent::CaptureFinish(finish))) => {
                finish.complete(Err(AdapterError::new("timed recording is unavailable")));
                None
            }
            Some(Ok(VoiceInputEvent::Capture(_))) => None,
            Some(Ok(_)) => Some(LoopExit::Fatal(adapter_message(
                RuntimeStage::VoiceSidecar,
                "voice input event type is unsupported",
            ))),
            Some(Err(error)) if is_recognition_failure(&error) => {
                if let Some(exit) = self.interrupt_or_stop_speaking().await {
                    return Some(exit);
                }
                self.deadline.disarm();
                self.finalization_due = false;
                self.finalizer = TurnFinalizer::new(self.final_silence_ms)
                    .expect("session final silence remains valid");
                self.active_segment_id = None;
                self.user_speaking = false;
                if !self
                    .publish_reliable(VoiceSessionEvent::SessionFailed {
                        session_id: self.session_id,
                        error: voice_io_error(error),
                        recovery: RecoveryDisposition::ContinueSession,
                    })
                    .await
                {
                    return Some(LoopExit::ConsumerDropped);
                }
                None
            }
            Some(Err(error)) => Some(LoopExit::Fatal(voice_io_error(error))),
            None => Some(LoopExit::Fatal(adapter_message(
                RuntimeStage::VoiceSidecar,
                "voice input event stream ended unexpectedly",
            ))),
        }
    }

    /// Notes the first capture audio. Recording itself happens in the capture recorder, before
    /// the loop sees any input, so it never waits on this loop or on any provider.
    fn observe_audio(&mut self) -> Option<LoopExit> {
        if self.first_audio_received {
            return None;
        }
        self.first_audio_received = true;
        if !self.publish_best_effort(VoiceSessionEvent::Timing {
            session_id: self.session_id,
            turn_id: None,
            milestone: VoiceTimingMilestone::AudioReceived,
            elapsed_ms: self.clock.now_ms(),
        }) {
            return Some(LoopExit::ConsumerDropped);
        }
        None
    }

    /// Publishes what the capture recorder reported. None of it ends the session: a failed
    /// sink or a reached limit only stops the recording, and health is information.
    async fn report_recorder_notice(&mut self, notice: RecorderNotice) -> Option<LoopExit> {
        let session_id = self.session_id;
        let event = match notice {
            RecorderNotice::Failure(error) => VoiceSessionEvent::SessionFailed {
                session_id,
                error,
                recovery: RecoveryDisposition::ContinueSession,
            },
            RecorderNotice::Limit(limit, state) => VoiceSessionEvent::RecordingLimit {
                session_id,
                limit,
                state,
            },
            RecorderNotice::Health(report) => VoiceSessionEvent::CaptureHealth {
                session_id,
                mostly_zero: report.mostly_zero,
                longest_gap_ms: report.longest_gap_ms,
            },
        };
        if self.publish_reliable(event).await {
            None
        } else {
            Some(LoopExit::ConsumerDropped)
        }
    }

    /// Whether a failed loop should keep the session up for its recording: only while the media
    /// path itself is still alive. A failure of the I/O session or the end of input is the end
    /// of the media, and ends the session at once.
    fn records_after_failure(&self) -> bool {
        self.completion.is_some()
            && !self.input.is_closed()
            && self
                .capture_recorder
                .as_ref()
                .is_some_and(CaptureRecorder::is_running)
    }

    /// The voice loop has failed but its recording has not: stop speaking, report the failure
    /// as recoverable, and keep the session — and with it the media path the recorder reads —
    /// up until the client stops it or the media ends. Responses are refused meanwhile; capture
    /// pause and resume keep working because they govern what is recorded.
    async fn record_until_stopped(&mut self, error: RuntimeError) -> LoopExit {
        let _ = self.cleanup_active_turn().await;
        self.automatic_responses.clear();
        self.turn_events = None;
        self.state = VoiceLoopState::Listening;
        if !self
            .publish_reliable(VoiceSessionEvent::SessionFailed {
                session_id: self.session_id,
                error: voice_loop_stopped(),
                recovery: RecoveryDisposition::ContinueSession,
            })
            .await
        {
            return LoopExit::ConsumerDropped;
        }
        loop {
            if !self.flush_pending_events() {
                return LoopExit::ConsumerDropped;
            }
            let pending_delivery = self.pending_delivery();
            let has_pending_delivery = pending_delivery.is_some();
            let signal = tokio::select! {
                biased;
                _ = self.cancellation.cancelled() => LoopSignal::ConsumerDropped,
                _ = self.events.closed() => LoopSignal::ConsumerDropped,
                command = self.commands.recv() => LoopSignal::Command(command),
                capture = wait_for_capture_operation(&mut self.capture_operation),
                    if self.capture_operation.is_some() => LoopSignal::Capture(capture),
                completion = wait_for_completion(&mut self.completion),
                    if self.completion.is_some() => LoopSignal::Completion(completion),
                notice = wait_for_recorder_notice(&mut self.capture_recorder)
                    => LoopSignal::Recorder(notice),
                input = self.input.recv() => LoopSignal::Input(input),
                delivery = deliver_pending_event(
                    self.events.clone(),
                    self.session_id,
                    pending_delivery,
                ), if has_pending_delivery => LoopSignal::Delivery(delivery),
            };
            let exit = match signal {
                LoopSignal::Command(Some(SessionCommand::BargeIn { completion, .. })) => {
                    let _ = completion.send(());
                    None
                }
                LoopSignal::Command(Some(SessionCommand::AuthorizeResponse {
                    completion, ..
                })) => {
                    let _ = completion.send(Err(responses_stopped()));
                    None
                }
                LoopSignal::Command(Some(SessionCommand::SkipResponse { completion, .. })) => {
                    let _ = completion.send(Err(responses_stopped()));
                    None
                }
                LoopSignal::Command(command) => self.handle_command(command).await,
                LoopSignal::Capture(capture) => self.handle_capture_completion(capture).await,
                LoopSignal::Completion(_) => {
                    self.completion.take();
                    Some(LoopExit::Fatal(error.clone()))
                }
                LoopSignal::Input(None) => Some(LoopExit::Fatal(error.clone())),
                LoopSignal::Input(Some(_)) => None,
                LoopSignal::Recorder(notice) => self.report_recorder_notice(notice).await,
                LoopSignal::Delivery(delivery) => match delivery {
                    Some(delivery) => {
                        self.remove_pending_delivery(delivery);
                        None
                    }
                    None => Some(LoopExit::ConsumerDropped),
                },
                LoopSignal::ConsumerDropped => Some(LoopExit::ConsumerDropped),
                LoopSignal::AutomaticResponse | LoopSignal::Turn(_) | LoopSignal::Deadline => None,
            };
            if let Some(exit) = exit {
                return exit;
            }
        }
    }

    async fn handle_activity(&mut self, activity: VoiceActivity) -> Option<LoopExit> {
        let now_ms = self.clock.now_ms();
        let finalizer_activity = match activity {
            VoiceActivity::SpeechStarted { .. } => VoiceActivity::SpeechStarted { at_ms: now_ms },
            VoiceActivity::SpeechContinued { .. } => {
                VoiceActivity::SpeechContinued { at_ms: now_ms }
            }
            VoiceActivity::SpeechEnded { .. } => VoiceActivity::SpeechEnded { at_ms: now_ms },
            _ => activity,
        };
        self.finalizer.observe_activity(finalizer_activity);
        self.user_speaking = matches!(
            activity,
            VoiceActivity::SpeechStarted { .. } | VoiceActivity::SpeechContinued { .. }
        );
        if !self
            .publish_reliable(VoiceSessionEvent::VoiceActivity {
                session_id: self.session_id,
                activity,
            })
            .await
        {
            return Some(LoopExit::ConsumerDropped);
        }

        match activity {
            VoiceActivity::SpeechStarted { .. } | VoiceActivity::SpeechContinued { .. } => {
                self.deadline.disarm();
                self.finalization_due = false;
                self.flush_unplayed_tail().await;
                if let VoiceLoopState::Responding {
                    turn_id,
                    generation_id,
                } = self.state
                {
                    if let Some(exit) = self.handle_barge_in(turn_id, generation_id).await {
                        return Some(exit);
                    }
                }
            }
            VoiceActivity::SpeechEnded { .. } => {
                self.deadline.arm_after(self.final_silence);
                if !self.publish_best_effort(VoiceSessionEvent::Timing {
                    session_id: self.session_id,
                    turn_id: active_turn_id(self.state),
                    milestone: VoiceTimingMilestone::SpeechEnd,
                    elapsed_ms: self.clock.now_ms(),
                }) {
                    return Some(LoopExit::ConsumerDropped);
                }
            }
            _ => {}
        }
        None
    }

    async fn handle_deadline(&mut self) -> Option<LoopExit> {
        match self.state {
            VoiceLoopState::Listening => self.start_ready_turn().await.err().map(LoopExit::Fatal),
            VoiceLoopState::Responding { .. } => {
                self.finalization_due = true;
                None
            }
            VoiceLoopState::Ending => None,
        }
    }

    async fn start_ready_turn(&mut self) -> Result<(), RuntimeError> {
        self.finalization_due = false;
        if self.response_mode == VoiceResponseMode::Automatic && self.typed_turn_active().await {
            self.deadline.arm_after(TYPED_TURN_POLL);
            return Ok(());
        }
        let Some(finalized) = self.finalizer.finalize_ready(self.clock.now_ms()) else {
            return Ok(());
        };
        let segment_id = self
            .active_segment_id
            .take()
            .ok_or_else(|| runtime_error("finalized voice transcript has no segment identifier"))?;
        let final_segments = finalized.final_segments;
        let Some(text) = self.clean_final(finalized.text) else {
            return Ok(());
        };
        if self.response_mode == VoiceResponseMode::ExternalGate {
            self.register_pending_segment(segment_id, text, final_segments)
                .await?;
            return Ok(());
        }
        let voice = self.voice_request(segment_id, &text, final_segments);
        let started = match self
            .turn_runtime
            .start_turn_with_voice(
                ConversationTurnSource::Voice {
                    session_id: self.session_id,
                },
                text.clone(),
                voice,
            )
            .await
        {
            Ok(started) => started,
            // A typed turn took the context after the check above.
            Err(_) if self.typed_turn_active().await => {
                self.finalizer.reopen();
                self.active_segment_id = Some(segment_id);
                self.deadline.arm_after(TYPED_TURN_POLL);
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let identity = started.identity();
        let turn_id = identity.turn_id();
        let generation_id = identity.generation_id();
        let mut turn_events = started.into_events();

        let published = self
            .publish_reliable(VoiceSessionEvent::TranscriptFinal {
                session_id: self.session_id,
                segment_id,
                turn_id: Some(turn_id),
                text,
                capture_evidence: None,
            })
            .await
            && self.publish_best_effort(VoiceSessionEvent::Timing {
                session_id: self.session_id,
                turn_id: Some(turn_id),
                milestone: VoiceTimingMilestone::TranscriptFinal,
                elapsed_ms: self.clock.now_ms(),
            });
        if !published {
            let _ = self
                .turn_runtime
                .abort_turn(turn_id, generation_id, &mut turn_events)
                .await;
            return Err(runtime_error(
                "voice session event stream closed during finalization",
            ));
        }

        self.turn_events = Some(turn_events);
        self.state = VoiceLoopState::Responding {
            turn_id,
            generation_id,
        };
        self.playback = Some(PlaybackLifecycle::AwaitingAcceptance {
            generation_id,
            pending_rendered: None,
        });
        Ok(())
    }

    /// Typed turns share the conversation context and may run while capture is paused. Speech
    /// that ends meanwhile waits for the context instead of failing the session.
    async fn typed_turn_active(&self) -> bool {
        self.turn_events.is_none() && self.context.active_turn().await.is_some()
    }

    async fn admit_finalized_utterance(
        &mut self,
        utterance: FinalizedUtterance,
    ) -> Result<(), RuntimeError> {
        let segment_id = utterance.segment_id();
        if segment_id <= self.last_finalized_segment {
            return Err(runtime_error(
                "finalized utterance identity was repeated or out of order",
            ));
        }
        self.last_finalized_segment = segment_id;
        let Some(text) = self.clean_final(utterance.text().to_owned()) else {
            return Ok(());
        };
        let capture_evidence = utterance.capture_evidence().cloned().map(Box::new);
        if self.response_mode == VoiceResponseMode::ExternalGate {
            // A finalized utterance is one recognised segment.
            return self
                .register_pending_segment_with_capture(segment_id, text, 1, capture_evidence)
                .await;
        }
        if !self
            .publish_reliable(VoiceSessionEvent::TranscriptFinal {
                session_id: self.session_id,
                segment_id,
                turn_id: None,
                text: text.clone(),
                capture_evidence,
            })
            .await
        {
            return Err(runtime_error(
                "voice session event stream closed during finalization",
            ));
        }
        self.publish_best_effort(VoiceSessionEvent::Timing {
            session_id: self.session_id,
            turn_id: None,
            milestone: VoiceTimingMilestone::TranscriptFinal,
            elapsed_ms: self.clock.now_ms(),
        });
        if self.automatic_responses.len() >= MAX_PENDING_SEGMENTS {
            self.publish_reliable(VoiceSessionEvent::ResponseSkipped {
                session_id: self.session_id,
                segment_id,
                reason: "automatic_response_queue_full".into(),
            })
            .await;
            return Err(runtime_error(
                "automatic response queue exceeded its bounded capacity",
            ));
        }
        self.automatic_responses.push_back((segment_id, text));
        self.start_queued_automatic_response().await
    }

    async fn start_queued_automatic_response(&mut self) -> Result<(), RuntimeError> {
        if self.state != VoiceLoopState::Listening
            || self.turn_events.is_some()
            || self.user_speaking
            || !self.replies_may_produce()
            || self.typed_turn_active().await
        {
            return Ok(());
        }
        if let Some((segment_id, text)) = self.automatic_responses.pop_front() {
            // Queued automatic responses come from finalized utterances: one segment each.
            if let Err(error) = self
                .start_segment_response(segment_id, text.clone(), 1, false)
                .await
            {
                if self.typed_turn_active().await {
                    self.automatic_responses.push_front((segment_id, text));
                    return Ok(());
                }
                self.publish_reliable(VoiceSessionEvent::ResponseSkipped {
                    session_id: self.session_id,
                    segment_id,
                    reason: "automatic_response_start_failed".into(),
                })
                .await;
                return Err(error);
            }
        }
        Ok(())
    }

    async fn register_pending_segment(
        &mut self,
        segment_id: u64,
        text: String,
        final_segments: usize,
    ) -> Result<(), RuntimeError> {
        self.register_pending_segment_with_capture(segment_id, text, final_segments, None)
            .await
    }

    async fn register_pending_segment_with_capture(
        &mut self,
        segment_id: u64,
        text: String,
        final_segments: usize,
        capture_evidence: Option<Box<conversation_protocol::UtteranceCaptureEvidence>>,
    ) -> Result<(), RuntimeError> {
        while self.pending_order.len() >= MAX_PENDING_SEGMENTS {
            let Some(expired) = self.pending_order.pop_front() else {
                break;
            };
            if matches!(
                self.pending_segments.remove(&expired),
                Some(PendingSegment::Pending(..))
            ) && !self
                .publish_reliable(VoiceSessionEvent::ResponseSkipped {
                    session_id: self.session_id,
                    segment_id: expired,
                    reason: "pending_segment_expired".to_owned(),
                })
                .await
            {
                return Err(runtime_error(
                    "voice session event stream closed during segment expiry",
                ));
            }
        }
        self.pending_order.push_back(segment_id);
        self.pending_segments.insert(
            segment_id,
            PendingSegment::Pending(text.clone(), final_segments),
        );
        if !self
            .publish_reliable(VoiceSessionEvent::TranscriptFinal {
                session_id: self.session_id,
                segment_id,
                turn_id: None,
                text,
                capture_evidence,
            })
            .await
        {
            return Err(runtime_error(
                "voice session event stream closed during finalization",
            ));
        }
        if !self.publish_best_effort(VoiceSessionEvent::Timing {
            session_id: self.session_id,
            turn_id: None,
            milestone: VoiceTimingMilestone::TranscriptFinal,
            elapsed_ms: self.clock.now_ms(),
        }) {
            return Err(runtime_error(
                "voice session event stream closed during finalization timing",
            ));
        }
        Ok(())
    }

    async fn handle_turn_event(&mut self, event: Option<RuntimeEvent>) -> Option<LoopExit> {
        let Some(event) = event else {
            self.turn_events.take();
            return Some(LoopExit::Fatal(runtime_error(
                "streaming turn ended without a terminal event",
            )));
        };
        let terminal = event.is_terminal();
        let failure = match &event {
            RuntimeEvent::TurnFailed { error, .. } => Some(error.clone()),
            _ => None,
        };
        let VoiceLoopState::Responding { generation_id, .. } = self.state else {
            return Some(LoopExit::Fatal(runtime_error(
                "streaming turn event arrived without an active generation",
            )));
        };
        self.publish_runtime_timing(&event);
        if !self.publish_turn_event(generation_id, event).await {
            return Some(LoopExit::ConsumerDropped);
        }

        if terminal {
            self.turn_events.take();
            self.partials.clear();
            self.state = VoiceLoopState::Listening;
            if matches!(
                self.playback.take(),
                Some(PlaybackLifecycle::Accepted { .. } | PlaybackLifecycle::Rendered { .. })
            ) {
                self.unplayed_tail = Some(generation_id);
            }
            if let Some(error) = failure {
                if !self
                    .publish_reliable(VoiceSessionEvent::SessionFailed {
                        session_id: self.session_id,
                        error,
                        recovery: RecoveryDisposition::ContinueSession,
                    })
                    .await
                {
                    return Some(LoopExit::ConsumerDropped);
                }
            }
            if self.finalization_due {
                if let Err(error) = self.start_ready_turn().await {
                    return Some(LoopExit::Fatal(error));
                }
            }
        }
        None
    }

    async fn handle_barge_in(
        &mut self,
        turn_id: TurnId,
        generation_id: GenerationId,
    ) -> Option<LoopExit> {
        if self.state
            != (VoiceLoopState::Responding {
                turn_id,
                generation_id,
            })
        {
            if self.unplayed_tail == Some(generation_id) {
                self.flush_unplayed_tail().await;
            }
            return None;
        }
        self.barge_in_pending = true;
        if !self
            .publish_reliable(VoiceSessionEvent::BargeIn {
                session_id: self.session_id,
                turn_id,
                generation_id,
            })
            .await
        {
            return Some(LoopExit::ConsumerDropped);
        }

        self.interrupt_or_stop_speaking().await
    }

    /// Silences what is left of a turn the client already saw end, so no event names it. A
    /// failed flush is not reported either: no response is lost, and it is the usual answer when
    /// the transport is gone or has nothing left to play.
    async fn flush_unplayed_tail(&mut self) {
        if let Some(generation_id) = self.unplayed_tail.take() {
            let _ = cleanup_with_timeout(
                "playback tail flush",
                self.turn_runtime.flush(self.session_id, generation_id),
            )
            .await;
        }
    }

    /// Interrupts the response being spoken. A failed interruption — typically a playback
    /// flush the bridge cannot acknowledge because it is disconnected or slow — costs only the
    /// response: the turn is reaped, the failure is reported as recoverable, and the session
    /// keeps listening and recording. Only a closed event stream ends the loop.
    async fn interrupt_or_stop_speaking(&mut self) -> Option<LoopExit> {
        let VoiceLoopState::Responding {
            turn_id,
            generation_id,
        } = self.state
        else {
            return None;
        };
        let error = self.interrupt_current_turn().await.err()?;
        if self.turn_events.is_some() {
            let _ = self.abort_interrupted_turn(turn_id, generation_id).await;
        }
        self.state = VoiceLoopState::Listening;
        self.playback = None;
        if self.events.is_closed()
            || !self
                .publish_reliable(VoiceSessionEvent::SessionFailed {
                    session_id: self.session_id,
                    error,
                    recovery: RecoveryDisposition::ContinueSession,
                })
                .await
        {
            return Some(LoopExit::ConsumerDropped);
        }
        None
    }

    async fn interrupt_current_turn(&mut self) -> Result<(), RuntimeError> {
        let VoiceLoopState::Responding {
            turn_id,
            generation_id,
        } = self.state
        else {
            return Ok(());
        };
        self.playback = None;

        let interrupt_result = cleanup_with_timeout(
            "streaming turn interruption",
            self.turn_runtime
                .stop_speaking(self.session_id, turn_id, generation_id),
        )
        .await;
        let flush_error = match interrupt_result {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error),
            // The turn was cancelled before its flush; only the flush went unacknowledged, so
            // the cancelled turn is still drained to its terminal below.
            Err(_) => Some(RuntimeError::new(
                RuntimeErrorKind::Adapter,
                RuntimeStage::ContinuousAudioOutput,
                "playback flush was not acknowledged in time",
            )),
        };
        if let Some(error) = flush_error {
            let drain_result = cleanup_with_timeout(
                "streaming turn drain",
                self.drain_interrupted_turn(turn_id, generation_id),
            )
            .await;
            self.state = VoiceLoopState::Listening;
            if drain_result.is_err() {
                self.abort_interrupted_turn(turn_id, generation_id).await?;
            }
            drain_result??;
            return Err(error);
        }
        if !self.publish_best_effort(VoiceSessionEvent::Timing {
            session_id: self.session_id,
            turn_id: Some(turn_id),
            milestone: VoiceTimingMilestone::PlaybackFlushAcknowledged,
            elapsed_ms: self.clock.now_ms(),
        }) {
            return Err(runtime_error(
                "voice session event stream closed during playback flush timing",
            ));
        }

        let drain_result = cleanup_with_timeout(
            "streaming turn drain",
            self.drain_interrupted_turn(turn_id, generation_id),
        )
        .await;
        let drain_result = match drain_result {
            Ok(result) => result,
            Err(error) => {
                let abort_result = self.abort_interrupted_turn(turn_id, generation_id).await;
                self.state = VoiceLoopState::Listening;
                abort_result?;
                return Err(error);
            }
        };
        self.state = VoiceLoopState::Listening;
        drain_result?;
        Ok(())
    }

    async fn drain_interrupted_turn(
        &mut self,
        expected_turn_id: TurnId,
        generation_id: GenerationId,
    ) -> Result<(), RuntimeError> {
        if self.turn_events.is_none() {
            return Err(runtime_error(
                "interrupted turn ended without an event stream",
            ));
        }
        let mut delivery_open = true;
        loop {
            let event = self
                .turn_events
                .as_mut()
                .expect("interrupted turn event stream remains present")
                .recv()
                .await;
            let Some(event) = event else {
                self.turn_events.take();
                return Err(runtime_error(
                    "interrupted turn ended without a terminal event",
                ));
            };
            let terminal = event.is_terminal();
            // The turn may have completed just before the interruption reached it.
            let matching_end = matches!(
                event,
                RuntimeEvent::TurnCancelled { turn_id } | RuntimeEvent::TurnCompleted { turn_id }
                    if turn_id == expected_turn_id
            );
            if terminal {
                self.partials.clear();
            }
            self.publish_runtime_timing(&event);
            let published = if matches!(
                event,
                RuntimeEvent::Playback {
                    state: PlaybackState::Accepted,
                    ..
                }
            ) {
                true
            } else {
                self.publish_turn_event(generation_id, event).await
            };
            delivery_open &= published;
            if terminal {
                self.turn_events.take();
                if !matching_end {
                    return Err(runtime_error(format!(
                        "interrupted turn {expected_turn_id} ended without its matching cancellation"
                    )));
                }
                return if delivery_open {
                    Ok(())
                } else {
                    Err(runtime_error(
                        "voice session event stream closed during turn cancellation",
                    ))
                };
            }
        }
    }

    async fn abort_interrupted_turn(
        &mut self,
        turn_id: TurnId,
        generation_id: GenerationId,
    ) -> Result<(), RuntimeError> {
        let Some(turn_events) = self.turn_events.as_mut() else {
            return Err(runtime_error(
                "interrupted turn ended without an abortable task",
            ));
        };
        let abort_result = cleanup_with_timeout(
            "streaming turn abort and reap",
            self.turn_runtime
                .abort_turn(turn_id, generation_id, turn_events),
        )
        .await;
        self.turn_events.take();
        abort_result?
    }

    async fn cleanup_active_turn(&mut self) -> Result<(), RuntimeError> {
        if !matches!(self.state, VoiceLoopState::Responding { .. }) {
            return Ok(());
        }
        self.interrupt_current_turn().await
    }

    fn publish_runtime_timing(&mut self, event: &RuntimeEvent) {
        let RuntimeEvent::Timing {
            turn_id, milestone, ..
        } = event
        else {
            return;
        };
        let milestone = match milestone {
            RuntimeTimingMilestone::FirstTextDelta => VoiceTimingMilestone::FirstTextDelta,
            RuntimeTimingMilestone::FirstSynthesisRequest => {
                VoiceTimingMilestone::FirstSynthesisRequest
            }
            RuntimeTimingMilestone::FirstPlayableAudio => VoiceTimingMilestone::FirstPlayableAudio,
            _ => return,
        };
        let _ = self.publish_best_effort(VoiceSessionEvent::Timing {
            session_id: self.session_id,
            turn_id: Some(*turn_id),
            milestone,
            elapsed_ms: self.clock.now_ms(),
        });
    }

    async fn handle_rendered_playback(&mut self, receipt: PlaybackReceipt) -> Option<LoopExit> {
        let generation_id = receipt.generation_id();
        match self.playback {
            Some(PlaybackLifecycle::AwaitingAcceptance {
                generation_id: active_generation,
                ..
            }) if active_generation == generation_id => {
                if let Some(PlaybackLifecycle::AwaitingAcceptance {
                    pending_rendered, ..
                }) = &mut self.playback
                {
                    pending_rendered.get_or_insert(receipt);
                }
                None
            }
            Some(PlaybackLifecycle::Accepted {
                generation_id: active_generation,
            }) if active_generation == generation_id => {
                if !self
                    .publish_reliable(VoiceSessionEvent::Playback {
                        session_id: self.session_id,
                        generation_id,
                        state: PlaybackState::Rendered,
                    })
                    .await
                {
                    return Some(LoopExit::ConsumerDropped);
                }
                self.playback = Some(PlaybackLifecycle::Rendered { generation_id });
                None
            }
            _ => None,
        }
    }

    /// Settles a transport flush against the active lifecycle. A flush is a statement that the
    /// transport discarded the generation's written audio; it is never acceptance, a rendered
    /// acknowledgement, or device proof. It is published once for the generation the loop is
    /// awaiting or has accepted and ends that lifecycle. Before acceptance it is published
    /// immediately rather than held like a rendered receipt: the enqueue that would have
    /// confirmed acceptance fails once the transport has flushed, so a held flush would be lost
    /// when that failure ends the turn, and any retained rendered receipt is dropped because the
    /// runtime never confirmed acceptance. Any other generation, or one already rendered, is
    /// stale and discarded.
    async fn handle_flushed_playback(&mut self, receipt: PlaybackReceipt) -> Option<LoopExit> {
        let generation_id = receipt.generation_id();
        if self.unplayed_tail == Some(generation_id) {
            self.unplayed_tail = None;
        }
        match self.playback {
            Some(
                PlaybackLifecycle::AwaitingAcceptance {
                    generation_id: active_generation,
                    ..
                }
                | PlaybackLifecycle::Accepted {
                    generation_id: active_generation,
                },
            ) if active_generation == generation_id => {
                if !self
                    .publish_reliable(VoiceSessionEvent::Playback {
                        session_id: self.session_id,
                        generation_id,
                        state: PlaybackState::Flushed,
                    })
                    .await
                {
                    return Some(LoopExit::ConsumerDropped);
                }
                self.playback = Some(PlaybackLifecycle::Flushed { generation_id });
                None
            }
            _ => None,
        }
    }

    async fn publish_turn_event(
        &mut self,
        generation_id: GenerationId,
        event: RuntimeEvent,
    ) -> bool {
        if let RuntimeEvent::Playback {
            generation_id: accepted_generation,
            state: PlaybackState::Accepted,
            ..
        } = event
        {
            if accepted_generation != generation_id {
                return true;
            }
            let pending_rendered = match self.playback {
                Some(PlaybackLifecycle::AwaitingAcceptance {
                    generation_id: active_generation,
                    pending_rendered,
                }) if active_generation == generation_id => pending_rendered,
                _ => return true,
            };
            if !self
                .publish_reliable(VoiceSessionEvent::Playback {
                    session_id: self.session_id,
                    generation_id,
                    state: PlaybackState::Accepted,
                })
                .await
            {
                return false;
            }
            self.unplayed_tail = None;
            self.playback = Some(PlaybackLifecycle::Accepted { generation_id });
            if pending_rendered.is_some() {
                if !self
                    .publish_reliable(VoiceSessionEvent::Playback {
                        session_id: self.session_id,
                        generation_id,
                        state: PlaybackState::Rendered,
                    })
                    .await
                {
                    return false;
                }
                self.playback = Some(PlaybackLifecycle::Rendered { generation_id });
            }
            return true;
        }
        match event {
            RuntimeEvent::SpeakerIdentified {
                turn_id,
                person,
                confirmed,
                note_subject,
            } => {
                return self
                    .publish_reliable(VoiceSessionEvent::SpeakerIdentified {
                        session_id: self.session_id,
                        turn_id,
                        person,
                        confirmed,
                        note_subject,
                    })
                    .await;
            }
            RuntimeEvent::IdentityLate { turn_id } => {
                return self
                    .publish_reliable(VoiceSessionEvent::IdentityLate {
                        session_id: self.session_id,
                        turn_id,
                    })
                    .await;
            }
            _ => {}
        }
        let reliable = !matches!(event, RuntimeEvent::Timing { .. });
        let event = VoiceSessionEvent::Turn {
            session_id: self.session_id,
            generation_id,
            event,
        };
        if reliable {
            self.publish_reliable(event).await
        } else {
            self.publish_best_effort(event)
        }
    }

    async fn publish_reliable(&mut self, event: VoiceSessionEvent) -> bool {
        if let VoiceSessionEvent::TranscriptFinal { segment_id, .. } = &event {
            // A partial still held back is older wording than this final.
            self.partials.retain(|held, _| held > segment_id);
        }
        if !self.reliable_events.is_empty() {
            let event = match merge_into_last(&mut self.reliable_events, event) {
                Ok(()) => return !self.events.is_closed(),
                Err(event) => event,
            };
            if self.reliable_events.len() >= MAX_PENDING_RELIABLE_EVENTS {
                let oldest = self
                    .reliable_events
                    .pop_front()
                    .expect("full reliable queue contains an oldest event");
                if self.events.send(oldest).await.is_err() {
                    return false;
                }
            }
            self.reliable_events.push_back(event);
            return !self.events.is_closed();
        }
        match self.events.try_send(event) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(event)) => {
                self.reliable_events.push_back(event);
                true
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    fn publish_best_effort(&mut self, event: VoiceSessionEvent) -> bool {
        if !self.reliable_events.is_empty() {
            return !self.events.is_closed();
        }
        if self.events.capacity() <= RELIABLE_EVENT_RESERVE {
            return !self.events.is_closed();
        }
        match self.events.try_send(event) {
            Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => true,
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    fn publish_partial(&mut self, segment_id: u64, text: String) -> bool {
        if !self.reliable_events.is_empty() {
            self.store_partial(segment_id, text);
            return !self.events.is_closed();
        }
        if self.events.capacity() <= RELIABLE_EVENT_RESERVE {
            self.store_partial(segment_id, text);
            return !self.events.is_closed();
        }
        let event = VoiceSessionEvent::TranscriptPartial {
            session_id: self.session_id,
            segment_id,
            text,
        };
        match self.events.try_send(event) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(VoiceSessionEvent::TranscriptPartial {
                segment_id,
                text,
                ..
            })) => {
                self.store_partial(segment_id, text);
                true
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                unreachable!("partial publication always contains a partial event")
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    fn store_partial(&mut self, segment_id: u64, text: String) {
        if !self.partials.contains_key(&segment_id)
            && self.partials.len() >= MAX_PENDING_PARTIAL_SEGMENTS
        {
            self.partials.pop_first();
        }
        self.partials.insert(segment_id, text);
    }

    fn flush_pending_events(&mut self) -> bool {
        while let Some(event) = self.reliable_events.front().cloned() {
            match self.events.try_send(event) {
                Ok(()) => {
                    self.reliable_events.pop_front();
                }
                Err(mpsc::error::TrySendError::Full(_)) => return true,
                Err(mpsc::error::TrySendError::Closed(_)) => return false,
            }
        }
        while self.events.capacity() > RELIABLE_EVENT_RESERVE {
            let Some((&segment_id, text)) = self.partials.first_key_value() else {
                break;
            };
            let event = VoiceSessionEvent::TranscriptPartial {
                session_id: self.session_id,
                segment_id,
                text: text.clone(),
            };
            match self.events.try_send(event) {
                Ok(()) => {
                    self.partials.remove(&segment_id);
                }
                Err(mpsc::error::TrySendError::Full(_)) => return true,
                Err(mpsc::error::TrySendError::Closed(_)) => return false,
            }
        }
        true
    }

    fn pending_delivery(&self) -> Option<PendingDelivery> {
        if let Some(event) = self.reliable_events.front() {
            return Some(PendingDelivery::Reliable(event.clone()));
        }
        self.partials
            .first_key_value()
            .map(|(&segment_id, text)| PendingDelivery::Partial {
                segment_id,
                text: text.clone(),
            })
    }

    fn remove_pending_delivery(&mut self, delivery: PendingDelivery) {
        match delivery {
            PendingDelivery::Reliable(_) => {
                self.reliable_events.pop_front();
            }
            PendingDelivery::Partial { segment_id, text } => {
                if self.partials.get(&segment_id) == Some(&text) {
                    self.partials.remove(&segment_id);
                }
            }
        }
    }
}

enum LoopSignal {
    AutomaticResponse,
    Recorder(RecorderNotice),
    ConsumerDropped,
    Command(Option<SessionCommand>),
    Capture(Result<Result<(), AdapterError>, JoinError>),
    Completion(Result<Result<(), AdapterError>, JoinError>),
    Input(Option<Result<VoiceInputEvent, AdapterError>>),
    Turn(Option<RuntimeEvent>),
    Deadline,
    Delivery(Option<PendingDelivery>),
}

/// Joins an event onto the last one waiting for a slow client when the two say no more than one
/// would: text continuing the same reply, or speech still going on. This is what bounds a long
/// reply to one waiting event, itself bounded by the reply's maximum size.
fn merge_into_last(
    waiting: &mut VecDeque<VoiceSessionEvent>,
    event: VoiceSessionEvent,
) -> Result<(), VoiceSessionEvent> {
    match (waiting.back_mut(), event) {
        (
            Some(VoiceSessionEvent::Turn {
                generation_id: last_generation,
                event: RuntimeEvent::TextDelta { delta: text, .. },
                ..
            }),
            VoiceSessionEvent::Turn {
                generation_id,
                event: RuntimeEvent::TextDelta { delta, .. },
                ..
            },
        ) if *last_generation == generation_id => {
            text.push_str(&delta);
            Ok(())
        }
        (
            Some(VoiceSessionEvent::VoiceActivity {
                activity: last @ VoiceActivity::SpeechContinued { .. },
                ..
            }),
            VoiceSessionEvent::VoiceActivity {
                activity: activity @ VoiceActivity::SpeechContinued { .. },
                ..
            },
        ) => {
            *last = activity;
            Ok(())
        }
        (_, event) => Err(event),
    }
}

async fn wait_for_capture_operation(
    operation: &mut Option<PendingCaptureOperation>,
) -> Result<Result<(), AdapterError>, JoinError> {
    match operation.as_mut() {
        Some(operation) => (&mut operation.task).await,
        None => pending().await,
    }
}

async fn wait_for_free_context(context: &ConversationContext) {
    while context.active_turn().await.is_some() {
        tokio::time::sleep(TYPED_TURN_POLL).await;
    }
}

async fn wait_for_recorder_notice(recorder: &mut Option<CaptureRecorder>) -> RecorderNotice {
    match recorder.as_mut() {
        Some(recorder) => match recorder.notices.recv().await {
            Some(notice) => notice,
            None => pending().await,
        },
        None => pending().await,
    }
}

/// What the capture recorder tells the voice loop besides the input it forwards.
enum RecorderNotice {
    /// The sink failed; the recording is incomplete and no longer fed.
    Failure(RuntimeError),
    /// A safety limit warned, or closed the recording.
    Limit(RecordingLimit, RecordingLimitState),
    Health(CaptureHealthReport),
}

/// Records the session's capture from its own task. It sits between the voice input and the
/// voice loop: every capture frame, gap, timing record and finish barrier is recorded here as
/// it arrives, and only what the loop needs is passed on. Nothing it does waits on the loop —
/// a busy, stalled or failed loop costs voice responses, never recorded media — and it runs
/// until the session stops it or the media ends.
struct CaptureRecorder {
    stop: CancellationToken,
    task: JoinHandle<()>,
    notices: mpsc::Receiver<RecorderNotice>,
    capture_active: watch::Sender<bool>,
}

impl CaptureRecorder {
    fn spawn(
        input: mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>,
        recorder: Arc<Mutex<SessionRecorder>>,
    ) -> (mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>, Self) {
        let (forward, loop_input) = mpsc::channel(SESSION_EVENT_BUFFER_SIZE);
        let (notice, notices) = mpsc::channel(RECORDER_NOTICE_BUFFER_SIZE);
        let (capture_active, capture_active_receiver) = watch::channel(true);
        let stop = CancellationToken::new();
        let task = tokio::spawn(
            CaptureRecording::new(
                input,
                forward,
                Some(recorder),
                notice,
                capture_active_receiver,
            )
            .run(stop.clone()),
        );
        (
            loop_input,
            Self {
                stop,
                task,
                notices,
                capture_active,
            },
        )
    }

    fn set_capture_active(&self, active: bool) {
        self.capture_active.send_replace(active);
    }

    fn is_running(&self) -> bool {
        !self.task.is_finished()
    }

    /// Records whatever capture has already arrived, then stops.
    async fn stop(mut self) {
        self.stop.cancel();
        if cleanup_with_timeout("capture recording", &mut self.task)
            .await
            .is_err()
        {
            self.task.abort();
            let _ = self.task.await;
        }
    }
}

struct CaptureRecording {
    input: mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>,
    forward: mpsc::Sender<Result<VoiceInputEvent, AdapterError>>,
    recorder: Option<Arc<Mutex<SessionRecorder>>>,
    notices: mpsc::Sender<RecorderNotice>,
    unforwarded: VecDeque<Result<VoiceInputEvent, AdapterError>>,
    dropped: bool,
    audio_forwarded: bool,
    health: CaptureHealthMonitor,
    started: tokio::time::Instant,
    capture_active: watch::Receiver<bool>,
}

impl CaptureRecording {
    fn new(
        input: mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>,
        forward: mpsc::Sender<Result<VoiceInputEvent, AdapterError>>,
        recorder: Option<Arc<Mutex<SessionRecorder>>>,
        notices: mpsc::Sender<RecorderNotice>,
        capture_active: watch::Receiver<bool>,
    ) -> Self {
        Self {
            input,
            forward,
            recorder,
            notices,
            unforwarded: VecDeque::new(),
            dropped: false,
            audio_forwarded: false,
            health: CaptureHealthMonitor::new(),
            started: tokio::time::Instant::now(),
            capture_active,
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn notify(&self, notice: RecorderNotice) {
        let _ = self.notices.try_send(notice);
    }

    /// Health is measured only while there is a recording to describe.
    fn report_health(&self, report: Option<CaptureHealthReport>) {
        if let Some(report) = report.filter(|_| self.recorder.is_some()) {
            self.notify(RecorderNotice::Health(report));
        }
    }

    async fn run(mut self, stop: CancellationToken) {
        let mut health_ticks = tokio::time::interval(CAPTURE_HEALTH_TICK);
        health_ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut watching_activity = true;
        loop {
            let forwarding =
                !self.forward.is_closed() && (self.dropped || !self.unforwarded.is_empty());
            let forward = self.forward.clone();
            let recording = self.recorder.is_some();
            let event = tokio::select! {
                biased;
                _ = stop.cancelled() => {
                    while let Ok(event) = self.input.try_recv() {
                        self.accept(event).await;
                    }
                    return;
                }
                event = self.input.recv() => event,
                changed = self.capture_active.changed(), if watching_activity => {
                    match changed {
                        Ok(()) => {
                            let active = *self.capture_active.borrow_and_update();
                            let now_ms = self.now_ms();
                            self.health.set_active(active, now_ms);
                        }
                        Err(_) => watching_activity = false,
                    }
                    continue;
                }
                _ = health_ticks.tick(), if recording => {
                    let report = self.health.tick(self.now_ms());
                    self.report_health(report);
                    continue;
                }
                permit = forward.reserve_owned(), if forwarding => {
                    match permit {
                        Ok(permit) => {
                            if std::mem::take(&mut self.dropped) {
                                permit.send(Err(AdapterError::new(DROPPED_INPUT_MESSAGE)
                                    .with_stage(RuntimeStage::SpeechRecognizer)));
                            } else if let Some(event) = self.unforwarded.pop_front() {
                                permit.send(event);
                            }
                        }
                        Err(_) => self.unforwarded.clear(),
                    }
                    continue;
                }
            };
            match event {
                Some(event) => self.accept(event).await,
                None => return,
            }
        }
    }

    async fn accept(&mut self, event: Result<VoiceInputEvent, AdapterError>) {
        match event {
            Ok(VoiceInputEvent::Capture(CaptureEvent::Frame(frame))) => {
                let report = self.health.frame(self.now_ms(), &frame);
                self.report_health(report);
                self.record(|recorder| recorder.record_frame(&frame)).await;
                if !self.audio_forwarded {
                    self.audio_forwarded = true;
                    self.pass_on(Ok(VoiceInputEvent::Capture(CaptureEvent::Frame(frame))));
                }
            }
            Ok(VoiceInputEvent::Capture(CaptureEvent::Discontinuity { at_ms })) => {
                let report = self.health.discontinuity(self.now_ms());
                self.report_health(report);
                self.record(SessionRecorder::record_capture_gap).await;
                if !matches!(
                    self.unforwarded.back(),
                    Some(Ok(VoiceInputEvent::Capture(
                        CaptureEvent::Discontinuity { .. }
                    )))
                ) {
                    self.pass_on(Ok(VoiceInputEvent::Capture(CaptureEvent::Discontinuity {
                        at_ms,
                    })));
                }
            }
            Ok(VoiceInputEvent::CaptureMetadata(metadata)) => {
                self.record(|recorder| recorder.record_capture_metadata(&metadata))
                    .await;
            }
            Ok(VoiceInputEvent::CaptureFinish(finish)) => {
                let result = match self.recorder.as_ref() {
                    Some(recorder) => recorder
                        .lock()
                        .await
                        .confirm_capture_boundary(finish.boundary())
                        .map_err(|_| AdapterError::new("recording boundary confirmation failed")),
                    None => Err(AdapterError::new("timed recording is unavailable")),
                };
                finish.complete(result);
            }
            event => self.pass_on(event),
        }
    }

    /// Applies one write to the recording. A recording that was finalized under the session is
    /// simply no longer fed; a failed write marks it incomplete, stops feeding it, and tells the
    /// loop so the client learns the recording is partial while the meeting goes on. A safety
    /// limit is reported as it is reached, and a limit that closed the recording ends feeding.
    async fn record(
        &mut self,
        write: impl FnOnce(&mut SessionRecorder) -> Result<(), RuntimeError>,
    ) {
        let Some(recorder) = self.recorder.clone() else {
            return;
        };
        let mut guard = recorder.lock().await;
        let result = write(&mut guard);
        for (limit, state) in guard.take_limit_notices() {
            if state == RecordingLimitState::Stopped {
                self.recorder = None;
            }
            self.notify(RecorderNotice::Limit(limit, state));
        }
        let Err(error) = result else {
            return;
        };
        self.recorder = None;
        if error.kind() == RuntimeErrorKind::InvalidState {
            return;
        }
        guard.mark_incomplete();
        drop(guard);
        self.notify(RecorderNotice::Failure(error));
    }

    fn pass_on(&mut self, event: Result<VoiceInputEvent, AdapterError>) {
        if self.forward.is_closed() {
            return;
        }
        if self.unforwarded.is_empty() && !self.dropped {
            match self.forward.try_send(event) {
                Ok(()) => return,
                Err(mpsc::error::TrySendError::Closed(_)) => return,
                Err(mpsc::error::TrySendError::Full(event)) => {
                    self.unforwarded.push_back(event);
                    return;
                }
            }
        }
        if self.unforwarded.len() >= MAX_UNFORWARDED_INPUT_EVENTS {
            self.unforwarded.pop_front();
            self.dropped = true;
        }
        self.unforwarded.push_back(event);
    }
}

enum LoopExit {
    Shutdown(oneshot::Sender<()>),
    ConsumerDropped,
    Fatal(RuntimeError),
}

async fn wait_for_completion(
    completion: &mut Option<JoinHandle<Result<(), AdapterError>>>,
) -> Result<Result<(), AdapterError>, JoinError> {
    match completion.as_mut() {
        Some(completion) => completion.await,
        None => pending().await,
    }
}

async fn recv_turn_event(events: &mut Option<StreamingTurnEventStream>) -> Option<RuntimeEvent> {
    match events.as_mut() {
        Some(events) => events.recv().await,
        None => pending().await,
    }
}

#[derive(Clone)]
enum PendingDelivery {
    Reliable(VoiceSessionEvent),
    Partial { segment_id: u64, text: String },
}

async fn deliver_pending_event(
    events: mpsc::Sender<VoiceSessionEvent>,
    session_id: SessionId,
    delivery: Option<PendingDelivery>,
) -> Option<PendingDelivery> {
    let delivery = delivery?;
    let event = match &delivery {
        PendingDelivery::Reliable(event) => event.clone(),
        PendingDelivery::Partial { segment_id, text } => VoiceSessionEvent::TranscriptPartial {
            session_id,
            segment_id: *segment_id,
            text: text.clone(),
        },
    };
    if matches!(&delivery, PendingDelivery::Reliable(_)) {
        events.reserve().await.ok()?.send(event);
    } else {
        let mut permits = events.reserve_many(RELIABLE_EVENT_RESERVE + 1).await.ok()?;
        permits
            .next()
            .expect("partial delivery reserved one usable permit")
            .send(event);
    }
    Some(delivery)
}

async fn cleanup_with_timeout<T>(
    operation: &'static str,
    future: impl Future<Output = T>,
) -> Result<T, RuntimeError> {
    tokio::time::timeout(CLEANUP_TIMEOUT, future)
        .await
        .map_err(|_| cleanup_timeout_error(operation))
}

async fn await_completion_cleanup(
    mut completion: JoinHandle<Result<(), AdapterError>>,
) -> Result<(), RuntimeError> {
    match cleanup_with_timeout("voice sidecar completion", &mut completion).await {
        Ok(_) => Ok(()),
        Err(error) => {
            completion.abort();
            let _ = completion.await;
            Err(error)
        }
    }
}

fn active_turn_id(state: VoiceLoopState) -> Option<TurnId> {
    match state {
        VoiceLoopState::Responding { turn_id, .. } => Some(turn_id),
        VoiceLoopState::Listening | VoiceLoopState::Ending => None,
    }
}

fn completion_failure(completion: Result<Result<(), AdapterError>, JoinError>) -> RuntimeError {
    match completion {
        Ok(Ok(())) => adapter_message(
            RuntimeStage::VoiceSidecar,
            "voice I/O session ended unexpectedly",
        ),
        Ok(Err(error)) => voice_io_error(error),
        Err(_) => adapter_message(
            RuntimeStage::VoiceSidecar,
            "voice I/O session completion task failed",
        ),
    }
}

fn voice_io_error(error: AdapterError) -> RuntimeError {
    let stage = error.stage().unwrap_or(RuntimeStage::VoiceSidecar);
    adapter_runtime_error(stage, error)
}

fn is_recognition_failure(error: &AdapterError) -> bool {
    error.stage() == Some(RuntimeStage::SpeechRecognizer)
}

fn wall_clock_now() -> UnixTimestampMillis {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        });
    UnixTimestampMillis::new(millis)
        .unwrap_or_else(|_| UnixTimestampMillis::new(0).expect("zero is a valid timestamp"))
}

fn session_failure(session_id: SessionId, error: RuntimeError) -> VoiceSessionEvent {
    VoiceSessionEvent::SessionFailed {
        session_id,
        error,
        recovery: RecoveryDisposition::NewSession,
    }
}

fn adapter_runtime_error(stage: RuntimeStage, error: AdapterError) -> RuntimeError {
    RuntimeError::new(RuntimeErrorKind::Adapter, stage, error.message())
}

fn adapter_message(stage: RuntimeStage, message: &'static str) -> RuntimeError {
    RuntimeError::new(RuntimeErrorKind::Adapter, stage, message)
}

fn runtime_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::new(
        RuntimeErrorKind::InvalidState,
        RuntimeStage::Runtime,
        message,
    )
}

/// The recoverable failure published when the voice loop stops while its recording goes on:
/// no more transcripts or responses in this session, recording continues until stop. Its
/// pair (invalid state, voice sidecar) is used by no other failure, so a client can tell it
/// from a provider failure and relaunch the voice session; the stop then reports the cause.
fn voice_loop_stopped() -> RuntimeError {
    RuntimeError::new(
        RuntimeErrorKind::InvalidState,
        RuntimeStage::VoiceSidecar,
        "voice loop stopped; transcripts and responses ended, recording continues until stop",
    )
}

fn responses_stopped() -> RuntimeError {
    runtime_error("voice responses stopped after the voice session failed")
}

fn cleanup_timeout_error(operation: &'static str) -> RuntimeError {
    runtime_error(format!(
        "voice session cleanup timed out during {operation}"
    ))
}

async fn wait_for_startup_shutdown(
    commands: &mut mpsc::Receiver<SessionCommand>,
) -> oneshot::Sender<()> {
    loop {
        match commands.recv().await {
            Some(SessionCommand::BargeIn { completion, .. }) => {
                let _ = completion.send(());
            }
            Some(SessionCommand::PauseCapture { completion }) => {
                let _ = completion.send(Err(runtime_error("voice capture is not active")));
            }
            Some(SessionCommand::ResumeCapture { completion }) => {
                let _ = completion.send(Err(runtime_error("voice capture is not paused")));
            }
            Some(SessionCommand::AuthorizeResponse { completion, .. }) => {
                let _ =
                    completion.send(Err(runtime_error("voice response segment is not pending")));
            }
            Some(SessionCommand::SkipResponse { completion, .. }) => {
                let _ =
                    completion.send(Err(runtime_error("voice response segment is not pending")));
            }
            Some(SessionCommand::Shutdown { completion }) => return completion,
            None => return closed_completion(),
        }
    }
}

fn closed_completion() -> oneshot::Sender<()> {
    let (completion, completed) = oneshot::channel();
    drop(completed);
    completion
}

#[cfg(test)]
mod tests {
    use conversation_model_adapters::{
        AdapterError, AdapterFuture, AudioFrame, CaptureEvent, ContinuousAudioOutput,
        GenerationLanguageRequest, GenerationTextDelta, MockContinuousAudioOutput,
        MockGenerationLanguageModel, MockStreamingSpeechSynthesizer, MockVoiceCaptureControl,
        PcmFormat, PcmSampleFormat, PlaybackReceipt, RecognitionHypothesis,
    };
    use conversation_protocol::{
        ComponentDescriptor, ComponentKind, ConversationMode, ExecutionLocation, PersonaProfile,
        PrivacyMode, ResponseControls, RuntimeStage, UtteranceId,
    };
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::Notify;

    use super::*;
    use crate::ConversationQualityController;

    #[derive(Default)]
    struct BlockingLanguage {
        started: Arc<Notify>,
    }

    struct CountingLanguage(Arc<AtomicUsize>);

    #[derive(Default)]
    struct DelayedFlushOutput {
        flush_started: Notify,
        release_flush: Notify,
    }

    impl ContinuousAudioOutput for DelayedFlushOutput {
        fn enqueue<'a>(
            &'a self,
            _frame: AudioFrame,
            _cancellation: CancellationToken,
        ) -> AdapterFuture<'a, PlaybackReceipt> {
            Box::pin(async { Err(AdapterError::new("test does not enqueue audio")) })
        }

        fn flush<'a>(
            &'a self,
            _session_id: SessionId,
            generation_id: GenerationId,
        ) -> AdapterFuture<'a, PlaybackReceipt> {
            Box::pin(async move {
                self.flush_started.notify_one();
                self.release_flush.notified().await;
                Ok(PlaybackReceipt::new(generation_id, PlaybackState::Flushed))
            })
        }
    }

    impl GenerationLanguageModel for CountingLanguage {
        fn stream(
            &self,
            _request: GenerationLanguageRequest,
            cancellation: CancellationToken,
        ) -> mpsc::Receiver<Result<GenerationTextDelta, AdapterError>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            let (sender, receiver) = mpsc::channel(1);
            tokio::spawn(async move {
                cancellation.cancelled().await;
                drop(sender);
            });
            receiver
        }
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

    #[tokio::test(start_paused = true)]
    async fn already_finalized_wording_is_immediate_and_not_merged_in_either_response_mode() {
        use conversation_model_adapters::FinalizedUtterance;
        for response_mode in [
            VoiceResponseMode::Automatic,
            VoiceResponseMode::ExternalGate,
        ] {
            let session_id = SessionId::new(1);
            let policy = VoiceSessionPolicy::new(
                session_id,
                PrivacyMode::Cloud,
                200,
                600,
                [ComponentDescriptor::new(
                    ComponentKind::SpeechRecognition,
                    "remote-recognition",
                    ExecutionLocation::Remote,
                )],
            )
            .unwrap();
            let context = ConversationContext::new(ConversationQualityController::new(
                PersonaProfile::default(),
                ResponseControls::default(),
                ConversationMode::DirectAnswer,
            ));
            let turn_runtime = StreamingTurnRuntime::new(
                context.clone(),
                Arc::new(BlockingLanguage::default()),
                Arc::new(MockStreamingSpeechSynthesizer::new([])),
                Arc::new(MockContinuousAudioOutput::new()),
            );
            let (_input, input_receiver) = mpsc::channel(1);
            let (_commands, command_receiver) = mpsc::channel(1);
            let (event_sender, mut events) = mpsc::channel(SESSION_EVENT_BUFFER_SIZE);
            let mut loop_ = VoiceLoop::new(
                policy,
                VoiceLoopDependencies {
                    input_events: input_receiver,
                    capture: Arc::new(MockVoiceCaptureControl::new()),
                    completion: tokio::spawn(async { Ok(()) }),
                    turn_runtime,
                    commands: command_receiver,
                    events: event_sender,
                    cancellation: CancellationToken::new(),
                    recorder: None,
                    response_mode,
                    context,
                    speaker_identity: None,
                },
            );
            tokio::time::advance(Duration::from_millis(9000)).await;
            let mut accepted = Vec::new();
            let evidence = conversation_protocol::UtteranceCaptureEvidence {
                capture: Some(conversation_protocol::SourceSampleRange {
                    clock_domain_id: "source-process".into(),
                    capture_epoch: 1,
                    first_frame_sequence: 1,
                    last_frame_sequence: 1,
                    source_start_sample: 1000,
                    source_end_sample: 2000,
                    sample_rate_hz: 24000,
                }),
                live_coverage: Some(conversation_protocol::WholeFrameNominalEnvelope {
                    host_start_ns: 1_000_000_000,
                    host_end_ns: 2_000_000_000,
                    first_frame_host_end_ns: 2_000_000_000,
                    capture_uncertainty_ns: None,
                    known_rounding_allowance_ns: 1,
                }),
                capture_unavailable_reason: None,
            };
            for (id, text) in [(1, "first"), (2, "second")] {
                accepted.push(
                    loop_
                        .handle_input(Some(Ok(VoiceInputEvent::Recognition(
                            RecognitionEvent::FinalizedUtterance(
                                FinalizedUtterance::new(id, text)
                                    .unwrap()
                                    .with_capture_evidence(evidence.clone())
                                    .unwrap(),
                            ),
                        ))))
                        .await
                        .is_none(),
                );
            }
            let mut finals = Vec::new();
            let mut wire_finals = Vec::new();
            while let Ok(event) = events.try_recv() {
                if matches!(event, VoiceSessionEvent::TranscriptFinal { .. }) {
                    let message = conversation_protocol::GatewayMessage::VoiceEvent {
                        event: conversation_protocol::ClientVoiceSessionEvent::try_from(
                            event.clone(),
                        )
                        .unwrap(),
                    };
                    wire_finals.push(
                        serde_json::from_slice::<serde_json::Value>(
                            &conversation_protocol::encode_gateway_message_for_version(&message, 4)
                                .unwrap(),
                        )
                        .unwrap(),
                    );
                }
                if let VoiceSessionEvent::TranscriptFinal {
                    segment_id,
                    text,
                    turn_id,
                    ..
                } = event
                {
                    finals.push((segment_id, text, turn_id));
                }
            }
            loop_.cleanup_active_turn().await.unwrap();
            loop_.cancellation.cancel();
            loop_.completion.take().unwrap().await.unwrap().unwrap();
            assert_eq!(
                accepted,
                [true, true],
                "already-finalized events must bypass fragment accumulation"
            );
            assert_eq!(
                finals.len(),
                2,
                "wording must not wait for response playback or local silence"
            );
            assert_eq!(
                (&finals[0].1, &finals[1].1),
                (&"first".to_owned(), &"second".to_owned())
            );
            assert_eq!(
                finals[1].2, None,
                "second Automatic response cannot overwrite the first active turn"
            );
            assert_eq!(
                wire_finals[0]["event"]["capture"]["source_start_sample"],
                "1000"
            );
            assert_eq!(
                wire_finals[0]["event"]["capture"]["source_end_sample"],
                "2000"
            );
            assert_eq!(
                wire_finals[0]["event"]["live_coverage"]["host_start_ns"],
                "1000000000"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn finalized_wording_is_cleaned_in_place_or_dropped_in_either_response_mode() {
        use conversation_model_adapters::FinalizedUtterance;
        for response_mode in [
            VoiceResponseMode::Automatic,
            VoiceResponseMode::ExternalGate,
        ] {
            let policy = VoiceSessionPolicy::new(
                SessionId::new(1),
                PrivacyMode::Cloud,
                200,
                600,
                [ComponentDescriptor::new(
                    ComponentKind::SpeechRecognition,
                    "remote-recognition",
                    ExecutionLocation::Remote,
                )],
            )
            .unwrap();
            let context = ConversationContext::new(ConversationQualityController::new(
                PersonaProfile::default(),
                ResponseControls::default(),
                ConversationMode::DirectAnswer,
            ));
            let turn_runtime = StreamingTurnRuntime::new(
                context.clone(),
                Arc::new(BlockingLanguage::default()),
                Arc::new(MockStreamingSpeechSynthesizer::new([])),
                Arc::new(MockContinuousAudioOutput::new()),
            );
            let (_input, input_receiver) = mpsc::channel(1);
            let (_commands, command_receiver) = mpsc::channel(1);
            let (event_sender, mut events) = mpsc::channel(SESSION_EVENT_BUFFER_SIZE);
            let mut loop_ = VoiceLoop::new(
                policy,
                VoiceLoopDependencies {
                    input_events: input_receiver,
                    capture: Arc::new(MockVoiceCaptureControl::new()),
                    completion: tokio::spawn(async { Ok(()) }),
                    turn_runtime,
                    commands: command_receiver,
                    events: event_sender,
                    cancellation: CancellationToken::new(),
                    recorder: None,
                    response_mode,
                    context: context.clone(),
                    speaker_identity: None,
                },
            );
            let mut outcomes = Vec::new();
            for (id, text) in [
                (1, "Thanks for watching!"),
                (1, "late"),
                (2, "[music] Book the room."),
            ] {
                outcomes.push(
                    loop_
                        .handle_input(Some(Ok(VoiceInputEvent::Recognition(
                            RecognitionEvent::FinalizedUtterance(
                                FinalizedUtterance::new(id, text).unwrap(),
                            ),
                        ))))
                        .await
                        .is_none(),
                );
            }
            assert_eq!(
                outcomes,
                [true, false, true],
                "a dropped final still consumes its ordered identity"
            );
            let mut finals = Vec::new();
            while let Ok(event) = events.try_recv() {
                if let VoiceSessionEvent::TranscriptFinal {
                    segment_id, text, ..
                } = event
                {
                    finals.push((segment_id, text));
                }
            }
            assert_eq!(finals, [(2, "Book the room.".to_owned())]);
            if response_mode == VoiceResponseMode::ExternalGate {
                assert_eq!(loop_.pending_order, [2]);
                assert!(context.active_turn().await.is_none());
            } else {
                assert!(loop_.automatic_responses.is_empty());
                assert!(
                    loop_.turn_events.is_some(),
                    "the cleaned final starts its turn"
                );
            }
            let stats = loop_.transcript_cleanup.snapshot();
            assert_eq!((stats.finals_dropped, stats.finals_cleaned), (1, 1));
            assert_eq!(stats.removals.known_hallucinations, 1);
            assert_eq!(stats.removals.noise_markers, 1);
            loop_.cleanup_active_turn().await.unwrap();
            loop_.cancellation.cancel();
            loop_.completion.take().unwrap().await.unwrap().unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn finalized_response_capacity_and_external_authorization_preserve_active_turn() {
        for response_mode in [
            VoiceResponseMode::Automatic,
            VoiceResponseMode::ExternalGate,
        ] {
            let session_id = SessionId::new(1);
            let context = ConversationContext::new(ConversationQualityController::new(
                PersonaProfile::default(),
                ResponseControls::default(),
                ConversationMode::DirectAnswer,
            ));
            let policy = VoiceSessionPolicy::new(
                session_id,
                PrivacyMode::Cloud,
                200,
                600,
                [ComponentDescriptor::new(
                    ComponentKind::SpeechRecognition,
                    "remote-recognition",
                    ExecutionLocation::Remote,
                )],
            )
            .unwrap();
            let cancellation = CancellationToken::new();
            let completion_cancel = cancellation.clone();
            let (_input, input_events) = mpsc::channel(1);
            let (commands, command_events) = mpsc::channel(1);
            let (event_sender, mut events) = mpsc::channel(SESSION_EVENT_BUFFER_SIZE);
            let mut loop_ = VoiceLoop::new(
                policy,
                VoiceLoopDependencies {
                    input_events,
                    capture: Arc::new(MockVoiceCaptureControl::new()),
                    completion: tokio::spawn(async move {
                        completion_cancel.cancelled().await;
                        Ok(())
                    }),
                    turn_runtime: StreamingTurnRuntime::new(
                        context.clone(),
                        Arc::new(BlockingLanguage::default()),
                        Arc::new(MockStreamingSpeechSynthesizer::new([])),
                        Arc::new(MockContinuousAudioOutput::new()),
                    ),
                    commands: command_events,
                    events: event_sender,
                    cancellation,
                    recorder: None,
                    response_mode,
                    context,
                    speaker_identity: None,
                },
            );
            let mut observed = Vec::new();
            loop_
                .admit_finalized_utterance(FinalizedUtterance::new(1, "first").unwrap())
                .await
                .unwrap();
            if response_mode == VoiceResponseMode::ExternalGate {
                let history = vec![ConversationContextExchange::new("prior", "answer").unwrap()];
                assert_eq!(
                    loop_
                        .authorize_segment(session_id, 1, history.clone())
                        .await
                        .unwrap(),
                    TurnId::new(1)
                );
                loop_
                    .admit_finalized_utterance(FinalizedUtterance::new(2, "second").unwrap())
                    .await
                    .unwrap();
                assert!(loop_
                    .authorize_segment(session_id, 2, history.clone())
                    .await
                    .is_err());
                assert!(
                    matches!(loop_.pending_segments.get(&2),Some(PendingSegment::Pending(text, _)) if text=="second")
                );
                assert!(
                    matches!(loop_.state,VoiceLoopState::Responding {turn_id,..} if turn_id==TurnId::new(1))
                );
                loop_.interrupt_current_turn().await.unwrap();
                assert_eq!(
                    loop_
                        .authorize_segment(session_id, 2, history.clone())
                        .await
                        .unwrap(),
                    TurnId::new(2)
                );
                assert_eq!(
                    loop_
                        .authorize_segment(session_id, 2, history)
                        .await
                        .unwrap(),
                    TurnId::new(2)
                );
            } else {
                for id in 2..=34 {
                    while let Ok(event) = events.try_recv() {
                        observed.push(event);
                    }
                    let admitted = loop_
                        .admit_finalized_utterance(
                            FinalizedUtterance::new(id, format!("wording-{id}")).unwrap(),
                        )
                        .await;
                    assert_eq!(
                        admitted.is_ok(),
                        id <= 33,
                        "one active response plus exactly32 queued responses"
                    );
                }
                assert!(
                    matches!(loop_.state,VoiceLoopState::Responding {turn_id,..} if turn_id==TurnId::new(1))
                );
            }
            drop(commands);
            let terminal = loop_.run().await;
            while let Ok(event) = events.try_recv() {
                observed.push(event);
            }
            let finals = observed
                .iter()
                .filter(|event| matches!(event, VoiceSessionEvent::TranscriptFinal { .. }))
                .count();
            let links = observed
                .iter()
                .filter(|event| matches!(event, VoiceSessionEvent::ResponseAuthorized { .. }))
                .count();
            if response_mode == VoiceResponseMode::ExternalGate {
                assert_eq!((finals, links), (2, 2));
                assert!(matches!(terminal, VoiceSessionEvent::SessionEnded { .. }));
            } else {
                assert_eq!((finals, links), (34, 1));
                assert!(observed.iter().any(|event|matches!(event,VoiceSessionEvent::ResponseSkipped {segment_id:34,reason,..} if reason=="automatic_response_queue_full")));
                assert!(matches!(terminal, VoiceSessionEvent::SessionFailed { .. }));
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn finalized_response_closed_consumer_keeps_the_started_turn_owned_until_cleanup() {
        for mode in [
            VoiceResponseMode::Automatic,
            VoiceResponseMode::ExternalGate,
        ] {
            let session_id = SessionId::new(1);
            let context = ConversationContext::new(ConversationQualityController::new(
                PersonaProfile::default(),
                ResponseControls::default(),
                ConversationMode::DirectAnswer,
            ));
            let policy = VoiceSessionPolicy::new(
                session_id,
                PrivacyMode::Cloud,
                200,
                600,
                [ComponentDescriptor::new(
                    ComponentKind::SpeechRecognition,
                    "remote-recognition",
                    ExecutionLocation::Remote,
                )],
            )
            .unwrap();
            let (_input, input_events) = mpsc::channel(1);
            let (_commands, commands) = mpsc::channel(1);
            let (sender, mut events) = mpsc::channel(SESSION_EVENT_BUFFER_SIZE);
            let cancellation = CancellationToken::new();
            let completed = Arc::new(AtomicUsize::new(0));
            let finished = completed.clone();
            let worker_cancel = cancellation.clone();
            let mut loop_ = VoiceLoop::new(
                policy,
                VoiceLoopDependencies {
                    input_events,
                    commands,
                    events: sender,
                    cancellation,
                    capture: Arc::new(MockVoiceCaptureControl::new()),
                    completion: tokio::spawn(async move {
                        worker_cancel.cancelled().await;
                        finished.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    }),
                    turn_runtime: StreamingTurnRuntime::new(
                        context.clone(),
                        Arc::new(BlockingLanguage::default()),
                        Arc::new(MockStreamingSpeechSynthesizer::new([])),
                        Arc::new(MockContinuousAudioOutput::new()),
                    ),
                    recorder: None,
                    response_mode: mode,
                    context: context.clone(),
                    speaker_identity: None,
                },
            );
            loop_
                .admit_finalized_utterance(FinalizedUtterance::new(1, "wording").unwrap())
                .await
                .unwrap();
            if mode == VoiceResponseMode::ExternalGate {
                loop_
                    .authorize_segment(
                        session_id,
                        1,
                        vec![ConversationContextExchange::new("prior", "answer").unwrap()],
                    )
                    .await
                    .unwrap();
            }
            let observed: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
            assert_eq!(
                observed
                    .iter()
                    .filter(|event| matches!(
                        event,
                        VoiceSessionEvent::ResponseAuthorized { segment_id: 1, .. }
                    ))
                    .count(),
                1
            );
            assert!(loop_.turn_events.is_some());
            drop(events);
            let _terminal = loop_.run().await;
            assert_eq!(completed.load(Ordering::SeqCst), 1);
            // Reusing the actual context proves the started response was
            // aborted/finalized and released, not just its receiver dropped.
            let next = context
                .begin_turn(ConversationTurnSource::Text, "next")
                .await
                .unwrap();
            context.discard_turn(next.identity()).await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn finalized_response_shutdown_and_start_failure_are_explicit() {
        for failed_start in [false, true] {
            let session_id = SessionId::new(1);
            let context = ConversationContext::new(ConversationQualityController::new(
                PersonaProfile::default(),
                ResponseControls::default(),
                ConversationMode::DirectAnswer,
            ))
            // No turn identity is left to start with.
            .with_test_sequence_for_test(if failed_start { u64::MAX } else { 0 });
            let policy = VoiceSessionPolicy::new(
                session_id,
                PrivacyMode::Cloud,
                200,
                600,
                [ComponentDescriptor::new(
                    ComponentKind::SpeechRecognition,
                    "remote-recognition",
                    ExecutionLocation::Remote,
                )],
            )
            .unwrap();
            let cancellation = CancellationToken::new();
            let completion_cancel = cancellation.clone();
            let (_input, input_events) = mpsc::channel(1);
            let (commands, command_events) = mpsc::channel(1);
            let (event_sender, mut events) = mpsc::channel(SESSION_EVENT_BUFFER_SIZE);
            let mut loop_ = VoiceLoop::new(
                policy,
                VoiceLoopDependencies {
                    input_events,
                    capture: Arc::new(MockVoiceCaptureControl::new()),
                    completion: tokio::spawn(async move {
                        completion_cancel.cancelled().await;
                        Ok(())
                    }),
                    turn_runtime: StreamingTurnRuntime::new(
                        context.clone(),
                        Arc::new(BlockingLanguage::default()),
                        Arc::new(MockStreamingSpeechSynthesizer::new([])),
                        Arc::new(MockContinuousAudioOutput::new()),
                    ),
                    commands: command_events,
                    events: event_sender,
                    cancellation,
                    recorder: None,
                    response_mode: VoiceResponseMode::Automatic,
                    context: context.clone(),
                    speaker_identity: None,
                },
            );
            let first = loop_
                .admit_finalized_utterance(FinalizedUtterance::new(1, "first").unwrap())
                .await;
            if !failed_start {
                loop_
                    .admit_finalized_utterance(FinalizedUtterance::new(2, "second").unwrap())
                    .await
                    .unwrap();
            }
            drop(commands);
            let terminal = loop_.run().await;
            let observed: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
            assert_eq!(first.is_err(), failed_start);
            assert_eq!(
                observed
                    .iter()
                    .filter(|event| matches!(event, VoiceSessionEvent::TranscriptFinal { .. }))
                    .count(),
                if failed_start { 1 } else { 2 }
            );
            if failed_start {
                assert!(observed.iter().any(|event|matches!(event,VoiceSessionEvent::ResponseSkipped {segment_id:1,reason,..} if reason=="automatic_response_start_failed")),"published wording must get an explicit failed response disposition");
            } else {
                assert!(
                    matches!(terminal, VoiceSessionEvent::SessionFailed { .. }),
                    "unadmitted queued responses must not become a successful session completion"
                );
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn finalized_response_queue_links_once_after_interruption_without_republishing_text() {
        let session_id = SessionId::new(1);
        let context = ConversationContext::new(ConversationQualityController::new(
            PersonaProfile::default(),
            ResponseControls::default(),
            ConversationMode::DirectAnswer,
        ));
        let policy = VoiceSessionPolicy::new(
            session_id,
            PrivacyMode::Cloud,
            200,
            600,
            [ComponentDescriptor::new(
                ComponentKind::SpeechRecognition,
                "remote-recognition",
                ExecutionLocation::Remote,
            )],
        )
        .unwrap();
        let cancellation = CancellationToken::new();
        let completion_cancel = cancellation.clone();
        let (input, input_receiver) = mpsc::channel(4);
        let (commands, command_receiver) = mpsc::channel(4);
        let (event_sender, mut events) = mpsc::channel(SESSION_EVENT_BUFFER_SIZE);
        let loop_ = VoiceLoop::new(
            policy,
            VoiceLoopDependencies {
                input_events: input_receiver,
                capture: Arc::new(MockVoiceCaptureControl::new()),
                completion: tokio::spawn(async move {
                    completion_cancel.cancelled().await;
                    Ok(())
                }),
                turn_runtime: StreamingTurnRuntime::new(
                    context.clone(),
                    Arc::new(BlockingLanguage::default()),
                    Arc::new(MockStreamingSpeechSynthesizer::new([])),
                    Arc::new(MockContinuousAudioOutput::new()),
                ),
                commands: command_receiver,
                events: event_sender,
                cancellation,
                recorder: None,
                response_mode: VoiceResponseMode::Automatic,
                context,
                speaker_identity: None,
            },
        );
        let running = tokio::spawn(loop_.run());
        for (id, text) in [(1, "first"), (2, "second")] {
            input
                .send(Ok(VoiceInputEvent::Recognition(
                    RecognitionEvent::FinalizedUtterance(
                        FinalizedUtterance::new(id, text).unwrap(),
                    ),
                )))
                .await
                .unwrap();
        }
        let mut observed = Vec::new();
        let before_interrupt = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let event = events.recv().await.unwrap();
                let second = matches!(
                    event,
                    VoiceSessionEvent::TranscriptFinal { segment_id: 2, .. }
                );
                observed.push(event);
                if second {
                    break;
                }
            }
        })
        .await;
        let (completion, completed) = oneshot::channel();
        commands
            .send(SessionCommand::BargeIn {
                turn_id: TurnId::new(1),
                generation_id: GenerationId::new(1),
                completion,
            })
            .await
            .unwrap();
        completed.await.unwrap();
        let linked = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let event = events.recv().await.unwrap();
                let second = matches!(event,VoiceSessionEvent::ResponseAuthorized {segment_id:2,turn_id,..} if turn_id==TurnId::new(2));
                observed.push(event);
                if second {break;}
            }
        }).await;
        let (completion, completed) = oneshot::channel();
        commands
            .send(SessionCommand::Shutdown { completion })
            .await
            .unwrap();
        completed.await.unwrap();
        let terminal = running.await.unwrap();
        while let Ok(event) = events.try_recv() {
            observed.push(event);
        }
        assert!(
            before_interrupt.is_ok(),
            "B wording must be visible while A is responding"
        );
        assert!(
            linked.is_ok(),
            "queued B must receive its response link after A is interrupted"
        );
        assert!(matches!(terminal, VoiceSessionEvent::SessionEnded { .. }));
        assert_eq!(
            observed
                .iter()
                .filter(|event| matches!(
                    event,
                    VoiceSessionEvent::TranscriptFinal {
                        segment_id: 2,
                        turn_id: None,
                        ..
                    }
                ))
                .count(),
            1
        );
        assert_eq!(
            observed
                .iter()
                .filter(|event| matches!(
                    event,
                    VoiceSessionEvent::ResponseAuthorized { segment_id: 2, .. }
                ))
                .count(),
            1
        );
    }

    #[tokio::test(start_paused = true)]
    async fn failed_finalization_publish_aborts_the_started_turn() {
        let session_id = SessionId::new(1);
        let policy = VoiceSessionPolicy::new(
            session_id,
            PrivacyMode::LocalOnly,
            200,
            600,
            [ComponentDescriptor::new(
                ComponentKind::SpeechRecognition,
                "local-recognition",
                ExecutionLocation::Local,
            )],
        )
        .unwrap();
        let context = ConversationContext::new(ConversationQualityController::new(
            PersonaProfile::default(),
            ResponseControls::default(),
            ConversationMode::DirectAnswer,
        ));
        let turn_runtime = StreamingTurnRuntime::new(
            context.clone(),
            Arc::new(BlockingLanguage::default()),
            Arc::new(MockStreamingSpeechSynthesizer::new([])),
            Arc::new(MockContinuousAudioOutput::new()),
        );
        let (_input, input_receiver) = mpsc::channel(1);
        let (_commands, command_receiver) = mpsc::channel(1);
        let (event_sender, event_receiver) = mpsc::channel(SESSION_EVENT_BUFFER_SIZE);
        drop(event_receiver);
        let mut voice_loop = VoiceLoop::new(
            policy,
            VoiceLoopDependencies {
                input_events: input_receiver,
                capture: Arc::new(MockVoiceCaptureControl::new()),
                completion: tokio::spawn(async { Ok(()) }),
                turn_runtime,
                commands: command_receiver,
                events: event_sender,
                cancellation: CancellationToken::new(),
                recorder: None,
                response_mode: VoiceResponseMode::Automatic,
                context: context.clone(),
                speaker_identity: None,
            },
        );
        voice_loop
            .finalizer
            .observe_hypothesis(RecognitionHypothesis::engine_final(1, "hello"), 0);
        voice_loop.active_segment_id = Some(1);
        voice_loop
            .finalizer
            .observe_activity(VoiceActivity::SpeechEnded { at_ms: 0 });
        tokio::time::advance(Duration::from_millis(600)).await;

        let error = voice_loop.start_ready_turn().await.unwrap_err();

        assert_eq!(
            error.message(),
            "voice session event stream closed during finalization"
        );
        assert!(voice_loop.turn_events.is_none());
        assert_eq!(context.active_turn().await, None);
        let next = context
            .begin_turn(ConversationTurnSource::Text, "next")
            .await
            .expect("aborted finalization must release the shared context");
        context.discard_turn(next.identity()).await.unwrap();
    }

    #[tokio::test]
    async fn interrupt_timing_waits_for_the_output_flush_acknowledgement() {
        let session_id = SessionId::new(1);
        let policy = VoiceSessionPolicy::new(
            session_id,
            PrivacyMode::Cloud,
            200,
            600,
            [ComponentDescriptor::new(
                ComponentKind::SpeechRecognition,
                "remote-recognition",
                ExecutionLocation::Remote,
            )],
        )
        .unwrap();
        let context = ConversationContext::new(ConversationQualityController::new(
            PersonaProfile::default(),
            ResponseControls::default(),
            ConversationMode::DirectAnswer,
        ));
        let output = Arc::new(DelayedFlushOutput::default());
        let turn_runtime = StreamingTurnRuntime::new(
            context.clone(),
            Arc::new(BlockingLanguage::default()),
            Arc::new(MockStreamingSpeechSynthesizer::new([])),
            output.clone(),
        );
        let (_input, input_receiver) = mpsc::channel(1);
        let (_commands, command_receiver) = mpsc::channel(1);
        let (event_sender, mut events) = mpsc::channel(SESSION_EVENT_BUFFER_SIZE);
        let mut loop_ = VoiceLoop::new(
            policy,
            VoiceLoopDependencies {
                input_events: input_receiver,
                capture: Arc::new(MockVoiceCaptureControl::new()),
                completion: tokio::spawn(async { Ok(()) }),
                turn_runtime,
                commands: command_receiver,
                events: event_sender,
                cancellation: CancellationToken::new(),
                recorder: None,
                response_mode: VoiceResponseMode::ExternalGate,
                context,
                speaker_identity: None,
            },
        );
        loop_
            .register_pending_segment(9, "agenda".to_owned(), 1)
            .await
            .unwrap();
        let turn_id = loop_
            .authorize_segment(
                session_id,
                9,
                vec![ConversationContextExchange::new("prior", "context").unwrap()],
            )
            .await
            .unwrap();
        for _ in 0..4 {
            events.try_recv().expect("setup lifecycle event is queued");
        }

        let interrupt = loop_.interrupt_current_turn();
        tokio::pin!(interrupt);
        tokio::select! {
            _ = output.flush_started.notified() => {}
            result = &mut interrupt => panic!("interrupt completed before flush acknowledgement: {result:?}"),
        }
        assert!(
            events.try_recv().is_err(),
            "flush timing must not be reported before the selected output acknowledges the generation"
        );

        output.release_flush.notify_one();
        interrupt.await.unwrap();
        let observed = std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>();
        assert!(observed.iter().any(|event| matches!(
            event,
            VoiceSessionEvent::Timing {
                session_id: observed_session,
                turn_id: Some(observed_turn),
                milestone: VoiceTimingMilestone::PlaybackFlushAcknowledged,
                ..
            } if *observed_session == session_id && *observed_turn == turn_id
        )));
    }

    #[tokio::test]
    async fn external_gate_records_capture_final_and_authorization_before_response_work() {
        let session_id = SessionId::new(1);
        let policy = VoiceSessionPolicy::new(
            session_id,
            PrivacyMode::Cloud,
            200,
            600,
            [ComponentDescriptor::new(
                ComponentKind::SpeechRecognition,
                "remote-recognition",
                ExecutionLocation::Remote,
            )],
        )
        .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let context = ConversationContext::new(ConversationQualityController::new(
            PersonaProfile::default(),
            ResponseControls::default(),
            ConversationMode::DirectAnswer,
        ));
        let turn_runtime = StreamingTurnRuntime::new(
            context.clone(),
            Arc::new(CountingLanguage(Arc::clone(&calls))),
            Arc::new(MockStreamingSpeechSynthesizer::new([])),
            Arc::new(MockContinuousAudioOutput::new()),
        );
        let (_input, input_receiver) = mpsc::channel(1);
        let (_commands, command_receiver) = mpsc::channel(1);
        let (event_sender, mut events) = mpsc::channel(SESSION_EVENT_BUFFER_SIZE);
        let mut loop_ = VoiceLoop::new(
            policy,
            VoiceLoopDependencies {
                input_events: input_receiver,
                capture: Arc::new(MockVoiceCaptureControl::new()),
                completion: tokio::spawn(async { Ok(()) }),
                turn_runtime,
                commands: command_receiver,
                events: event_sender,
                cancellation: CancellationToken::new(),
                recorder: None,
                response_mode: VoiceResponseMode::ExternalGate,
                context,
                speaker_identity: None,
            },
        );
        let frame = AudioFrame::new(
            TurnId::new(1),
            GenerationId::new(1),
            UtteranceId::new(1),
            0,
            PcmFormat::new(16_000, 1, PcmSampleFormat::Signed16LittleEndian).unwrap(),
            vec![0; 320],
        )
        .unwrap();

        loop_
            .handle_input(Some(Ok(VoiceInputEvent::Capture(CaptureEvent::Frame(
                frame.clone(),
            )))))
            .await;
        loop_
            .handle_input(Some(Ok(VoiceInputEvent::Capture(CaptureEvent::Frame(
                frame,
            )))))
            .await;
        loop_
            .register_pending_segment(9, "agenda".to_owned(), 1)
            .await
            .unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "authorization is caller policy"
        );
        let turn_id = loop_
            .authorize_segment(
                session_id,
                9,
                vec![ConversationContextExchange::new("prior", "context").unwrap()],
            )
            .await
            .unwrap();

        let observed = (0..5)
            .map(|_| {
                events
                    .try_recv()
                    .expect("timing and lifecycle event is queued")
            })
            .collect::<Vec<_>>();
        assert!(matches!(
            observed[0],
            VoiceSessionEvent::Timing {
                session_id: observed_session,
                turn_id: None,
                milestone: VoiceTimingMilestone::AudioReceived,
                ..
            } if observed_session == session_id
        ));
        assert!(matches!(
            observed[1],
            VoiceSessionEvent::TranscriptFinal {
                session_id: observed_session,
                segment_id: 9,
                turn_id: None,
                ..
            } if observed_session == session_id
        ));
        assert!(matches!(
            observed[2],
            VoiceSessionEvent::Timing {
                session_id: observed_session,
                turn_id: None,
                milestone: VoiceTimingMilestone::TranscriptFinal,
                ..
            } if observed_session == session_id
        ));
        assert!(matches!(
            observed[3],
            VoiceSessionEvent::ResponseAuthorized {
                session_id: observed_session,
                segment_id: 9,
                turn_id: observed_turn,
            } if observed_session == session_id && observed_turn == turn_id
        ));
        assert!(matches!(
            observed[4],
            VoiceSessionEvent::Timing {
                session_id: observed_session,
                turn_id: Some(observed_turn),
                milestone: VoiceTimingMilestone::ResponseAuthorized,
                ..
            } if observed_session == session_id && observed_turn == turn_id
        ));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "starting a turn is not its first delta"
        );
    }

    #[tokio::test]
    async fn external_gate_defers_ten_finalized_segments_until_one_is_authorized() {
        let session_id = SessionId::new(1);
        let policy = VoiceSessionPolicy::new(
            session_id,
            PrivacyMode::LocalOnly,
            200,
            600,
            [ComponentDescriptor::new(
                ComponentKind::SpeechRecognition,
                "local-recognition",
                ExecutionLocation::Local,
            )],
        )
        .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let context = ConversationContext::new(ConversationQualityController::new(
            PersonaProfile::default(),
            ResponseControls::default(),
            ConversationMode::DirectAnswer,
        ));
        let speech = Arc::new(MockStreamingSpeechSynthesizer::new([]));
        let runtime = StreamingTurnRuntime::new(
            context.clone(),
            Arc::new(CountingLanguage(Arc::clone(&calls))),
            speech.clone(),
            Arc::new(MockContinuousAudioOutput::new()),
        );
        let (_input, input_receiver) = mpsc::channel(1);
        let (_commands, command_receiver) = mpsc::channel(1);
        let (event_sender, _events) = mpsc::channel(SESSION_EVENT_BUFFER_SIZE);
        let mut loop_ = VoiceLoop::new(
            policy,
            VoiceLoopDependencies {
                input_events: input_receiver,
                capture: Arc::new(MockVoiceCaptureControl::new()),
                completion: tokio::spawn(async { Ok(()) }),
                turn_runtime: runtime,
                commands: command_receiver,
                events: event_sender,
                cancellation: CancellationToken::new(),
                recorder: None,
                response_mode: VoiceResponseMode::ExternalGate,
                context: context.clone(),
                speaker_identity: None,
            },
        );
        for segment_id in 1..=10 {
            loop_
                .register_pending_segment(segment_id, format!("segment {segment_id}"), 1)
                .await
                .unwrap();
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "no language or TTS work starts before authorization"
        );
        assert!(
            speech.requests().is_empty(),
            "no TTS request starts before authorization"
        );
        let exchanges = vec![ConversationContextExchange::new("earlier", "context").unwrap()];
        for segment_id in 11..=33 {
            loop_
                .register_pending_segment(segment_id, format!("segment {segment_id}"), 1)
                .await
                .unwrap();
        }
        assert_eq!(loop_.pending_segments.len(), MAX_PENDING_SEGMENTS);
        assert!(loop_
            .authorize_segment(session_id, 1, exchanges.clone())
            .await
            .is_err());
        let turn_id = loop_
            .authorize_segment(session_id, 2, exchanges.clone())
            .await
            .unwrap();
        tokio::task::yield_now().await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            loop_
                .authorize_segment(session_id, 2, exchanges.clone())
                .await
                .unwrap(),
            turn_id
        );
        assert!(loop_
            .authorize_segment(SessionId::new(2), 3, exchanges.clone())
            .await
            .is_err());
        assert!(loop_
            .authorize_segment(session_id, 3, exchanges.clone())
            .await
            .is_err());
        assert!(matches!(
            loop_.pending_segments.get(&3),
            Some(PendingSegment::Pending(text, _)) if text == "segment 3"
        ));
        loop_.interrupt_current_turn().await.unwrap();
        let retried_turn_id = loop_
            .authorize_segment(session_id, 3, exchanges.clone())
            .await
            .unwrap();
        assert_ne!(retried_turn_id, turn_id);
        loop_
            .skip_segment(session_id, 4, "not addressed".to_owned())
            .await
            .unwrap();
        assert!(loop_
            .authorize_segment(session_id, 4, exchanges)
            .await
            .is_err());
        assert!(loop_
            .handle_input(Some(Err(AdapterError::new("recognition unavailable")
                .with_stage(RuntimeStage::SpeechRecognizer),)))
            .await
            .is_none());
        loop_
            .register_pending_segment(34, "after skip and provider recovery".to_owned(), 1)
            .await
            .unwrap();
        assert!(matches!(
            loop_.pending_segments.get(&34),
            Some(PendingSegment::Pending(text, _)) if text == "after skip and provider recovery"
        ));
    }

    /// A playback transport that is not attached: every flush fails, as the network bridge's
    /// does while it is disconnected.
    struct DisconnectedOutput;

    impl ContinuousAudioOutput for DisconnectedOutput {
        fn enqueue<'a>(
            &'a self,
            _frame: AudioFrame,
            _cancellation: CancellationToken,
        ) -> AdapterFuture<'a, PlaybackReceipt> {
            Box::pin(async { Err(AdapterError::new("test does not enqueue audio")) })
        }

        fn flush<'a>(
            &'a self,
            _session_id: SessionId,
            _generation_id: GenerationId,
        ) -> AdapterFuture<'a, PlaybackReceipt> {
            Box::pin(async { Err(AdapterError::new("network media bridge is not connected")) })
        }
    }

    /// A playback transport whose flush is never acknowledged, as a bridge that keeps capture
    /// running but withholds every flush ACK.
    struct UnacknowledgedFlushOutput;

    impl ContinuousAudioOutput for UnacknowledgedFlushOutput {
        fn enqueue<'a>(
            &'a self,
            _frame: AudioFrame,
            _cancellation: CancellationToken,
        ) -> AdapterFuture<'a, PlaybackReceipt> {
            Box::pin(async { Err(AdapterError::new("test does not enqueue audio")) })
        }

        fn flush<'a>(
            &'a self,
            _session_id: SessionId,
            _generation_id: GenerationId,
        ) -> AdapterFuture<'a, PlaybackReceipt> {
            Box::pin(std::future::pending())
        }
    }

    async fn responding_loop_with_disconnected_playback(
    ) -> (VoiceLoop, mpsc::Receiver<VoiceSessionEvent>, TurnId) {
        responding_loop_with_playback(Arc::new(DisconnectedOutput)).await
    }

    async fn responding_loop_with_playback(
        output: Arc<dyn ContinuousAudioOutput>,
    ) -> (VoiceLoop, mpsc::Receiver<VoiceSessionEvent>, TurnId) {
        responding_loop(Arc::new(BlockingLanguage::default()), output).await
    }

    async fn responding_loop(
        language: Arc<dyn GenerationLanguageModel>,
        output: Arc<dyn ContinuousAudioOutput>,
    ) -> (VoiceLoop, mpsc::Receiver<VoiceSessionEvent>, TurnId) {
        let session_id = SessionId::new(1);
        let policy = VoiceSessionPolicy::new(
            session_id,
            PrivacyMode::Cloud,
            200,
            600,
            [ComponentDescriptor::new(
                ComponentKind::SpeechRecognition,
                "remote-recognition",
                ExecutionLocation::Remote,
            )],
        )
        .unwrap();
        let context = ConversationContext::new(ConversationQualityController::new(
            PersonaProfile::default(),
            ResponseControls::default(),
            ConversationMode::DirectAnswer,
        ));
        let turn_runtime = StreamingTurnRuntime::new(
            context.clone(),
            language,
            Arc::new(MockStreamingSpeechSynthesizer::new([])),
            output,
        );
        let (input, input_receiver) = mpsc::channel(1);
        std::mem::forget(input);
        let (commands, command_receiver) = mpsc::channel(1);
        std::mem::forget(commands);
        let (event_sender, events) = mpsc::channel(SESSION_EVENT_BUFFER_SIZE);
        let mut loop_ = VoiceLoop::new(
            policy,
            VoiceLoopDependencies {
                input_events: input_receiver,
                capture: Arc::new(MockVoiceCaptureControl::new()),
                completion: tokio::spawn(async { Ok(()) }),
                turn_runtime,
                commands: command_receiver,
                events: event_sender,
                cancellation: CancellationToken::new(),
                recorder: None,
                response_mode: VoiceResponseMode::ExternalGate,
                context,
                speaker_identity: None,
            },
        );
        loop_
            .register_pending_segment(9, "agenda".to_owned(), 1)
            .await
            .unwrap();
        let turn_id = loop_
            .authorize_segment(
                session_id,
                9,
                vec![ConversationContextExchange::new("prior", "context").unwrap()],
            )
            .await
            .unwrap();
        assert!(matches!(loop_.state, VoiceLoopState::Responding { .. }));
        (loop_, events, turn_id)
    }

    fn assert_speaking_degraded(
        loop_: &VoiceLoop,
        events: &mut mpsc::Receiver<VoiceSessionEvent>,
        turn_id: TurnId,
    ) {
        assert_eq!(loop_.state, VoiceLoopState::Listening);
        assert!(loop_.turn_events.is_none(), "the failed turn is reaped");
        assert!(loop_.playback.is_none());
        let mut published = Vec::new();
        while let Ok(event) = events.try_recv() {
            published.push(event);
        }
        published.extend(loop_.reliable_events.iter().cloned());
        assert!(
            published.iter().any(|event| matches!(
                event,
                VoiceSessionEvent::SessionFailed {
                    error,
                    recovery: RecoveryDisposition::ContinueSession,
                    ..
                } if error.stage() == RuntimeStage::ContinuousAudioOutput
            )),
            "the playback failure is reported as recoverable: {published:?}"
        );
        assert!(
            !published.iter().any(|event| matches!(
                event,
                VoiceSessionEvent::SessionFailed { error, .. }
                    if error.stage() == RuntimeStage::Runtime
            )),
            "a playback failure is not a runtime-stage failure: {published:?}"
        );
        let terminals: Vec<_> = published
            .iter()
            .filter_map(|event| match event {
                VoiceSessionEvent::Turn { event, .. } if event.is_terminal() => Some(event),
                _ => None,
            })
            .collect();
        assert!(
            matches!(
                terminals.as_slice(),
                [RuntimeEvent::TurnCancelled { turn_id: ended }] if *ended == turn_id
            ),
            "the interrupted turn ends exactly once, cancelled: {published:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_recognition_failure_whose_playback_flush_times_out_only_degrades_speaking() {
        let (mut loop_, mut events, turn_id) =
            responding_loop_with_playback(Arc::new(UnacknowledgedFlushOutput)).await;
        let exit = loop_
            .handle_input(Some(Err(AdapterError::new("recognition stream failed")
                .with_stage(RuntimeStage::SpeechRecognizer))))
            .await;
        assert!(
            exit.is_none(),
            "the voice session and its recording continue"
        );
        assert_speaking_degraded(&loop_, &mut events, turn_id);
    }

    #[tokio::test]
    async fn a_recognition_failure_whose_playback_flush_fails_only_degrades_speaking() {
        let (mut loop_, mut events, turn_id) = responding_loop_with_disconnected_playback().await;
        let exit = loop_
            .handle_input(Some(Err(AdapterError::new("capture discontinuity")
                .with_stage(RuntimeStage::SpeechRecognizer))))
            .await;
        assert!(
            exit.is_none(),
            "the voice session and its recording continue"
        );
        assert_speaking_degraded(&loop_, &mut events, turn_id);
    }

    #[tokio::test]
    async fn a_provider_barge_in_whose_playback_flush_fails_only_degrades_speaking() {
        let (mut loop_, mut events, turn_id) = responding_loop_with_disconnected_playback().await;
        let exit = loop_
            .handle_input(Some(Ok(VoiceInputEvent::Activity(
                VoiceActivity::SpeechStarted { at_ms: 0 },
            ))))
            .await;
        assert!(
            exit.is_none(),
            "the voice session and its recording continue"
        );
        assert_speaking_degraded(&loop_, &mut events, turn_id);
    }

    #[tokio::test]
    async fn a_barge_in_before_a_finished_turn_is_reported_still_flushes_it() {
        let output = Arc::new(MockContinuousAudioOutput::new());
        let (mut loop_, mut events, turn_id) = responding_loop(
            Arc::new(MockGenerationLanguageModel::new(["***"])),
            output.clone(),
        )
        .await;
        while loop_.context.active_turn().await.is_some() {
            tokio::task::yield_now().await;
        }
        for _ in 0..32 {
            tokio::task::yield_now().await;
        }

        let exit = loop_
            .handle_input(Some(Ok(VoiceInputEvent::Activity(
                VoiceActivity::SpeechStarted { at_ms: 0 },
            ))))
            .await;

        assert!(exit.is_none());
        assert_eq!(
            output.flushed_generations(),
            [(SessionId::new(1), GenerationId::new(turn_id.get()))]
        );
        assert_eq!(loop_.state, VoiceLoopState::Listening);
        let mut published = Vec::new();
        while let Ok(event) = events.try_recv() {
            published.push(event);
        }
        assert!(
            !published
                .iter()
                .any(|event| matches!(event, VoiceSessionEvent::SessionFailed { .. })),
            "a turn that finished first is not a failure: {published:?}"
        );
        assert!(published.iter().any(|event| matches!(
            event,
            VoiceSessionEvent::Turn { event: RuntimeEvent::TurnCompleted { turn_id: ended }, .. }
                if *ended == turn_id
        )));
    }

    fn fill_events_leaving(loop_: &VoiceLoop, free: usize) {
        while loop_.events.capacity() > free {
            loop_
                .events
                .try_send(VoiceSessionEvent::VoiceActivity {
                    session_id: loop_.session_id,
                    activity: VoiceActivity::SpeechContinued { at_ms: 0 },
                })
                .unwrap();
        }
    }

    #[tokio::test]
    async fn a_held_back_partial_never_follows_its_final() {
        let (mut loop_, mut events, _) =
            responding_loop_with_playback(Arc::new(MockContinuousAudioOutput::new())).await;
        fill_events_leaving(&loop_, RELIABLE_EVENT_RESERVE);
        assert!(loop_.publish_partial(1, "book the".to_owned()));
        assert!(loop_.publish_partial(2, "for".to_owned()));
        loop_
            .admit_finalized_utterance(FinalizedUtterance::new(1, "book the table").unwrap())
            .await
            .unwrap();

        let mut wording = Vec::new();
        loop {
            while let Ok(event) = events.try_recv() {
                match event {
                    VoiceSessionEvent::TranscriptPartial { segment_id, .. } => {
                        wording.push((segment_id, "partial"));
                    }
                    VoiceSessionEvent::TranscriptFinal { segment_id, .. } => {
                        wording.push((segment_id, "final"));
                    }
                    _ => {}
                }
            }
            if loop_.reliable_events.is_empty() && loop_.partials.is_empty() {
                break;
            }
            assert!(loop_.flush_pending_events());
        }

        assert_eq!(wording, [(9, "final"), (1, "final"), (2, "partial")]);
        loop_.cleanup_active_turn().await.unwrap();
    }

    #[tokio::test]
    async fn voice_activity_is_kept_in_order_while_the_event_channel_is_full() {
        let (mut loop_, mut events, _) =
            responding_loop_with_playback(Arc::new(MockContinuousAudioOutput::new())).await;
        fill_events_leaving(&loop_, 0);
        let spoken = [
            VoiceActivity::SpeechStarted { at_ms: 1 },
            VoiceActivity::SpeechContinued { at_ms: 2 },
            VoiceActivity::SpeechContinued { at_ms: 3 },
            VoiceActivity::SpeechEnded { at_ms: 4 },
        ];
        for activity in spoken {
            assert!(loop_.handle_activity(activity).await.is_none());
        }

        let mut observed = Vec::new();
        loop {
            while let Ok(event) = events.try_recv() {
                if let VoiceSessionEvent::VoiceActivity { activity, .. } = event {
                    if activity != (VoiceActivity::SpeechContinued { at_ms: 0 }) {
                        observed.push(activity);
                    }
                }
            }
            if loop_.reliable_events.is_empty() {
                break;
            }
            assert!(loop_.flush_pending_events());
        }

        // Only the newest of consecutive reports that speech goes on is held.
        assert_eq!(observed, [spoken[0], spoken[2], spoken[3]]);
    }

    #[tokio::test]
    async fn events_waiting_behind_a_slow_client_are_delivered_before_the_session_ends() {
        let (loop_, mut events, turn_id) =
            responding_loop_with_playback(Arc::new(MockContinuousAudioOutput::new())).await;
        fill_events_leaving(&loop_, 0);

        let running = tokio::spawn(loop_.run());
        for _ in 0..256 {
            tokio::task::yield_now().await;
        }
        let mut terminals = Vec::new();
        while let Some(event) = events.recv().await {
            if let VoiceSessionEvent::Turn { event, .. } = event {
                if event.is_terminal() {
                    terminals.push(event);
                }
            }
        }

        assert_eq!(terminals, [RuntimeEvent::TurnCancelled { turn_id }]);
        assert!(running.await.unwrap().is_session_terminal());
    }

    #[tokio::test]
    async fn a_client_barge_in_whose_playback_flush_fails_only_degrades_speaking() {
        let (mut loop_, mut events, turn_id) = responding_loop_with_disconnected_playback().await;
        let VoiceLoopState::Responding { generation_id, .. } = loop_.state else {
            unreachable!("asserted responding");
        };
        let (completion, completed) = oneshot::channel();
        let exit = loop_
            .handle_command(Some(SessionCommand::BargeIn {
                turn_id,
                generation_id,
                completion,
            }))
            .await;
        assert!(
            exit.is_none(),
            "the voice session and its recording continue"
        );
        completed.await.expect("the barge-in is answered");
        assert_speaking_degraded(&loop_, &mut events, turn_id);
    }

    #[tokio::test]
    async fn a_busy_loop_bounds_held_input_and_is_told_what_it_missed() {
        let (_input, input) = mpsc::channel(1);
        let (forward, mut loop_input) = mpsc::channel(1);
        let (notices, _notices) = mpsc::channel(1);
        let (_capture_active, capture_active) = watch::channel(true);
        let mut recording = CaptureRecording::new(input, forward, None, notices, capture_active);
        for at_ms in 0..(MAX_UNFORWARDED_INPUT_EVENTS as u64 + 8) {
            recording.pass_on(Ok(VoiceInputEvent::Activity(
                VoiceActivity::SpeechContinued { at_ms },
            )));
        }
        assert_eq!(recording.unforwarded.len(), MAX_UNFORWARDED_INPUT_EVENTS);
        assert!(recording.dropped);

        let stop = CancellationToken::new();
        let task = tokio::spawn(recording.run(stop.clone()));
        assert!(matches!(
            loop_input.recv().await,
            Some(Ok(VoiceInputEvent::Activity(
                VoiceActivity::SpeechContinued { at_ms: 0 }
            )))
        ));
        assert!(matches!(
            loop_input.recv().await,
            Some(Err(error)) if error.message() == DROPPED_INPUT_MESSAGE
                && is_recognition_failure(&error)
        ));
        assert!(matches!(
            loop_input.recv().await,
            Some(Ok(VoiceInputEvent::Activity(
                VoiceActivity::SpeechContinued { at_ms: 8 }
            )))
        ));
        stop.cancel();
        task.await.unwrap();
    }

    fn capture_frame(sequence: u64, sample: i16) -> AudioFrame {
        // 100 ms of 24 kHz mono signed 16-bit audio.
        AudioFrame::new(
            TurnId::new(1),
            GenerationId::new(1),
            UtteranceId::new(1),
            sequence,
            PcmFormat::new(24_000, 1, PcmSampleFormat::Signed16LittleEndian).unwrap(),
            sample.to_le_bytes().repeat(2_400),
        )
        .unwrap()
    }

    fn limited_recorder(
        key_env: &str,
        directory: &tempfile::TempDir,
        limits: crate::RecordingLimits,
    ) -> Arc<Mutex<SessionRecorder>> {
        std::env::set_var(key_env, "11".repeat(32));
        let settings = crate::RecordingSettings::new(directory.path(), key_env)
            .unwrap()
            .with_limits(limits);
        Arc::new(Mutex::new(
            SessionRecorder::start(&settings, SessionId::new(1)).unwrap(),
        ))
    }

    #[tokio::test]
    async fn the_capture_recorder_reports_limits_and_stops_feeding_a_closed_recording() {
        let directory = tempfile::TempDir::new().unwrap();
        let key_env = "CONVERSATION_VOICE_SESSION_LIMIT_KEY";
        let limits = crate::RecordingLimits::new(1, 1_000, 1 << 30, None).unwrap();
        let recorder = limited_recorder(key_env, &directory, limits);
        let (input_sender, input) = mpsc::channel(16);
        for sequence in 1..=12 {
            input_sender
                .send(Ok(VoiceInputEvent::Capture(CaptureEvent::Frame(
                    capture_frame(sequence, 3_000),
                ))))
                .await
                .unwrap();
        }
        let (_loop_input, mut capture_recorder) =
            CaptureRecorder::spawn(input, Arc::clone(&recorder));
        let mut notices = Vec::new();
        for _ in 0..2 {
            match capture_recorder.notices.recv().await.unwrap() {
                RecorderNotice::Limit(limit, state) => notices.push((limit, state)),
                _ => panic!("only limit notices are expected"),
            }
        }
        assert_eq!(
            notices,
            vec![
                (RecordingLimit::Duration, RecordingLimitState::Warning),
                (RecordingLimit::Duration, RecordingLimitState::Stopped),
            ]
        );
        capture_recorder.stop().await;

        let mut recorder = recorder.lock().await;
        assert!(!recorder.is_incomplete());
        let summary = recorder.finalize().unwrap();
        assert_eq!(summary.duration_ms, 1_000);
        let recorded = crate::read_session_recording(&summary.encrypted_path, key_env).unwrap();
        assert_eq!(
            recorded
                .chunks
                .iter()
                .filter(|chunk| matches!(chunk, crate::RecordedChunk::Frame { .. }))
                .count(),
            10
        );
        std::env::remove_var(key_env);
    }

    #[tokio::test(start_paused = true)]
    async fn the_capture_recorder_reports_mostly_zero_capture_and_a_growing_gap() {
        let directory = tempfile::TempDir::new().unwrap();
        let key_env = "CONVERSATION_VOICE_SESSION_HEALTH_KEY";
        let recorder = limited_recorder(key_env, &directory, crate::RecordingLimits::default());
        let (input_sender, input) = mpsc::channel(64);
        let (_loop_input, mut capture_recorder) =
            CaptureRecorder::spawn(input, Arc::clone(&recorder));
        // Five seconds of exact zeros, delivered on time.
        for sequence in 1..=50 {
            input_sender
                .send(Ok(VoiceInputEvent::Capture(CaptureEvent::Frame(
                    capture_frame(sequence, 0),
                ))))
                .await
                .unwrap();
            tokio::time::advance(Duration::from_millis(100)).await;
        }
        assert!(matches!(
            capture_recorder.notices.recv().await.unwrap(),
            RecorderNotice::Health(CaptureHealthReport {
                mostly_zero: true,
                longest_gap_ms: 0..2_000,
            })
        ));
        // Then the capture stalls: the open gap is reported while it is still open.
        tokio::time::advance(Duration::from_secs(3)).await;
        assert!(matches!(
            capture_recorder.notices.recv().await.unwrap(),
            RecorderNotice::Health(CaptureHealthReport {
                mostly_zero: true,
                longest_gap_ms: 2_000..,
            })
        ));
        capture_recorder.stop().await;
        recorder.lock().await.finalize().unwrap();
        std::env::remove_var(key_env);
    }

    #[tokio::test(start_paused = true)]
    async fn a_paused_capture_is_not_reported_as_a_gap() {
        let directory = tempfile::TempDir::new().unwrap();
        let key_env = "CONVERSATION_VOICE_SESSION_PAUSE_HEALTH_KEY";
        let recorder = limited_recorder(key_env, &directory, crate::RecordingLimits::default());
        let (input_sender, input) = mpsc::channel(4);
        let (_loop_input, mut capture_recorder) =
            CaptureRecorder::spawn(input, Arc::clone(&recorder));
        input_sender
            .send(Ok(VoiceInputEvent::Capture(CaptureEvent::Frame(
                capture_frame(1, 3_000),
            ))))
            .await
            .unwrap();
        tokio::task::yield_now().await;
        capture_recorder.set_capture_active(false);
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(30)).await;
        capture_recorder.set_capture_active(true);
        input_sender
            .send(Ok(VoiceInputEvent::Capture(CaptureEvent::Frame(
                capture_frame(2, 3_000),
            ))))
            .await
            .unwrap();
        tokio::time::advance(Duration::from_millis(100)).await;
        assert!(capture_recorder.notices.try_recv().is_err());
        capture_recorder.stop().await;
        recorder.lock().await.finalize().unwrap();
        std::env::remove_var(key_env);
    }

    #[tokio::test]
    async fn stopping_the_recorder_records_capture_that_already_arrived() {
        let directory = tempfile::TempDir::new().unwrap();
        let key_env = "CONVERSATION_VOICE_SESSION_STOP_DRAIN_KEY";
        std::env::set_var(key_env, "11".repeat(32));
        let settings = crate::RecordingSettings::new(directory.path(), key_env).unwrap();
        let recorder = Arc::new(Mutex::new(
            SessionRecorder::start(&settings, SessionId::new(1)).unwrap(),
        ));
        let (input_sender, input) = mpsc::channel(8);
        for sequence in 1..=4 {
            let frame = AudioFrame::new(
                TurnId::new(1),
                GenerationId::new(1),
                UtteranceId::new(1),
                sequence,
                PcmFormat::new(24_000, 1, PcmSampleFormat::Signed16LittleEndian).unwrap(),
                vec![0; 480],
            )
            .unwrap();
            input_sender
                .send(Ok(VoiceInputEvent::Capture(CaptureEvent::Frame(frame))))
                .await
                .unwrap();
        }
        let (_loop_input, capture_recorder) = CaptureRecorder::spawn(input, Arc::clone(&recorder));
        capture_recorder.stop().await;

        let summary = recorder.lock().await.finalize().unwrap();
        let recorded = crate::read_session_recording(&summary.encrypted_path, key_env).unwrap();
        assert_eq!(
            recorded
                .chunks
                .iter()
                .filter(|chunk| matches!(chunk, crate::RecordedChunk::Frame { .. }))
                .count(),
            4
        );
    }
}
