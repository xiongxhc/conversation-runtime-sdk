use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{stream::FuturesUnordered, StreamExt};

use conversation_model_adapters::{
    AdapterError, AdapterFuture, AudioCapture, CaptureEvent, FinalizedUtterance,
    OpenAiSpeechRecognitionConfig, OpenAiSpeechRecognizer, RecognitionEvent, RecognitionHypothesis,
    RecognitionStream, SidecarTurnAudio, SpeechRecognizer, StreamingSpeechSynthesizer, VoiceInput,
    VoiceInputEvent, VoiceIoFactory, VoiceIoSession,
};
use conversation_protocol::{
    ComponentDescriptor, PrivacyMode, RuntimeError, RuntimeStage, SessionId, VoiceActivity,
    VoiceResponseMode, VoiceSessionPolicy,
};
use conversation_runtime::validate_voice_policy;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::speaker_audio::MediaTurnAudio;

type OwnedWorker = JoinHandle<Result<(), AdapterError>>;

/// Recognition restarts allowed in any rolling `RECOGNITION_RESTART_WINDOW`. Past it the next
/// restart waits for the window to slide; recording is unaffected either way.
const RECOGNITION_RESTARTS_PER_WINDOW: usize = 6;
const RECOGNITION_RESTART_WINDOW: Duration = Duration::from_secs(300);
type RecognitionWorkers = [OwnedWorker; 2];
type CaptureSender = mpsc::Sender<Result<CaptureEvent, AdapterError>>;

pub struct GatewayVoiceAdapters {
    /// Local voice I/O for the offline profile. An explicit online meeting supplies the Task 6
    /// network I/O at session start instead; its placeholder fails closed if no media bridge is
    /// configured and therefore cannot become a sidecar fallback.
    pub io: Arc<dyn VoiceIoFactory>,
    pub speech: Arc<dyn StreamingSpeechSynthesizer>,
    pub policy: VoicePolicyTemplate,
    /// The remote recognizer selected by an online profile. Its capture is supplied only by the
    /// production media lease, after Task 6 attached that exact bounded receiver.
    pub online_recognition: Option<OpenAiSpeechRecognitionConfig>,
    /// The handle `io` fills with each finished turn's audio when speaker identity is
    /// configured and recognition runs in the voice sidecar; otherwise absent.
    pub sidecar_turn_audio: Option<SidecarTurnAudio>,
}

impl GatewayVoiceAdapters {
    pub fn unavailable_online_io() -> Arc<dyn VoiceIoFactory> {
        Arc::new(UnavailableOnlineVoiceIoFactory)
    }

    /// Binds the selected online recognizer to the one capture branch Task 6 attached before the
    /// media lease was disclosed. There is no alternate capture or offline fallback path. With
    /// `turn_audio`, every final is noted there under its session-wide segment id before it is
    /// forwarded.
    pub fn online_media_io(
        &self,
        media_io: Arc<dyn VoiceIoFactory>,
        capture: Arc<dyn AudioCapture>,
        turn_audio: Option<Arc<MediaTurnAudio>>,
    ) -> Option<Arc<dyn VoiceIoFactory>> {
        self.online_recognition.as_ref().map(|config| {
            Arc::new(OnlineRecognitionVoiceIoFactory {
                media_io,
                config: config.clone(),
                capture,
                turn_audio,
            }) as Arc<dyn VoiceIoFactory>
        })
    }
}

struct UnavailableOnlineVoiceIoFactory;

impl VoiceIoFactory for UnavailableOnlineVoiceIoFactory {
    fn start<'a>(
        &'a self,
        _session_id: SessionId,
        _cancellation: CancellationToken,
    ) -> AdapterFuture<'a, VoiceIoSession> {
        Box::pin(async {
            Err(AdapterError::new(
                "online voice requires a configured media bridge",
            ))
        })
    }
}

struct OnlineRecognitionVoiceIoFactory {
    media_io: Arc<dyn VoiceIoFactory>,
    config: OpenAiSpeechRecognitionConfig,
    capture: Arc<dyn AudioCapture>,
    turn_audio: Option<Arc<MediaTurnAudio>>,
}

impl VoiceIoFactory for OnlineRecognitionVoiceIoFactory {
    fn start<'a>(
        &'a self,
        session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, VoiceIoSession> {
        Box::pin(async move {
            let session = self
                .media_io
                .start(session_id, cancellation.clone())
                .await?;
            let (relay_sender, relay_receiver) = oneshot::channel();
            let (drain_sender, drain_receiver) = oneshot::channel();
            let recognizer = Arc::new(OpenAiSpeechRecognizer::new(
                self.config.clone(),
                Arc::new(MediaLifetimeCapture {
                    source: self.capture.clone(),
                    cancellation: cancellation.child_token(),
                    completion: Mutex::new(Some(drain_sender)),
                    epoch: Arc::default(),
                    draining: Default::default(),
                }),
            ));
            let completion = tokio::spawn(complete_online_io(
                session.completion,
                relay_receiver,
                drain_receiver,
                cancellation,
            ));
            Ok(VoiceIoSession {
                input: Arc::new(OnlineRecognitionVoiceInput {
                    media_input: session.input,
                    recognizer,
                    relay_completion: Mutex::new(Some(relay_sender)),
                    turn_audio: self.turn_audio.clone(),
                }),
                capture: session.capture,
                output: session.output,
                completion,
            })
        })
    }
}

/// The network fan-out (recording awaited, recognition offered without waiting)
/// retains its recognition consumer for the MEDIA lifetime, not the provider
/// socket lifetime. After ASR closes, only this copy
/// is discarded; the independent recorder/voice copy keeps flowing unchanged.
/// One queued frame plus one pending send, each validated <=64 KiB. No replay.
/// Every later start (a restarted recognition epoch) takes over the same drain from
/// that point on; capture between epochs is discarded, never buffered.
struct MediaLifetimeCapture {
    source: Arc<dyn AudioCapture>,
    cancellation: CancellationToken,
    completion: Mutex<Option<oneshot::Sender<OwnedWorker>>>,
    epoch: Arc<Mutex<Option<CaptureSender>>>,
    draining: std::sync::atomic::AtomicBool,
}

impl AudioCapture for MediaLifetimeCapture {
    fn start<'a>(
        &'a self,
        session_id: SessionId,
        _recognition_cancellation: CancellationToken,
    ) -> AdapterFuture<'a, mpsc::Receiver<Result<CaptureEvent, AdapterError>>> {
        Box::pin(async move {
            let (sender, receiver) = mpsc::channel(1);
            let completion = self
                .completion
                .lock()
                .map_err(|_| AdapterError::new("online capture ownership lock failed"))?
                .take();
            let Some(completion) = completion else {
                if !self.draining.load(std::sync::atomic::Ordering::Acquire) {
                    return Err(AdapterError::new("online capture already started"));
                }
                *self
                    .epoch
                    .lock()
                    .map_err(|_| AdapterError::new("online capture ownership lock failed"))? =
                    Some(sender);
                return Ok(receiver);
            };
            let mut source = self
                .source
                .start(session_id, self.cancellation.clone())
                .await?;
            *self
                .epoch
                .lock()
                .map_err(|_| AdapterError::new("online capture ownership lock failed"))? =
                Some(sender);
            let cancellation = self.cancellation.clone();
            let epoch = Arc::clone(&self.epoch);
            let worker = tokio::spawn(async move {
                loop {
                    let event = tokio::select! {
                        biased;
                        _ = cancellation.cancelled() => return Ok(()),
                        event = source.recv() => match event {
                            Some(event) => event,
                            None => return Ok(()),
                        },
                    };
                    let sender = epoch
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    if let Some(sender) = sender.filter(|sender| !sender.is_closed()) {
                        tokio::select! {
                            biased;
                            _ = cancellation.cancelled() => return Ok(()),
                            _ = sender.closed() => {},
                            _ = sender.send(event) => {},
                        }
                    }
                }
            });
            if let Err(worker) = completion.send(worker) {
                self.cancellation.cancel();
                await_owned_worker(worker, self.cancellation.clone()).await?;
                return Err(AdapterError::new("online capture session already ended"));
            }
            self.draining
                .store(true, std::sync::atomic::Ordering::Release);
            Ok(receiver)
        })
    }
}

struct OnlineRecognitionVoiceInput {
    media_input: Arc<dyn VoiceInput>,
    recognizer: Arc<OpenAiSpeechRecognizer>,
    relay_completion: Mutex<Option<oneshot::Sender<RecognitionWorkers>>>,
    turn_audio: Option<Arc<MediaTurnAudio>>,
}

impl VoiceInput for OnlineRecognitionVoiceInput {
    fn start<'a>(
        &'a self,
        session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>> {
        Box::pin(async move {
            let completion_sender = self
                .relay_completion
                .lock()
                .map_err(|_| AdapterError::new("online recognition ownership lock failed"))?
                .take()
                .ok_or_else(|| AdapterError::new("online recognition input already started"))?;
            let recognition_cancellation = cancellation.child_token();
            let media = self
                .media_input
                .start(session_id, cancellation.clone())
                .await?;
            let recognition = self
                .recognizer
                .start(session_id, recognition_cancellation.clone())
                .await
                .map_err(|error| error.with_stage(RuntimeStage::SpeechRecognizer))?;
            let (sender, receiver) = mpsc::channel(16);
            let actor = recognition.completion;
            let recognition = recognition.events;
            let late_start_cancellation = recognition_cancellation.clone();
            let completion = tokio::spawn(relay_online_input(
                media,
                recognition,
                sender,
                cancellation,
                recognition_cancellation,
                Some(RecognitionRestart {
                    recognizer: self.recognizer.clone(),
                    session_id,
                }),
                self.turn_audio.clone(),
            ));
            if let Err([relay, actor]) = completion_sender.send([completion, actor]) {
                // Factory cleanup may win while input.start is awaiting capture.
                // The rejected transfer still owns and reaps this exact relay.
                late_start_cancellation.cancel();
                let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                let (relay, actor) = tokio::join!(
                    reap_worker_until(relay, deadline),
                    reap_worker_until(actor, deadline)
                );
                relay.and(actor)?;
                return Err(AdapterError::new(
                    "online recognition session already ended",
                ));
            }
            Ok(receiver)
        })
    }
}

/// Starts fresh recognition epochs for one session after the current one ends.
struct RecognitionRestart {
    recognizer: Arc<dyn SpeechRecognizer>,
    session_id: SessionId,
}

async fn relay_online_input(
    mut media: mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>,
    recognition: mpsc::Receiver<Result<RecognitionEvent, AdapterError>>,
    sender: mpsc::Sender<Result<VoiceInputEvent, AdapterError>>,
    cancellation: CancellationToken,
    recognition_cancellation: CancellationToken,
    restart: Option<RecognitionRestart>,
    turn_audio: Option<Arc<MediaTurnAudio>>,
) -> Result<(), AdapterError> {
    let started = tokio::time::Instant::now();
    let mut epochs = RecognitionEpochs::new(recognition);
    let relay = async {
        let mut media_due = false;
        loop {
            // Alternate when BOTH ports stay ready: wording must not hide behind
            // continuous PCM, and a final flood must not starve recording either.
            if media_due {
                match media.try_recv() {
                    Ok(input) => {
                        if sender.send(input).await.is_err() {
                            return;
                        }
                        media_due = false;
                        continue;
                    }
                    Err(mpsc::error::TryRecvError::Disconnected) => return,
                    Err(mpsc::error::TryRecvError::Empty) => {}
                }
            }
            let restart_at = epochs.restart_at;
            // Every recognition step below is a select arm, never an await inside one: the
            // media this relay also carries never waits on a provider restart or its cleanup.
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => return,
                event = epochs.events.recv(), if epochs.open => {
                    media_due = true;
                    let forwarded = match event {
                    Some(Ok(activity @ (RecognitionEvent::SpeechStarted | RecognitionEvent::SpeechEnded))) => {
                        // Provider audio offsets locate capture evidence only.
                        // Activity uses this session's local monotonic receipt
                        // clock; VoiceLoop owns its finalizer clock separately.
                        let at_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                        let activity = match activity {
                            RecognitionEvent::SpeechStarted => VoiceActivity::SpeechStarted { at_ms },
                            _ => VoiceActivity::SpeechEnded { at_ms },
                        };
                        Ok(VoiceInputEvent::Activity(activity))
                    }
                    Some(Ok(event @ (RecognitionEvent::FinalizedUtterance(_) | RecognitionEvent::Hypothesis(_)))) => {
                        let event = epochs.renumber(event);
                        if let (Some(turn_audio), Ok(RecognitionEvent::FinalizedUtterance(utterance))) = (&turn_audio, &event) {
                            turn_audio.note_final(utterance.segment_id(), utterance.capture_evidence());
                        }
                        event.map(VoiceInputEvent::Recognition)
                    }
                    Some(Err(error)) => {
                        epochs.reported = true;
                        Err(error)
                    }
                    Some(Ok(_)) => Err(AdapterError::new("online recognition event is unsupported")),
                    None => {
                        epochs.open = false;
                        if !epochs.ended(restart.is_some()) {
                            continue;
                        }
                        Err(AdapterError::new("online speech recognition ended")
                            .with_stage(RuntimeStage::SpeechRecognizer))
                    }
                    };
                    if sender.send(forwarded).await.is_err() { return; }
                },
                _ = sleep_until_restart(restart_at), if restart_at.is_some() => {
                    let Some(restart) = restart.as_ref() else { return };
                    epochs.begin_restart(restart, recognition_cancellation.child_token());
                },
                result = poll_start(&mut epochs.starting), if epochs.starting.is_some() => {
                    epochs.starting = None;
                    if let Err(error) = epochs.started(result) {
                        if sender.send(Err(error.with_stage(RuntimeStage::SpeechRecognizer))).await.is_err() {
                            return;
                        }
                    }
                },
                _ = epochs.retired.next(), if !epochs.retired.is_empty() => {},
                input = media.recv() => match input {
                    Some(input) => {
                        media_due = false;
                        if sender.send(input).await.is_err() { return; }
                    },
                    None => return,
                },
            }
        }
    };
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => {},
        _ = recognition_cancellation.cancelled() => {},
        _ = sender.closed() => {},
        _ = relay => {},
    }
    recognition_cancellation.cancel();
    epochs.close().await
}

async fn sleep_until_restart(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

type StartingEpoch = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<RecognitionStream, AdapterError>> + Send>,
>;

async fn poll_start(
    starting: &mut Option<StartingEpoch>,
) -> Result<RecognitionStream, AdapterError> {
    match starting.as_mut() {
        Some(starting) => starting.await,
        None => std::future::pending().await,
    }
}

/// The recognition side of one voice session: the current provider epoch and, after it ends,
/// a schedule of fresh ones. Each epoch is a new provider connection over the same
/// media-lifetime capture branch; recording never passes through here. Restarts back off
/// (250 ms doubling to 8 s, reset only by a delivered transcript) and never exceed
/// `RECOGNITION_RESTARTS_PER_WINDOW` in any rolling `RECOGNITION_RESTART_WINDOW`.
struct RecognitionEpochs {
    events: mpsc::Receiver<Result<RecognitionEvent, AdapterError>>,
    open: bool,
    /// Restarted epochs' actors; the first epoch's actor is owned by the I/O completion.
    actor: Option<OwnedWorker>,
    /// Ended epochs' actors, reaped alongside the relay rather than awaited by it.
    retired: FuturesUnordered<OwnedWorker>,
    starting: Option<StartingEpoch>,
    transcribed: bool,
    reported: bool,
    /// Provider segment indices restart at one with every epoch; the session's do not.
    segment_offset: u64,
    last_segment: u64,
    consecutive_failures: usize,
    recent_restarts: std::collections::VecDeque<tokio::time::Instant>,
    restart_at: Option<tokio::time::Instant>,
}

impl RecognitionEpochs {
    fn new(events: mpsc::Receiver<Result<RecognitionEvent, AdapterError>>) -> Self {
        Self {
            events,
            open: true,
            actor: None,
            retired: FuturesUnordered::new(),
            starting: None,
            transcribed: false,
            reported: false,
            segment_offset: 0,
            last_segment: 0,
            consecutive_failures: 0,
            recent_restarts: std::collections::VecDeque::new(),
            restart_at: None,
        }
    }

    /// Called when the current epoch's stream has ended. Schedules the next attempt, and says
    /// whether the end still needs reporting (an epoch that already reported its failure does
    /// not report it twice).
    fn ended(&mut self, restartable: bool) -> bool {
        if let Some(actor) = self.actor.take() {
            self.retired.push(actor);
        }
        if !restartable {
            return false;
        }
        if self.transcribed {
            self.consecutive_failures = 0;
        }
        self.schedule();
        !std::mem::replace(&mut self.reported, false)
    }

    fn schedule(&mut self) {
        let now = tokio::time::Instant::now();
        while self
            .recent_restarts
            .front()
            .is_some_and(|at| *at + RECOGNITION_RESTART_WINDOW <= now)
        {
            self.recent_restarts.pop_front();
        }
        let mut at = now + restart_delay(self.consecutive_failures);
        if self.recent_restarts.len() >= RECOGNITION_RESTARTS_PER_WINDOW {
            if let Some(oldest) = self.recent_restarts.front() {
                at = at.max(*oldest + RECOGNITION_RESTART_WINDOW);
            }
        }
        self.restart_at = Some(at);
    }

    fn begin_restart(&mut self, restart: &RecognitionRestart, cancellation: CancellationToken) {
        self.restart_at = None;
        self.recent_restarts.push_back(tokio::time::Instant::now());
        self.consecutive_failures += 1;
        self.transcribed = false;
        self.reported = false;
        let recognizer = Arc::clone(&restart.recognizer);
        let session_id = restart.session_id;
        self.starting = Some(Box::pin(async move {
            recognizer.start(session_id, cancellation).await
        }));
    }

    fn started(
        &mut self,
        result: Result<RecognitionStream, AdapterError>,
    ) -> Result<(), AdapterError> {
        match result {
            Ok(stream) => {
                self.events = stream.events;
                self.actor = Some(stream.completion);
                self.open = true;
                self.segment_offset = self.last_segment;
                Ok(())
            }
            Err(error) => {
                self.schedule();
                Err(error)
            }
        }
    }

    /// Reaps every restarted epoch's actor once the relay has stopped and cancelled them.
    async fn close(mut self) -> Result<(), AdapterError> {
        drop(self.events);
        self.starting = None;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        if let Some(actor) = self.actor.take() {
            self.retired.push(actor);
        }
        let mut first_error = None;
        for actor in std::mem::take(&mut self.retired) {
            if let Err(error) = reap_worker_until(actor, deadline).await {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    fn renumber(&mut self, event: RecognitionEvent) -> Result<RecognitionEvent, AdapterError> {
        let offset = self.segment_offset;
        let event = match event {
            RecognitionEvent::FinalizedUtterance(utterance) if offset > 0 => {
                let renumbered = FinalizedUtterance::new(
                    utterance.segment_id().saturating_add(offset),
                    utterance.text(),
                )?;
                RecognitionEvent::FinalizedUtterance(match utterance.capture_evidence() {
                    Some(evidence) => renumbered.with_capture_evidence(evidence.clone())?,
                    None => renumbered,
                })
            }
            RecognitionEvent::Hypothesis(hypothesis) if offset > 0 => {
                let segment_id = hypothesis.segment_id().saturating_add(offset);
                RecognitionEvent::Hypothesis(if hypothesis.is_engine_final() {
                    RecognitionHypothesis::engine_final(segment_id, hypothesis.text())
                } else {
                    RecognitionHypothesis::partial(segment_id, hypothesis.text())
                })
            }
            event => event,
        };
        let segment = match &event {
            RecognitionEvent::FinalizedUtterance(utterance) => {
                self.transcribed = true;
                utterance.segment_id()
            }
            RecognitionEvent::Hypothesis(hypothesis) => hypothesis.segment_id(),
            _ => 0,
        };
        self.last_segment = self.last_segment.max(segment);
        Ok(event)
    }
}

/// 250 ms doubling per consecutive failed attempt, capped at 8 s.
fn restart_delay(consecutive_failures: usize) -> Duration {
    Duration::from_millis(250 << consecutive_failures.min(5))
}

async fn await_owned_worker(
    mut worker: OwnedWorker,
    cancellation: CancellationToken,
) -> Result<(), AdapterError> {
    tokio::select! {
        biased;
        result = &mut worker => result.map_err(|_| AdapterError::new("online recognition worker failed"))?,
        _ = cancellation.cancelled() => reap_worker_until(worker, tokio::time::Instant::now() + Duration::from_secs(2)).await,
    }
}

async fn reap_worker_until(
    mut worker: OwnedWorker,
    deadline: tokio::time::Instant,
) -> Result<(), AdapterError> {
    match tokio::time::timeout_at(deadline, &mut worker).await {
        Ok(result) => result.map_err(|_| AdapterError::new("online recognition worker failed"))?,
        Err(_) => {
            worker.abort();
            let _ = worker.await;
            Err(AdapterError::new(
                "online recognition cleanup deadline expired",
            ))
        }
    }
}

/// Direct ownership: no task in this set owns another task. A single absolute
/// cancellation deadline covers every worker and late transfer; all remaining
/// handles are aborted then joined, preserving the first observed failure.
async fn complete_online_io(
    media: OwnedWorker,
    mut recognition: oneshot::Receiver<RecognitionWorkers>,
    mut drain: oneshot::Receiver<OwnedWorker>,
    cancellation: CancellationToken,
) -> Result<(), AdapterError> {
    let mut workers = FuturesUnordered::new();
    workers.push(media);
    let (mut recognition_open, mut drain_open) = (true, true);
    let mut deadline = None;
    let mut first_error = None;
    loop {
        if workers.is_empty() && !recognition_open && !drain_open {
            return first_error.map_or(Ok(()), Err);
        }
        tokio::select! {
            biased;
            result = workers.next(), if !workers.is_empty() => {
                let result = result.expect("owned worker present").unwrap_or_else(|_| Err(AdapterError::new("online recognition worker failed")));
                if let Err(error) = result { first_error.get_or_insert(error); }
            },
            result = &mut recognition, if recognition_open => {
                recognition_open = false;
                if let Ok(handles) = result { workers.extend(handles); }
            },
            result = &mut drain, if drain_open => {
                drain_open = false;
                if let Ok(handle) = result { workers.push(handle); }
            },
            _ = cancellation.cancelled(), if deadline.is_none() => {
                deadline = Some(tokio::time::Instant::now() + Duration::from_secs(2));
                recognition.close(); drain.close();
                if recognition_open {
                    if let Ok(handles) = recognition.try_recv() { workers.extend(handles); }
                    recognition_open = false;
                }
                if drain_open {
                    if let Ok(handle) = drain.try_recv() { workers.push(handle); }
                    drain_open = false;
                }
            },
            _ = async {
                match deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            } => {
                first_error.get_or_insert_with(|| AdapterError::new("online recognition cleanup deadline expired"));
                for worker in workers.iter() { worker.abort(); }
                while workers.next().await.is_some() {}
                return Err(first_error.expect("cleanup failure retained"));
            },
        }
    }
}

#[derive(Clone, Debug)]
pub struct VoicePolicyTemplate {
    privacy_mode: PrivacyMode,
    speech_start_ms: u64,
    final_silence_ms: u64,
    components: Vec<ComponentDescriptor>,
    response_mode: VoiceResponseMode,
}

impl VoicePolicyTemplate {
    pub(crate) fn new(
        privacy_mode: PrivacyMode,
        speech_start_ms: u64,
        final_silence_ms: u64,
        components: Vec<ComponentDescriptor>,
    ) -> Result<Self, RuntimeError> {
        validate_voice_policy(&VoiceSessionPolicy::new(
            SessionId::new(1),
            privacy_mode,
            speech_start_ms,
            final_silence_ms,
            components.clone(),
        )?)?;
        Ok(Self {
            privacy_mode,
            speech_start_ms,
            final_silence_ms,
            components,
            response_mode: VoiceResponseMode::Automatic,
        })
    }

    pub(crate) fn with_response_mode(mut self, response_mode: VoiceResponseMode) -> Self {
        self.response_mode = response_mode;
        self
    }

    /// The response mode of a session whose client names none.
    pub const fn response_mode(&self) -> VoiceResponseMode {
        self.response_mode
    }

    pub fn for_session(&self, session_id: SessionId) -> Result<VoiceSessionPolicy, RuntimeError> {
        VoiceSessionPolicy::new(
            session_id,
            self.privacy_mode,
            self.speech_start_ms,
            self.final_silence_ms,
            self.components.clone(),
        )
    }
}

#[cfg(test)]
mod ownership_tests {
    use super::*;
    use conversation_model_adapters::{
        MockAudioCapture, MockContinuousAudioOutput, MockVoiceCaptureControl,
    };
    use conversation_protocol::VoiceActivity;
    use std::sync::Mutex;
    use std::time::Duration;

    struct ControlledInput(Mutex<Option<mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>>>);
    impl VoiceInput for ControlledInput {
        fn start<'a>(
            &'a self,
            _: SessionId,
            _: CancellationToken,
        ) -> AdapterFuture<'a, mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>> {
            Box::pin(async move { Ok(self.0.lock().unwrap().take().unwrap()) })
        }
    }
    struct ControlledFactory(Arc<ControlledInput>);
    impl VoiceIoFactory for ControlledFactory {
        fn start<'a>(
            &'a self,
            _: SessionId,
            cancellation: CancellationToken,
        ) -> AdapterFuture<'a, VoiceIoSession> {
            Box::pin(async move {
                Ok(VoiceIoSession {
                    input: self.0.clone(),
                    capture: Arc::new(MockVoiceCaptureControl::new()),
                    output: Arc::new(MockContinuousAudioOutput::new()),
                    completion: tokio::spawn(async move {
                        cancellation.cancelled().await;
                        Ok(())
                    }),
                })
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn online_relay_maps_speech_boundaries_to_local_timed_activity_before_wording() {
        let (_media_sender, media) = mpsc::channel(1);
        let (recognition_sender, recognition) = mpsc::channel(3);
        let (sender, mut events) = mpsc::channel(1);
        let cancellation = CancellationToken::new();
        let recognition_cancellation = cancellation.child_token();
        let worker = tokio::spawn(relay_online_input(
            media,
            recognition,
            sender,
            cancellation.clone(),
            recognition_cancellation.clone(),
            None,
            None,
        ));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(37)).await;
        recognition_sender
            .send(Ok(RecognitionEvent::SpeechStarted))
            .await
            .unwrap();
        let onset = events.recv().await.unwrap();
        tokio::time::advance(Duration::from_millis(81)).await;
        recognition_sender
            .send(Ok(RecognitionEvent::SpeechEnded))
            .await
            .unwrap();
        recognition_sender
            .send(Ok(RecognitionEvent::FinalizedUtterance(
                conversation_model_adapters::FinalizedUtterance::new(1, "wording").unwrap(),
            )))
            .await
            .unwrap();
        let end = events.recv().await.unwrap();
        let wording = events.recv().await.unwrap();
        cancellation.cancel();
        await_owned_worker(worker, cancellation).await.unwrap();
        assert!(matches!(
            onset,
            Ok(VoiceInputEvent::Activity(VoiceActivity::SpeechStarted {
                at_ms: 37
            }))
        ));
        assert!(matches!(
            end,
            Ok(VoiceInputEvent::Activity(VoiceActivity::SpeechEnded {
                at_ms: 118
            }))
        ));
        assert!(matches!(
            wording,
            Ok(VoiceInputEvent::Recognition(
                RecognitionEvent::FinalizedUtterance(_)
            ))
        ));
        assert!(recognition_cancellation.is_cancelled());
        assert!(events.is_closed());
    }

    #[tokio::test]
    async fn full_activity_delivery_is_reaped_on_cancellation_or_consumer_drop() {
        for drop_consumer in [false, true] {
            let (_media_sender, media) = mpsc::channel(1);
            let (recognition_sender, recognition) = mpsc::channel(3);
            for event in [
                RecognitionEvent::SpeechStarted,
                RecognitionEvent::SpeechEnded,
                RecognitionEvent::SpeechStarted,
            ] {
                recognition_sender.send(Ok(event)).await.unwrap();
            }
            let (sender, events) = mpsc::channel(1);
            let cancellation = CancellationToken::new();
            let recognition_cancellation = cancellation.child_token();
            let worker = tokio::spawn(relay_online_input(
                media,
                recognition,
                sender,
                cancellation.clone(),
                recognition_cancellation.clone(),
                None,
                None,
            ));
            tokio::time::timeout(Duration::from_secs(2), async {
                while recognition_sender.capacity() != 2 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            // First activity fills output; second has been removed upstream
            // and is now blocked on delivery. Neither path may detach it.
            assert!(!worker.is_finished());
            if drop_consumer {
                drop(events);
            } else {
                cancellation.cancel();
            }
            tokio::time::timeout(Duration::from_secs(2), worker)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(recognition_cancellation.is_cancelled());
            assert!(recognition_sender.is_closed());
        }
    }

    #[tokio::test]
    async fn online_factory_routes_validated_socket_activity_without_media_vad() {
        use futures_util::SinkExt;
        use serde_json::json;
        use tokio_tungstenite::tungstenite::Message;

        const ENV: &str = "CONVERSATION_GATEWAY_ACTIVITY_ROUTE_TEST";
        std::env::set_var(ENV, "fake-activity-credential");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!(
            "ws://{}/v1/realtime?intent=transcription",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            socket
                .send(Message::Text(
                    json!({"type":"session.created","session":{"type":"transcription"}})
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
            let update = socket.next().await.unwrap().unwrap();
            let update: serde_json::Value =
                serde_json::from_str(update.to_text().unwrap()).unwrap();
            socket
                .send(Message::Text(
                    json!({"type":"session.updated","session":update["session"]})
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
            // Deliberately unrelated provider offsets: they must never become
            // public session activity timing. No media VAD events are supplied.
            for event in [
                json!({"type":"input_audio_buffer.speech_started","item_id":"A","audio_start_ms":1000000}),
                json!({"type":"input_audio_buffer.speech_started","item_id":"A","audio_start_ms":1000000}),
                json!({"type":"input_audio_buffer.speech_stopped","item_id":"A","audio_end_ms":2000000}),
                json!({"type":"input_audio_buffer.speech_stopped","item_id":"A","audio_end_ms":2000000}),
                json!({"type":"input_audio_buffer.committed","item_id":"A","previous_item_id":null}),
                json!({"type":"conversation.item.input_audio_transcription.completed","item_id":"A","content_index":0,"transcript":"wording"}),
            ] {
                socket
                    .send(Message::Text(event.to_string().into()))
                    .await
                    .unwrap();
            }
            while let Some(Ok(message)) = socket.next().await {
                if matches!(message, Message::Close(_)) {
                    break;
                }
            }
        });
        let (_media_sender, media) = mpsc::channel(1);
        let (capture_sender, capture) = mpsc::channel(1);
        let factory = OnlineRecognitionVoiceIoFactory {
            media_io: Arc::new(ControlledFactory(Arc::new(ControlledInput(Mutex::new(
                Some(media),
            ))))),
            config: OpenAiSpeechRecognitionConfig::new(endpoint, "configured-model", ENV)
                .unwrap()
                .with_server_vad(0.5, 300, 500)
                .unwrap(),
            capture: Arc::new(ControlledCapture(Mutex::new(Some(capture)))),
            turn_audio: None,
        };
        let cancellation = CancellationToken::new();
        let session = factory
            .start(SessionId::new(7), cancellation.clone())
            .await
            .unwrap();
        let mut input = session
            .input
            .start(SessionId::new(7), cancellation.clone())
            .await
            .unwrap();
        let observed = tokio::time::timeout(Duration::from_secs(2), async {
            let mut events = Vec::new();
            for _ in 0..3 {
                events.push(input.recv().await.unwrap().unwrap());
            }
            events
        })
        .await;
        cancellation.cancel();
        let completion = tokio::time::timeout(Duration::from_secs(2), session.completion)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
        let events = observed.unwrap();
        assert!(
            matches!(events[0], VoiceInputEvent::Activity(VoiceActivity::SpeechStarted { at_ms }) if at_ms < 2000)
        );
        assert!(
            matches!(events[1], VoiceInputEvent::Activity(VoiceActivity::SpeechEnded { at_ms }) if at_ms < 2000)
        );
        assert!(matches!(
            events[2],
            VoiceInputEvent::Recognition(RecognitionEvent::FinalizedUtterance(_))
        ));
        assert_eq!(completion, Ok(()));
        assert!(input.is_closed());
        assert!(
            capture_sender.is_closed(),
            "factory completion must include its independent capture drain"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_ready_final_is_not_starved_by_ready_media_capture() {
        let (media_sender, media) = mpsc::channel(4);
        for at_ms in 1..=4 {
            media_sender
                .send(Ok(VoiceInputEvent::Activity(
                    VoiceActivity::SpeechContinued { at_ms },
                )))
                .await
                .unwrap();
        }
        let (recognition_sender, recognition) = mpsc::channel(2);
        recognition_sender
            .send(Ok(RecognitionEvent::FinalizedUtterance(
                conversation_model_adapters::FinalizedUtterance::new(1, "ready wording").unwrap(),
            )))
            .await
            .unwrap();
        recognition_sender
            .send(Ok(RecognitionEvent::FinalizedUtterance(
                conversation_model_adapters::FinalizedUtterance::new(2, "also ready").unwrap(),
            )))
            .await
            .unwrap();
        let (sender, mut events) = mpsc::channel(1);
        let cancellation = CancellationToken::new();
        let worker = tokio::spawn(relay_online_input(
            media,
            recognition,
            sender,
            cancellation.clone(),
            cancellation.child_token(),
            None,
            None,
        ));
        let first = events.recv().await.unwrap().unwrap();
        let second = events.recv().await.unwrap().unwrap();
        cancellation.cancel();
        await_owned_worker(worker, cancellation).await.unwrap();
        assert!(
            matches!(
                first,
                VoiceInputEvent::Recognition(RecognitionEvent::FinalizedUtterance(_))
            ),
            "an already-ready final must not wait behind a continuous ready media stream"
        );
        assert!(
            matches!(second, VoiceInputEvent::Activity(_)),
            "ready recording/media must get the next slot"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn shared_cleanup_deadline_reaps_every_held_worker_and_preserves_first_failure() {
        struct Dropped(Arc<std::sync::atomic::AtomicUsize>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (ready, mut started) = mpsc::channel(3);
        let spawn_held = || {
            let guard = Dropped(dropped.clone());
            let ready = ready.clone();
            tokio::spawn(async move {
                let _guard = guard;
                ready.send(()).await.unwrap();
                std::future::pending::<Result<(), AdapterError>>().await
            })
        };
        let (recognition_sender, recognition) = oneshot::channel();
        let (drain_sender, drain) = oneshot::channel();
        recognition_sender
            .send([spawn_held(), spawn_held()])
            .unwrap();
        drain_sender.send(spawn_held()).unwrap();
        let cancellation = CancellationToken::new();
        let worker = tokio::spawn(complete_online_io(
            tokio::spawn(async { Err(AdapterError::new("first media failure")) }),
            recognition,
            drain,
            cancellation.clone(),
        ));
        for _ in 0..3 {
            started.recv().await.unwrap();
        }
        tokio::task::yield_now().await;
        let cancelled_at = tokio::time::Instant::now();
        cancellation.cancel();
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(1_999)).await;
        assert!(
            !worker.is_finished(),
            "held workers must be joined or aborted, not dropped"
        );
        tokio::time::advance(Duration::from_millis(1)).await;
        let result = worker.await.unwrap().unwrap_err();
        assert_eq!(result.message(), "first media failure");
        assert_eq!(
            tokio::time::Instant::now() - cancelled_at,
            Duration::from_secs(2)
        );
        assert_eq!(
            dropped.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "every held worker must be reaped by the shared deadline"
        );
    }

    struct ControlledCapture(Mutex<Option<mpsc::Receiver<Result<CaptureEvent, AdapterError>>>>);
    impl AudioCapture for ControlledCapture {
        fn start<'a>(
            &'a self,
            _: SessionId,
            _: CancellationToken,
        ) -> AdapterFuture<'a, mpsc::Receiver<Result<CaptureEvent, AdapterError>>> {
            Box::pin(async move { Ok(self.0.lock().unwrap().take().unwrap()) })
        }
    }

    #[tokio::test]
    async fn media_lifetime_capture_bounds_forwarding_then_drains_after_provider_drop() {
        let (source, receiver) = mpsc::channel(1);
        let (transfer, completion) = oneshot::channel();
        let cancellation = CancellationToken::new();
        let capture = MediaLifetimeCapture {
            source: Arc::new(ControlledCapture(Mutex::new(Some(receiver)))),
            cancellation: cancellation.clone(),
            completion: Mutex::new(Some(transfer)),
            epoch: Arc::default(),
            draining: Default::default(),
        };
        let provider = capture
            .start(SessionId::new(1), CancellationToken::new())
            .await
            .unwrap();
        let worker = completion.await.unwrap();
        let frame = conversation_model_adapters::AudioFrame::new(
            conversation_protocol::TurnId::new(1),
            conversation_protocol::GenerationId::new(1),
            conversation_protocol::UtteranceId::new(1),
            1,
            conversation_model_adapters::PcmFormat::new(
                24_000,
                1,
                conversation_model_adapters::PcmSampleFormat::Signed16LittleEndian,
            )
            .unwrap(),
            vec![0; 64 * 1024],
        )
        .unwrap();
        // One forwarded + one pending + the capacity-one test source. The
        // fourth cannot enter while the provider holds its full receiver.
        tokio::time::timeout(Duration::from_secs(2), async {
            for _ in 0..3 {
                source
                    .send(Ok(CaptureEvent::Frame(frame.clone())))
                    .await
                    .unwrap();
            }
        })
        .await
        .unwrap();
        assert!(matches!(
            source.try_send(Ok(CaptureEvent::Frame(frame.clone()))),
            Err(mpsc::error::TrySendError::Full(_))
        ));
        drop(provider);
        tokio::time::timeout(Duration::from_secs(2), async {
            for _ in 0..32 {
                source
                    .send(Ok(CaptureEvent::Frame(frame.clone())))
                    .await
                    .unwrap();
            }
        })
        .await
        .unwrap();
        assert!(
            !worker.is_finished(),
            "provider EOF must not end media draining"
        );
        cancellation.cancel();
        await_owned_worker(worker, cancellation).await.unwrap();
        assert!(
            source.is_closed(),
            "completion must include the exact source receiver"
        );
    }

    #[tokio::test]
    async fn media_lifetime_capture_reaps_late_completion_transfer_without_cancelling_parent() {
        let (source, receiver) = mpsc::channel(1);
        let (transfer, completion) = oneshot::channel();
        drop(completion);
        let parent = CancellationToken::new();
        let capture = MediaLifetimeCapture {
            source: Arc::new(ControlledCapture(Mutex::new(Some(receiver)))),
            cancellation: parent.child_token(),
            completion: Mutex::new(Some(transfer)),
            epoch: Arc::default(),
            draining: Default::default(),
        };
        assert!(capture
            .start(SessionId::new(1), CancellationToken::new())
            .await
            .is_err());
        assert!(
            source.is_closed(),
            "rejected transfer must reap, not detach, the drain"
        );
        assert!(!parent.is_cancelled());
    }

    #[tokio::test]
    async fn online_factory_completion_joins_a_relay_blocked_on_full_downstream() {
        const ENV: &str = "CONVERSATION_TASK11_GATEWAY_OWNERSHIP_TEST";
        std::env::set_var(ENV, "fake-task11-credential");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = OpenAiSpeechRecognitionConfig::new(
            format!(
                "ws://{}/v1/realtime?intent=transcription",
                listener.local_addr().unwrap()
            ),
            "configured-model",
            ENV,
        )
        .unwrap()
        .with_server_vad(0.5, 300, 500)
        .unwrap();
        let (sender, receiver) = mpsc::channel(1);
        let factory = OnlineRecognitionVoiceIoFactory {
            media_io: Arc::new(ControlledFactory(Arc::new(ControlledInput(Mutex::new(
                Some(receiver),
            ))))),
            config,
            capture: Arc::new(MockAudioCapture::new([])),
            turn_audio: None,
        };
        let cancellation = CancellationToken::new();
        let session = factory
            .start(SessionId::new(7), cancellation.clone())
            .await
            .unwrap();
        let input = session
            .input
            .start(SessionId::new(7), cancellation.clone())
            .await
            .unwrap();
        // Capacity16 is full and the seventeenth relay send is pending when the
        // source's eighteenth send enters its capacity1 queue. No sleep race.
        tokio::time::timeout(Duration::from_secs(2), async {
            for at_ms in 0..18 {
                sender
                    .send(Ok(VoiceInputEvent::Activity(
                        VoiceActivity::SpeechContinued { at_ms },
                    )))
                    .await
                    .unwrap();
            }
        })
        .await
        .unwrap();
        cancellation.cancel();
        let completed = tokio::time::timeout(Duration::from_secs(2), session.completion)
            .await
            .unwrap()
            .unwrap();
        let relay_closed = input.is_closed();
        drop(input);
        drop(sender);
        drop(listener);
        assert_eq!(completed, Ok(()));
        assert!(
            relay_closed,
            "factory completion returned while its blocked relay still owned the output sender"
        );
    }

    /// A recognizer whose every restart hands out the next scripted epoch (then the default
    /// one), recording when each start happened. It can hang its starts, or hold each epoch's
    /// actor until the session cancels it.
    struct ScriptedRestarts {
        epochs: Mutex<std::collections::VecDeque<Vec<Result<RecognitionEvent, AdapterError>>>>,
        default_epoch: Vec<Result<RecognitionEvent, AdapterError>>,
        started_at: Mutex<Vec<tokio::time::Instant>>,
        hang_start: bool,
        hold_actor: bool,
    }

    impl ScriptedRestarts {
        fn new<const N: usize>(epochs: [Vec<Result<RecognitionEvent, AdapterError>>; N]) -> Self {
            Self {
                epochs: Mutex::new(epochs.into_iter().collect()),
                default_epoch: vec![Err(AdapterError::new("provider still down")
                    .with_stage(RuntimeStage::SpeechRecognizer))],
                started_at: Mutex::new(Vec::new()),
                hang_start: false,
                hold_actor: false,
            }
        }

        fn starts(&self) -> Vec<tokio::time::Instant> {
            self.started_at.lock().unwrap().clone()
        }
    }

    impl SpeechRecognizer for ScriptedRestarts {
        fn start<'a>(
            &'a self,
            _: SessionId,
            cancellation: CancellationToken,
        ) -> AdapterFuture<'a, conversation_model_adapters::RecognitionStream> {
            Box::pin(async move {
                self.started_at
                    .lock()
                    .unwrap()
                    .push(tokio::time::Instant::now());
                if self.hang_start {
                    std::future::pending::<()>().await;
                }
                let script = self
                    .epochs
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| self.default_epoch.clone());
                let (events, receiver) = mpsc::channel(script.len().max(1));
                for event in script {
                    events.try_send(event).unwrap();
                }
                drop(events);
                let hold = self.hold_actor;
                let completion = tokio::spawn(async move {
                    if hold {
                        cancellation.cancelled().await;
                    }
                    Ok(())
                });
                Ok(conversation_model_adapters::RecognitionStream {
                    events: receiver,
                    completion,
                })
            })
        }
    }

    type VoiceInputSender = mpsc::Sender<Result<VoiceInputEvent, AdapterError>>;
    type VoiceInputReceiver = mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>;

    /// Runs the relay with a first epoch that has already failed, so restarts begin at once.
    fn relay_after_a_failure(
        restarts: Arc<ScriptedRestarts>,
    ) -> (
        VoiceInputSender,
        VoiceInputReceiver,
        CancellationToken,
        OwnedWorker,
    ) {
        let (media_sender, media) = mpsc::channel(1);
        let (recognition_sender, recognition) = mpsc::channel(1);
        recognition_sender
            .try_send(Err(
                AdapterError::new("provider down").with_stage(RuntimeStage::SpeechRecognizer)
            ))
            .unwrap();
        drop(recognition_sender);
        let (sender, events) = mpsc::channel(1024);
        let cancellation = CancellationToken::new();
        let worker = tokio::spawn(relay_online_input(
            media,
            recognition,
            sender,
            cancellation.clone(),
            cancellation.child_token(),
            Some(RecognitionRestart {
                recognizer: restarts,
                session_id: SessionId::new(7),
            }),
            None,
        ));
        (media_sender, events, cancellation, worker)
    }

    fn assert_window_bound(starts: &[tokio::time::Instant]) {
        for (index, first) in starts.iter().enumerate() {
            let in_window = starts[index..]
                .iter()
                .take_while(|at| **at < *first + RECOGNITION_RESTART_WINDOW)
                .count();
            assert!(
                in_window <= RECOGNITION_RESTARTS_PER_WINDOW,
                "{in_window} restarts within one window"
            );
        }
    }

    fn final_utterance(segment_id: u64, text: &str) -> Result<RecognitionEvent, AdapterError> {
        Ok(RecognitionEvent::FinalizedUtterance(
            conversation_model_adapters::FinalizedUtterance::new(segment_id, text).unwrap(),
        ))
    }

    #[tokio::test(start_paused = true)]
    async fn recognition_restarts_after_a_failure_and_keeps_segment_identity_increasing() {
        let (_media_sender, media) = mpsc::channel(1);
        let (recognition_sender, recognition) = mpsc::channel(4);
        recognition_sender
            .send(final_utterance(1, "before"))
            .await
            .unwrap();
        recognition_sender
            .send(final_utterance(2, "before too"))
            .await
            .unwrap();
        recognition_sender
            .send(Err(AdapterError::new("capture discontinuity")
                .with_stage(RuntimeStage::SpeechRecognizer)))
            .await
            .unwrap();
        drop(recognition_sender);
        let restarts = Arc::new(ScriptedRestarts::new([vec![final_utterance(
            1,
            "after restart",
        )]]));
        let (sender, mut events) = mpsc::channel(8);
        let cancellation = CancellationToken::new();
        let worker = tokio::spawn(relay_online_input(
            media,
            recognition,
            sender,
            cancellation.clone(),
            cancellation.child_token(),
            Some(RecognitionRestart {
                recognizer: restarts.clone(),
                session_id: SessionId::new(7),
            }),
            None,
        ));
        let mut segments = Vec::new();
        let mut failures = 0;
        let observed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match events.recv().await.unwrap() {
                    Ok(VoiceInputEvent::Recognition(RecognitionEvent::FinalizedUtterance(
                        utterance,
                    ))) => {
                        segments.push((utterance.segment_id(), utterance.text().to_owned()));
                        if utterance.text() == "after restart" {
                            return;
                        }
                    }
                    Err(error) => {
                        assert_eq!(error.stage(), Some(RuntimeStage::SpeechRecognizer));
                        failures += 1;
                    }
                    other => panic!("unexpected relay output {other:?}"),
                }
            }
        })
        .await;
        cancellation.cancel();
        await_owned_worker(worker, cancellation).await.unwrap();
        observed.expect("recognition came back within the session");
        assert!(failures >= 1, "the failure is still reported");
        assert_eq!(
            segments,
            vec![
                (1, "before".to_owned()),
                (2, "before too".to_owned()),
                (3, "after restart".to_owned())
            ],
            "a restarted epoch never reuses a segment identity"
        );
        assert_eq!(restarts.starts().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn recognition_restarts_are_limited_per_window_and_resume_after_it() {
        let restarts = Arc::new(ScriptedRestarts::new([]));
        let (_media, mut events, cancellation, worker) = relay_after_a_failure(restarts.clone());
        tokio::time::sleep(Duration::from_secs(299)).await;
        assert_eq!(restarts.starts().len(), RECOGNITION_RESTARTS_PER_WINDOW);
        tokio::time::sleep(Duration::from_secs(20)).await;
        assert!(
            restarts.starts().len() > RECOGNITION_RESTARTS_PER_WINDOW,
            "recognition keeps trying once the window slides"
        );
        tokio::time::sleep(Duration::from_secs(1800)).await;
        assert_window_bound(&restarts.starts());
        let mut reported = 0;
        while let Ok(event) = events.try_recv() {
            assert!(
                matches!(event, Err(ref error) if error.stage() == Some(RuntimeStage::SpeechRecognizer))
            );
            reported += 1;
        }
        assert_eq!(
            reported,
            1 + restarts.starts().len(),
            "every failed epoch is reported"
        );
        cancellation.cancel();
        await_owned_worker(worker, cancellation).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn speech_activity_without_transcripts_does_not_lift_the_restart_limit() {
        let mut restarts = ScriptedRestarts::new([]);
        restarts.default_epoch = vec![
            Ok(RecognitionEvent::SpeechStarted),
            Err(AdapterError::new("item failed").with_stage(RuntimeStage::SpeechRecognizer)),
        ];
        let restarts = Arc::new(restarts);
        let (_media, _events, cancellation, worker) = relay_after_a_failure(restarts.clone());
        tokio::time::sleep(Duration::from_secs(299)).await;
        assert_eq!(restarts.starts().len(), RECOGNITION_RESTARTS_PER_WINDOW);
        tokio::time::sleep(Duration::from_secs(1800)).await;
        assert_window_bound(&restarts.starts());
        cancellation.cancel();
        await_owned_worker(worker, cancellation).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_delivered_transcript_resets_the_restart_backoff() {
        let down = || {
            vec![Err(
                AdapterError::new("provider down").with_stage(RuntimeStage::SpeechRecognizer)
            )]
        };
        let restarts = Arc::new(ScriptedRestarts::new([
            down(),
            down(),
            down(),
            vec![
                final_utterance(1, "it works again"),
                Err(AdapterError::new("then fails").with_stage(RuntimeStage::SpeechRecognizer)),
            ],
        ]));
        let (_media, _events, cancellation, worker) = relay_after_a_failure(restarts.clone());
        tokio::time::sleep(Duration::from_secs(30)).await;
        let starts = restarts.starts();
        assert!(starts.len() >= 5, "{starts:?}");
        assert!(
            starts[3] - starts[2] >= Duration::from_secs(2),
            "failures back off"
        );
        assert!(
            starts[4] - starts[3] <= Duration::from_millis(300),
            "a transcript resets the backoff: {:?}",
            starts[4] - starts[3]
        );
        cancellation.cancel();
        await_owned_worker(worker, cancellation).await.unwrap();
    }

    async fn assert_media_relayed_promptly(
        media: &mpsc::Sender<Result<VoiceInputEvent, AdapterError>>,
        events: &mut mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>,
    ) {
        while events.try_recv().is_ok() {}
        let sent_at = tokio::time::Instant::now();
        media
            .send(Ok(VoiceInputEvent::Activity(
                VoiceActivity::SpeechContinued { at_ms: 42 },
            )))
            .await
            .unwrap();
        loop {
            let event = tokio::time::timeout(Duration::from_millis(50), events.recv())
                .await
                .expect("media waited on recognition restart work")
                .unwrap();
            if matches!(
                event,
                Ok(VoiceInputEvent::Activity(VoiceActivity::SpeechContinued {
                    at_ms: 42
                }))
            ) {
                break;
            }
        }
        assert!(tokio::time::Instant::now() - sent_at < Duration::from_millis(50));
    }

    #[tokio::test(start_paused = true)]
    async fn media_is_relayed_while_a_recognition_restart_is_starting() {
        let mut restarts = ScriptedRestarts::new([]);
        restarts.hang_start = true;
        let restarts = Arc::new(restarts);
        let (media, mut events, cancellation, worker) = relay_after_a_failure(restarts.clone());
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(restarts.starts().len(), 1, "the restart is in progress");
        assert_media_relayed_promptly(&media, &mut events).await;
        cancellation.cancel();
        await_owned_worker(worker, cancellation).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn media_is_relayed_while_an_ended_epoch_is_still_being_reaped() {
        let mut restarts = ScriptedRestarts::new([]);
        restarts.hold_actor = true;
        let restarts = Arc::new(restarts);
        let (media, mut events, cancellation, worker) = relay_after_a_failure(restarts.clone());
        // The first restart (250 ms) ends at once while its actor is still running.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(restarts.starts().len(), 1);
        assert_media_relayed_promptly(&media, &mut events).await;
        cancellation.cancel();
        await_owned_worker(worker, cancellation).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn the_relay_notes_each_renumbered_final_before_forwarding_it() {
        use crate::speaker_audio::test_frames::{evidence, timed_run};
        use crate::speaker_audio::MediaTurnAudio;
        use conversation_model_adapters::CaptureObserver;

        let near = |samples: &[f32], value: f32| {
            samples
                .iter()
                .all(|sample| (sample - value / 32_768.0).abs() < 1e-4)
        };
        let turn_audio = Arc::new(MediaTurnAudio::new());
        // 2 s of capture: 1000 for the first second, -2000 for the second.
        for frame in timed_run(1, 0, 50, 1000)
            .iter()
            .chain(&timed_run(51, 24_000, 50, -2000))
        {
            turn_audio.observe(frame, false);
        }
        let with_range = |segment_id, start, end| {
            Ok(RecognitionEvent::FinalizedUtterance(
                FinalizedUtterance::new(segment_id, "words")
                    .unwrap()
                    .with_capture_evidence(evidence(start, end))
                    .unwrap(),
            ))
        };
        let (media_sender, media) = mpsc::channel(1);
        let (recognition_sender, recognition) = mpsc::channel(4);
        // The restarted epoch's segment 1 is the session's segment 2.
        let restarts = Arc::new(ScriptedRestarts::new([vec![with_range(1, 24_000, 36_000)]]));
        // A one-event queue: a final the relay has taken waits behind an unread event.
        let (sender, mut events) = mpsc::channel(1);
        let cancellation = CancellationToken::new();
        let worker = tokio::spawn(relay_online_input(
            media,
            recognition,
            sender,
            cancellation.clone(),
            cancellation.child_token(),
            Some(RecognitionRestart {
                recognizer: restarts.clone(),
                session_id: SessionId::new(7),
            }),
            Some(turn_audio.clone()),
        ));
        media_sender
            .send(Ok(VoiceInputEvent::Activity(
                VoiceActivity::SpeechContinued { at_ms: 1 },
            )))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        recognition_sender
            .send(with_range(1, 0, 12_000))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(events.len(), 1, "the final has not been forwarded yet");
        let first = turn_audio
            .turn_audio(1)
            .expect("the final was noted before it was forwarded");
        assert_eq!(first.samples.len(), 8_000);
        assert!(near(&first.samples, 1000.0));
        assert!(matches!(
            events.recv().await,
            Some(Ok(VoiceInputEvent::Activity(_)))
        ));
        assert!(matches!(
            events.recv().await,
            Some(Ok(VoiceInputEvent::Recognition(RecognitionEvent::FinalizedUtterance(utterance))))
                if utterance.segment_id() == 1
        ));

        recognition_sender
            .send(Err(AdapterError::new("capture discontinuity")
                .with_stage(RuntimeStage::SpeechRecognizer)))
            .await
            .unwrap();
        drop(recognition_sender);
        let renumbered = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(Ok(VoiceInputEvent::Recognition(
                    RecognitionEvent::FinalizedUtterance(utterance),
                ))) = events.recv().await
                {
                    return utterance.segment_id();
                }
            }
        })
        .await
        .expect("the restarted epoch's final was forwarded");
        cancellation.cancel();
        await_owned_worker(worker, cancellation).await.unwrap();
        assert_eq!(renumbered, 2);
        let second = turn_audio
            .turn_audio(2)
            .expect("the final was noted under its session-wide id");
        assert_eq!(second.samples.len(), 8_000);
        assert!(near(&second.samples, -2000.0));
        assert!(near(&turn_audio.turn_audio(1).unwrap().samples, 1000.0));
    }

    #[tokio::test]
    async fn a_restarted_recognition_epoch_takes_over_the_media_lifetime_capture() {
        let (source, receiver) = mpsc::channel(1);
        let (transfer, completion) = oneshot::channel();
        let cancellation = CancellationToken::new();
        let capture = MediaLifetimeCapture {
            source: Arc::new(ControlledCapture(Mutex::new(Some(receiver)))),
            cancellation: cancellation.clone(),
            completion: Mutex::new(Some(transfer)),
            epoch: Arc::default(),
            draining: Default::default(),
        };
        let first = capture
            .start(SessionId::new(1), CancellationToken::new())
            .await
            .unwrap();
        let worker = completion.await.unwrap();
        drop(first);
        let mut second = capture
            .start(SessionId::new(1), CancellationToken::new())
            .await
            .expect("a later epoch restarts on the same drain");
        source
            .send(Ok(CaptureEvent::Discontinuity { at_ms: 7 }))
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), second.recv()).await,
            Ok(Some(Ok(CaptureEvent::Discontinuity { at_ms: 7 })))
        ));
        cancellation.cancel();
        await_owned_worker(worker, cancellation).await.unwrap();
        assert!(source.is_closed());
    }
}
