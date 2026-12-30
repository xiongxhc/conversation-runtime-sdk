use std::collections::{BTreeMap, VecDeque};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use command_fds::{CommandFdExt, FdMapping};
use conversation_protocol::{
    GenerationId, PlaybackState, RuntimeStage, SessionId, TurnId, UtteranceId, VoiceActivity,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex, Notify, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::codec::{
    decode_frame, decode_frame_at_eof, encode_frame, SidecarControl, SidecarFailureCode,
    SidecarFrame, SidecarFrameKind, SidecarTurnAudioFrame, MAX_CONTROL_PAYLOAD_BYTES,
    MAX_TURN_AUDIO_PAYLOAD_BYTES, PROTOCOL_VERSION, TURN_AUDIO_PROTOCOL_VERSION,
};
use crate::turn_audio::TurnAudioRun;
use crate::{
    AdapterError, AdapterFuture, AudioDeviceStatus, AudioFrame, CaptureEvent, CapturedTurnAudio,
    ContinuousAudioOutput, PlaybackReceipt, RecognitionEvent, RecognitionHypothesis,
    SidecarTurnAudio, TurnAudioArrival, TurnAudioArrivalObserver, VoiceCaptureControl, VoiceInput,
    VoiceInputEvent, VoiceIoFactory, VoiceIoSession,
};

const SPEECH_START_MS: std::ops::RangeInclusive<u64> = 100..=1_000;
const FINAL_SILENCE_MS: std::ops::RangeInclusive<u64> = 200..=3_000;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const TASK_CLEANUP_TIMEOUT: Duration = Duration::from_millis(100);
const LAST_WORDS_TIMEOUT: Duration = Duration::from_secs(1);
const CONTROL_QUEUE_CAPACITY: usize = 16;
const MEDIA_QUEUE_CAPACITY: usize = 100;
const INPUT_QUEUE_CAPACITY: usize = 32;
const RELIABLE_INPUT_QUEUE_CAPACITY: usize = 16;
const NONTERMINAL_INPUT_QUEUE_CAPACITY: usize = 1;
const DEFAULT_MAX_STDERR_BYTES: usize = 64 * 1024;
const MAX_QUEUED_MEDIA_NANOS: u128 = 2_000_000_000;

#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SystemDevice {
    SystemDefault,
    Named(String),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum SidecarAsrBackend {
    #[default]
    Whisperkit,
    Sensevoice,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MacOsVoiceSidecarConfig {
    executable: PathBuf,
    model_path: PathBuf,
    device: SystemDevice,
    asr_backend: SidecarAsrBackend,
    language: Option<String>,
    speech_start_ms: u64,
    final_silence_ms: u64,
    max_payload_bytes: usize,
    max_stderr_bytes: usize,
    turn_audio: Option<SidecarTurnAudio>,
}

impl MacOsVoiceSidecarConfig {
    pub fn new(
        executable: impl AsRef<Path>,
        model_path: impl AsRef<Path>,
        device: SystemDevice,
        download: bool,
        speech_start_ms: u64,
        final_silence_ms: u64,
    ) -> Result<Self, AdapterError> {
        let executable = executable.as_ref();
        let model_path = model_path.as_ref();
        require_absolute_path(executable, "sidecar executable")?;
        require_executable_file(executable)?;
        require_absolute_path(model_path, "ASR model path")?;
        if device != SystemDevice::SystemDefault {
            return Err(configuration_error(
                "only the system-default audio device is supported",
            ));
        }
        if download {
            return Err(configuration_error(
                "local ASR model download must be disabled",
            ));
        }
        if !SPEECH_START_MS.contains(&speech_start_ms) {
            return Err(configuration_error(
                "speech start threshold is outside the supported range",
            ));
        }
        if !FINAL_SILENCE_MS.contains(&final_silence_ms) {
            return Err(configuration_error(
                "final silence threshold is outside the supported range",
            ));
        }

        Ok(Self {
            executable: executable.to_path_buf(),
            model_path: model_path.to_path_buf(),
            device,
            asr_backend: SidecarAsrBackend::default(),
            language: None,
            speech_start_ms,
            final_silence_ms,
            max_payload_bytes: MAX_CONTROL_PAYLOAD_BYTES,
            max_stderr_bytes: DEFAULT_MAX_STDERR_BYTES,
            turn_audio: None,
        })
    }

    /// Runs the session at protocol version 2 and delivers each finished
    /// turn's audio to `turn_audio`.
    #[must_use]
    pub fn with_turn_audio(mut self, turn_audio: SidecarTurnAudio) -> Self {
        self.turn_audio = Some(turn_audio);
        self
    }

    pub const fn with_asr_backend(mut self, asr_backend: SidecarAsrBackend) -> Self {
        self.asr_backend = asr_backend;
        self
    }

    pub const fn asr_backend(&self) -> SidecarAsrBackend {
        self.asr_backend
    }

    pub fn with_language(mut self, language: impl AsRef<str>) -> Result<Self, AdapterError> {
        let language = language.as_ref();
        let valid = !language.is_empty()
            && language.len() <= 8
            && language.bytes().all(|byte| byte.is_ascii_lowercase());
        if !valid {
            return Err(configuration_error(
                "ASR language must be a lowercase ISO language code",
            ));
        }
        self.language = Some(language.to_owned());
        Ok(self)
    }

    pub fn language(&self) -> Option<&str> {
        self.language.as_deref()
    }

    pub fn with_max_payload_bytes(
        mut self,
        max_payload_bytes: usize,
    ) -> Result<Self, AdapterError> {
        if max_payload_bytes == 0 {
            return Err(configuration_error("payload byte limit must be non-zero"));
        }
        if max_payload_bytes > MAX_CONTROL_PAYLOAD_BYTES {
            return Err(configuration_error(
                "payload byte limit exceeded the protocol maximum",
            ));
        }
        self.max_payload_bytes = max_payload_bytes;
        Ok(self)
    }

    pub fn with_max_stderr_bytes(mut self, max_stderr_bytes: usize) -> Result<Self, AdapterError> {
        if max_stderr_bytes == 0 {
            return Err(configuration_error("stderr byte limit must be non-zero"));
        }
        self.max_stderr_bytes = max_stderr_bytes;
        Ok(self)
    }

    pub fn executable(&self) -> &Path {
        &self.executable
    }

    pub fn model_path(&self) -> &Path {
        &self.model_path
    }

    pub const fn device(&self) -> &SystemDevice {
        &self.device
    }

    pub const fn speech_start_ms(&self) -> u64 {
        self.speech_start_ms
    }

    pub const fn final_silence_ms(&self) -> u64 {
        self.final_silence_ms
    }

    pub const fn max_payload_bytes(&self) -> usize {
        self.max_payload_bytes
    }

    pub const fn max_stderr_bytes(&self) -> usize {
        self.max_stderr_bytes
    }
}

/// A session collecting turn audio runs at version 2; any other at version 1.
const fn session_version(turn_audio: Option<&SidecarTurnAudio>) -> u16 {
    if turn_audio.is_some() {
        TURN_AUDIO_PROTOCOL_VERSION
    } else {
        PROTOCOL_VERSION
    }
}

#[derive(Clone, Debug)]
pub struct MacOsVoiceSidecar {
    config: MacOsVoiceSidecarConfig,
}

impl MacOsVoiceSidecar {
    pub const fn new(config: MacOsVoiceSidecarConfig) -> Self {
        Self { config }
    }
}

pub type MacOsVoiceSidecarSession = VoiceIoSession;

impl VoiceIoFactory for MacOsVoiceSidecar {
    fn start<'a>(
        &'a self,
        session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, VoiceIoSession> {
        Box::pin(start_sidecar(self.config.clone(), session_id, cancellation))
    }
}

async fn start_sidecar(
    config: MacOsVoiceSidecarConfig,
    session_id: SessionId,
    cancellation: CancellationToken,
) -> Result<VoiceIoSession, AdapterError> {
    if cancellation.is_cancelled() {
        return Err(AdapterError::new("voice sidecar session cancelled"));
    }

    let SpawnedProcess {
        mut child,
        stdin,
        stdout,
        stderr,
        media,
    } = spawn_process(&config).await?;
    let version = session_version(config.turn_audio.as_ref());
    let shared = Arc::new(SessionShared::new(session_id));
    let media_budget = Arc::new(MediaBudget::new());
    let frame_capacity = Arc::new(Semaphore::new(MEDIA_QUEUE_CAPACITY));
    let (control_sender, control_receiver) = mpsc::channel(CONTROL_QUEUE_CAPACITY);
    let (media_sender, media_receiver) = mpsc::channel(MEDIA_QUEUE_CAPACITY);
    let (input_sender, input_receiver) = mpsc::channel(INPUT_QUEUE_CAPACITY);
    let (reliable_input_sender, reliable_input_receiver) =
        mpsc::channel(RELIABLE_INPUT_QUEUE_CAPACITY);
    let (nonterminal_input_sender, nonterminal_input_receiver) =
        mpsc::channel(NONTERMINAL_INPUT_QUEUE_CAPACITY);
    let (supervisor_sender, mut supervisor_receiver) = mpsc::unbounded_channel();
    let io_cancellation = CancellationToken::new();
    let media_cancellation = CancellationToken::new();
    let input_publisher = InputPublisher {
        reliable: reliable_input_sender,
        nonterminal: nonterminal_input_sender,
        supervisor: supervisor_sender.clone(),
    };

    let tasks = ProcessTasks {
        control: tokio::spawn(run_control_writer(
            stdin,
            version,
            control_receiver,
            io_cancellation.clone(),
            supervisor_sender.clone(),
        )),
        media: Some(tokio::spawn(run_media_writer(
            media,
            media_receiver,
            Arc::clone(&shared),
            media_cancellation.clone(),
            io_cancellation.clone(),
            supervisor_sender.clone(),
        ))),
        stdout: tokio::spawn(run_stdout_reader(
            stdout,
            config.max_payload_bytes(),
            config.turn_audio.clone(),
            session_id,
            Arc::clone(&shared),
            input_publisher.clone(),
            io_cancellation.clone(),
            supervisor_sender.clone(),
        )),
        input: tokio::spawn(run_input_dispatcher(
            reliable_input_receiver,
            nonterminal_input_receiver,
            input_sender,
            io_cancellation.clone(),
            supervisor_sender.clone(),
        )),
        stderr: tokio::spawn(run_stderr_reader(
            stderr,
            config.max_stderr_bytes(),
            supervisor_sender,
        )),
    };

    let start_session = SidecarFrame::control(SidecarControl::StartSession {
        session_id,
        speech_start_ms: config.speech_start_ms(),
        final_silence_ms: config.final_silence_ms(),
    });
    if send_control(
        &control_sender,
        start_session,
        &cancellation,
        &io_cancellation,
    )
    .await
    .is_err()
    {
        let error = AdapterError::new("failed to start voice sidecar session");
        let cleanup = cleanup_process(
            &mut child,
            false,
            tasks,
            &shared,
            &media_cancellation,
            &io_cancellation,
            error.clone(),
        )
        .await;
        return Err(cleanup.err().unwrap_or(error));
    }

    let startup = tokio::time::timeout(
        STARTUP_TIMEOUT,
        wait_for_ready(&mut child, &mut supervisor_receiver, cancellation.clone()),
    )
    .await;
    let (startup_error, child_reaped) = match startup {
        Ok(StartupOutcome::Ready) => {
            let input = Arc::new(MacOsVoiceInput {
                session_id,
                control_sender: control_sender.clone(),
                shared: Arc::clone(&shared),
                receiver: AsyncMutex::new(Some(input_receiver)),
                session_cancellation: cancellation.clone(),
                io_cancellation: io_cancellation.clone(),
            });
            let capture = Arc::new(MacOsVoiceCaptureControl {
                session_id,
                control_sender: control_sender.clone(),
                shared: Arc::clone(&shared),
                session_cancellation: cancellation.clone(),
                io_cancellation: io_cancellation.clone(),
            });
            let output = Arc::new(MacOsContinuousAudioOutput {
                session_id,
                version,
                control_sender: control_sender.clone(),
                media_sender,
                shared: Arc::clone(&shared),
                media_budget,
                frame_capacity,
                session_cancellation: cancellation.clone(),
            });
            let completion = tokio::spawn(
                ProcessSupervisor {
                    child,
                    tasks,
                    events: supervisor_receiver,
                    control_sender,
                    input_publisher,
                    shared: Arc::clone(&shared),
                    session_cancellation: cancellation,
                    media_cancellation,
                    io_cancellation,
                }
                .run(),
            );
            return Ok(VoiceIoSession {
                input,
                capture,
                output,
                completion,
            });
        }
        Ok(StartupOutcome::Failed(error)) => (error, false),
        Ok(StartupOutcome::Exited(reason)) => (
            reason.unwrap_or_else(|| {
                AdapterError::new("voice sidecar process exited before readiness")
            }),
            true,
        ),
        Ok(StartupOutcome::WaitFailed) => (
            AdapterError::new("failed to wait for voice sidecar readiness"),
            false,
        ),
        Ok(StartupOutcome::Cancelled) => {
            (AdapterError::new("voice sidecar session cancelled"), false)
        }
        Err(_) => (AdapterError::new("voice sidecar startup timed out"), false),
    };

    let cleanup = cleanup_process(
        &mut child,
        child_reaped,
        tasks,
        &shared,
        &media_cancellation,
        &io_cancellation,
        startup_error.clone(),
    )
    .await;
    Err(cleanup.err().unwrap_or(startup_error))
}

struct SpawnedProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    stderr: ChildStderr,
    media: UnixStream,
}

async fn spawn_process(config: &MacOsVoiceSidecarConfig) -> Result<SpawnedProcess, AdapterError> {
    let (parent_media, child_media) = std::os::unix::net::UnixStream::pair()
        .map_err(|_| AdapterError::new("failed to create voice sidecar media socket"))?;
    parent_media
        .set_nonblocking(true)
        .map_err(|_| AdapterError::new("failed to configure voice sidecar media socket"))?;
    let media = UnixStream::from_std(parent_media)
        .map_err(|_| AdapterError::new("failed to open voice sidecar media output"))?;

    let mut command = sidecar_command(config);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
        .as_std_mut()
        .fd_mappings(vec![FdMapping {
            parent_fd: child_media.into(),
            child_fd: 3,
        }])
        .map_err(|_| AdapterError::new("failed to map voice sidecar media descriptor"))?;

    let mut child = command
        .spawn()
        .map_err(|_| AdapterError::new("failed to spawn voice sidecar process"))?;
    let Some(stdin) = child.stdin.take() else {
        reap_failed_setup(&mut child).await;
        return Err(AdapterError::new(
            "failed to open voice sidecar control input",
        ));
    };
    let Some(stdout) = child.stdout.take() else {
        reap_failed_setup(&mut child).await;
        return Err(AdapterError::new(
            "failed to open voice sidecar event output",
        ));
    };
    let Some(stderr) = child.stderr.take() else {
        reap_failed_setup(&mut child).await;
        return Err(AdapterError::new(
            "failed to open voice sidecar error output",
        ));
    };
    Ok(SpawnedProcess {
        child,
        stdin,
        stdout,
        stderr,
        media,
    })
}

fn sidecar_command(config: &MacOsVoiceSidecarConfig) -> Command {
    let mut command = Command::new(config.executable());
    command
        .arg("--model-path")
        .arg(config.model_path())
        .arg("--device")
        .arg("system-default")
        .arg("--download")
        .arg("false");
    if config.asr_backend() == SidecarAsrBackend::Sensevoice {
        command.arg("--asr-backend").arg("sensevoice");
    }
    if let Some(language) = config.language() {
        command.arg("--language").arg(language);
    }
    command
}

async fn reap_failed_setup(child: &mut Child) {
    let _ = child.start_kill();
    let _ = child.wait().await;
}

struct MacOsVoiceInput {
    session_id: SessionId,
    control_sender: mpsc::Sender<SidecarFrame>,
    shared: Arc<SessionShared>,
    receiver: AsyncMutex<Option<mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>>>,
    session_cancellation: CancellationToken,
    io_cancellation: CancellationToken,
}

struct MacOsVoiceCaptureControl {
    session_id: SessionId,
    control_sender: mpsc::Sender<SidecarFrame>,
    shared: Arc<SessionShared>,
    session_cancellation: CancellationToken,
    io_cancellation: CancellationToken,
}

impl VoiceInput for MacOsVoiceInput {
    fn start<'a>(
        &'a self,
        session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>> {
        Box::pin(async move {
            if session_id != self.session_id {
                return Err(AdapterError::new("voice sidecar session identity mismatch"));
            }
            if cancellation.is_cancelled() || self.session_cancellation.is_cancelled() {
                return Err(AdapterError::new("voice sidecar input cancelled"));
            }

            let mut receiver = self.receiver.lock().await;
            if receiver.is_none() {
                return Err(AdapterError::new("voice sidecar input already started"));
            }
            let (operation_id, completion) =
                self.shared.register_capture(CaptureOperationKind::Start)?;
            let mut operation = CaptureOperationGuard::new(Arc::clone(&self.shared), operation_id);
            let sent = send_control(
                &self.control_sender,
                SidecarFrame::control(SidecarControl::StartCapture {
                    session_id,
                    operation_id,
                }),
                &cancellation,
                &self.io_cancellation,
            )
            .await;
            if sent.is_err() {
                if cancellation.is_cancelled() {
                    self.session_cancellation.cancel();
                }
                return Err(AdapterError::new("failed to start voice sidecar capture"));
            }
            let result = wait_for_capture_acknowledgement(
                completion,
                &cancellation,
                &self.session_cancellation,
                "voice sidecar capture start",
            )
            .await;
            if result.is_err() && cancellation.is_cancelled() {
                self.session_cancellation.cancel();
            }
            if result.is_ok() {
                operation.disarm();
            }
            result?;
            let receiver = receiver
                .take()
                .ok_or_else(|| AdapterError::new("voice sidecar input already started"))?;
            let session_cancellation = self.session_cancellation.clone();
            let io_cancellation = self.io_cancellation.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = cancellation.cancelled() => session_cancellation.cancel(),
                    _ = session_cancellation.cancelled() => {},
                    _ = io_cancellation.cancelled() => {}
                }
            });
            Ok(receiver)
        })
    }
}

impl VoiceCaptureControl for MacOsVoiceCaptureControl {
    fn pause<'a>(
        &'a self,
        session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, ()> {
        Box::pin(self.control(session_id, CaptureOperationKind::Pause, cancellation))
    }

    fn resume<'a>(
        &'a self,
        session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, ()> {
        Box::pin(self.control(session_id, CaptureOperationKind::Resume, cancellation))
    }
}

impl MacOsVoiceCaptureControl {
    async fn control(
        &self,
        session_id: SessionId,
        kind: CaptureOperationKind,
        cancellation: CancellationToken,
    ) -> Result<(), AdapterError> {
        if session_id != self.session_id {
            return Err(AdapterError::new("voice sidecar session identity mismatch"));
        }
        if cancellation.is_cancelled() || self.session_cancellation.is_cancelled() {
            return Err(AdapterError::new("voice sidecar capture control cancelled"));
        }
        let (operation_id, completion) = self.shared.register_capture(kind)?;
        let mut operation = CaptureOperationGuard::new(Arc::clone(&self.shared), operation_id);
        let control = match kind {
            CaptureOperationKind::Start => unreachable!("capture start is owned by voice input"),
            CaptureOperationKind::Pause => SidecarControl::PauseCapture {
                session_id,
                operation_id,
            },
            CaptureOperationKind::Resume => SidecarControl::ResumeCapture {
                session_id,
                operation_id,
            },
        };
        send_control(
            &self.control_sender,
            SidecarFrame::control(control),
            &cancellation,
            &self.io_cancellation,
        )
        .await
        .map_err(|_| AdapterError::new("failed to send voice sidecar capture control"))?;
        let result = wait_for_capture_acknowledgement(
            completion,
            &cancellation,
            &self.session_cancellation,
            "voice sidecar capture control",
        )
        .await;
        if result.is_ok() {
            operation.disarm();
        }
        result
    }
}

async fn wait_for_capture_acknowledgement(
    completion: oneshot::Receiver<Result<(), AdapterError>>,
    cancellation: &CancellationToken,
    session_cancellation: &CancellationToken,
    operation: &'static str,
) -> Result<(), AdapterError> {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => {
            Err(AdapterError::new(format!("{operation} cancelled")))
        }
        _ = session_cancellation.cancelled() => {
            Err(AdapterError::new("voice sidecar session cancelled"))
        }
        result = completion => result.unwrap_or_else(|_| {
            Err(AdapterError::new(format!("{operation} acknowledgement closed")))
        })
    }
}

struct MacOsContinuousAudioOutput {
    session_id: SessionId,
    version: u16,
    control_sender: mpsc::Sender<SidecarFrame>,
    media_sender: mpsc::Sender<MediaWrite>,
    shared: Arc<SessionShared>,
    media_budget: Arc<MediaBudget>,
    frame_capacity: Arc<Semaphore>,
    session_cancellation: CancellationToken,
}

impl ContinuousAudioOutput for MacOsContinuousAudioOutput {
    fn enqueue<'a>(
        &'a self,
        frame: AudioFrame,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, PlaybackReceipt> {
        Box::pin(async move {
            if cancellation.is_cancelled() {
                return Err(AdapterError::new("voice sidecar media enqueue cancelled"));
            }
            self.shared.validate_enqueue(frame.generation_id())?;
            let identity = MediaIdentity::from(&frame);
            let encoded = encode_frame(
                &SidecarFrame::audio(self.session_id, frame.clone()).at_version(self.version),
            )
            .map_err(|_| AdapterError::new("failed to encode voice sidecar media frame"))?;
            let duration_nanos = frame_duration_nanos(&frame)?;
            let frame_permit = tokio::select! {
                biased;
                _ = cancellation.cancelled() => {
                    return Err(AdapterError::new("voice sidecar media enqueue cancelled"));
                }
                _ = self.session_cancellation.cancelled() => {
                    return Err(AdapterError::new("voice sidecar session cancelled"));
                }
                permit = Arc::clone(&self.frame_capacity).acquire_owned() => {
                    permit.map_err(|_| AdapterError::new("voice sidecar media queue closed"))?
                }
            };
            let reservation = self
                .media_budget
                .reserve(
                    duration_nanos,
                    frame_permit,
                    &cancellation,
                    &self.session_cancellation,
                )
                .await?;
            let (completion_sender, completion_receiver) = oneshot::channel();
            let operation_id =
                self.shared
                    .register_media(identity, completion_sender, reservation)?;
            let mut operation = MediaOperationGuard::new(Arc::clone(&self.shared), operation_id);
            let write = MediaWrite {
                operation_id,
                bytes: encoded,
            };

            let sent = tokio::select! {
                biased;
                _ = cancellation.cancelled() => false,
                _ = self.session_cancellation.cancelled() => false,
                result = self.media_sender.send(write) => result.is_ok(),
            };
            if !sent {
                return if cancellation.is_cancelled() {
                    Err(AdapterError::new("voice sidecar media enqueue cancelled"))
                } else if self.session_cancellation.is_cancelled() {
                    Err(AdapterError::new("voice sidecar session cancelled"))
                } else {
                    Err(AdapterError::new("voice sidecar media queue closed"))
                };
            }

            let result = tokio::select! {
                biased;
                _ = cancellation.cancelled() => {
                    Err(AdapterError::new("voice sidecar media enqueue cancelled"))
                }
                _ = self.session_cancellation.cancelled() => {
                    Err(AdapterError::new("voice sidecar session cancelled"))
                }
                result = completion_receiver => {
                    result.unwrap_or_else(|_| {
                        Err(AdapterError::new("voice sidecar media acknowledgement closed"))
                    })
                }
            };
            if result.is_ok() {
                operation.disarm();
            }
            result
        })
    }

    fn flush<'a>(
        &'a self,
        session_id: SessionId,
        generation_id: GenerationId,
    ) -> AdapterFuture<'a, PlaybackReceipt> {
        Box::pin(async move {
            if session_id != self.session_id {
                return Err(AdapterError::new("voice sidecar session identity mismatch"));
            }
            if self.session_cancellation.is_cancelled() {
                return Err(AdapterError::new("voice sidecar session cancelled"));
            }
            let (operation_id, completion_receiver) = self.shared.register_flush(generation_id)?;
            let mut operation = FlushOperationGuard::new(Arc::clone(&self.shared), operation_id);
            let frame = SidecarFrame::control(SidecarControl::FlushGeneration {
                session_id,
                generation_id,
                operation_id,
            });
            if self.control_sender.send(frame).await.is_err() {
                return Err(AdapterError::new("voice sidecar control queue closed"));
            }
            let result = tokio::select! {
                biased;
                _ = self.session_cancellation.cancelled() => {
                    Err(AdapterError::new("voice sidecar session cancelled"))
                }
                result = completion_receiver => {
                    result.unwrap_or_else(|_| {
                        Err(AdapterError::new("voice sidecar flush acknowledgement closed"))
                    })
                }
            };
            if result.is_ok() {
                operation.disarm();
            }
            result
        })
    }
}

struct ProcessTasks {
    control: JoinHandle<()>,
    media: Option<JoinHandle<()>>,
    stdout: JoinHandle<()>,
    input: JoinHandle<()>,
    stderr: JoinHandle<std::io::Result<Vec<u8>>>,
}

impl ProcessTasks {
    async fn close_media(&mut self) {
        if let Some(task) = self.media.take() {
            finish_task(task).await;
        }
    }
}

enum StartupOutcome {
    Ready,
    Failed(AdapterError),
    /// With the reason the sidecar gave, if it gave one.
    Exited(Option<AdapterError>),
    WaitFailed,
    Cancelled,
}

/// Why the sidecar left, in its own words. It reports a failure and exits at once, so the exit can
/// be noticed while the report is still on its way through the reader.
async fn last_words(events: &mut mpsc::UnboundedReceiver<SupervisorEvent>) -> Option<AdapterError> {
    tokio::time::timeout(LAST_WORDS_TIMEOUT, async {
        loop {
            match events.recv().await {
                Some(SupervisorEvent::Fatal(error)) => return Some(error),
                Some(SupervisorEvent::Eof) | None => return None,
                Some(SupervisorEvent::Ready | SupervisorEvent::ShutdownComplete) => {}
            }
        }
    })
    .await
    .ok()
    .flatten()
}

async fn wait_for_ready(
    child: &mut Child,
    supervisor_receiver: &mut mpsc::UnboundedReceiver<SupervisorEvent>,
    cancellation: CancellationToken,
) -> StartupOutcome {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => StartupOutcome::Cancelled,
        event = supervisor_receiver.recv() => match event {
            Some(SupervisorEvent::Ready) => StartupOutcome::Ready,
            Some(SupervisorEvent::Fatal(error)) => StartupOutcome::Failed(error),
            Some(SupervisorEvent::Eof) | Some(SupervisorEvent::ShutdownComplete) | None => {
                StartupOutcome::Failed(AdapterError::new(
                    "voice sidecar event stream ended before readiness",
                ))
            }
        },
        result = child.wait() => match result {
            Ok(_) => StartupOutcome::Exited(last_words(supervisor_receiver).await),
            Err(_) => StartupOutcome::WaitFailed,
        },
    }
}

struct ProcessSupervisor {
    child: Child,
    tasks: ProcessTasks,
    events: mpsc::UnboundedReceiver<SupervisorEvent>,
    control_sender: mpsc::Sender<SidecarFrame>,
    input_publisher: InputPublisher,
    shared: Arc<SessionShared>,
    session_cancellation: CancellationToken,
    media_cancellation: CancellationToken,
    io_cancellation: CancellationToken,
}

async fn wait_for_supervision_outcome(
    child: &mut Child,
    events: &mut mpsc::UnboundedReceiver<SupervisorEvent>,
    session_cancellation: &CancellationToken,
) -> (AdapterError, bool, bool) {
    tokio::select! {
        biased;
        event = events.recv() => {
            let error = match event {
                Some(SupervisorEvent::Fatal(error)) => error,
                Some(SupervisorEvent::Eof) | None => {
                    AdapterError::new("voice sidecar event stream ended unexpectedly")
                }
                Some(SupervisorEvent::Ready) | Some(SupervisorEvent::ShutdownComplete) => {
                    AdapterError::new("voice sidecar lifecycle event was out of order")
                }
            };
            (error, false, false)
        }
        result = child.wait() => {
            match result {
                Ok(_) => (
                    last_words(events).await.unwrap_or_else(|| {
                        AdapterError::new("voice sidecar process exited unexpectedly")
                    }),
                    true,
                    false,
                ),
                Err(_) => (
                    AdapterError::new("failed to wait for voice sidecar process"),
                    false,
                    false,
                ),
            }
        }
        _ = session_cancellation.cancelled() => {
            (
                AdapterError::new("voice sidecar session cancelled"),
                false,
                true,
            )
        }
    }
}

impl ProcessSupervisor {
    async fn run(mut self) -> Result<(), AdapterError> {
        let (mut outcome, mut child_reaped, mut shutdown_requested) = wait_for_supervision_outcome(
            &mut self.child,
            &mut self.events,
            &self.session_cancellation,
        )
        .await;

        if shutdown_requested && !child_reaped {
            self.media_cancellation.cancel();
            self.tasks.close_media().await;
            match graceful_shutdown(
                &mut self.child,
                &mut self.events,
                &self.control_sender,
                &self.shared,
            )
            .await
            {
                Ok(reaped) => child_reaped = reaped,
                Err(error) => {
                    outcome = error;
                    shutdown_requested = false;
                }
            }
        } else {
            self.input_publisher.publish_reliable(Err(outcome.clone()));
        }

        let cleanup = cleanup_process(
            &mut self.child,
            child_reaped,
            self.tasks,
            &self.shared,
            &self.media_cancellation,
            &self.io_cancellation,
            outcome.clone(),
        )
        .await;
        complete_supervision(cleanup, outcome, shutdown_requested)
    }
}

fn complete_supervision(
    cleanup: Result<(), AdapterError>,
    outcome: AdapterError,
    shutdown_requested: bool,
) -> Result<(), AdapterError> {
    if shutdown_requested {
        cleanup
    } else {
        let _ = cleanup;
        Err(outcome)
    }
}

async fn graceful_shutdown(
    child: &mut Child,
    supervisor_receiver: &mut mpsc::UnboundedReceiver<SupervisorEvent>,
    control_sender: &mpsc::Sender<SidecarFrame>,
    shared: &Arc<SessionShared>,
) -> Result<bool, AdapterError> {
    let graceful = tokio::time::timeout(GRACEFUL_SHUTDOWN_TIMEOUT, async {
        let mut _flush_operation = None;
        let mut _flush_completion = None;
        if let Some(generation_id) = shared.active_generation() {
            if let Ok((operation_id, completion)) = shared.register_flush(generation_id) {
                _flush_operation = Some(FlushOperationGuard::new(Arc::clone(shared), operation_id));
                _flush_completion = Some(completion);
                control_sender
                    .send(SidecarFrame::control(SidecarControl::FlushGeneration {
                        session_id: shared.session_id,
                        generation_id,
                        operation_id,
                    }))
                    .await
                    .map_err(|_| AdapterError::new("failed to request voice sidecar flush"))?;
            }
        }
        control_sender
            .send(SidecarFrame::control(SidecarControl::Shutdown {
                session_id: shared.session_id,
            }))
            .await
            .map_err(|_| AdapterError::new("failed to request voice sidecar shutdown"))?;

        let mut shutdown_complete = false;
        loop {
            tokio::select! {
                biased;
                status = child.wait() => return match status {
                    Ok(status) if status.success() => Ok(true),
                    Ok(_) => Err(AdapterError::new(
                        "voice sidecar process exited unsuccessfully during shutdown",
                    )),
                    Err(_) => Err(AdapterError::new(
                        "failed to wait for voice sidecar process during shutdown",
                    )),
                },
                event = supervisor_receiver.recv() => match event {
                    Some(SupervisorEvent::ShutdownComplete) => shutdown_complete = true,
                    Some(SupervisorEvent::Ready) => return Err(AdapterError::new(
                        "voice sidecar lifecycle event was out of order during shutdown",
                    )),
                    Some(SupervisorEvent::Fatal(error)) => return Err(error),
                    Some(SupervisorEvent::Eof) | None => {
                        if shutdown_complete {
                            continue;
                        }
                        return Err(AdapterError::new(
                            "voice sidecar event stream ended during shutdown",
                        ));
                    }
                }
            }
        }
    })
    .await;
    match graceful {
        Ok(result) => result,
        Err(_) => Ok(false),
    }
}

async fn cleanup_process(
    child: &mut Child,
    child_reaped: bool,
    mut tasks: ProcessTasks,
    shared: &Arc<SessionShared>,
    media_cancellation: &CancellationToken,
    io_cancellation: &CancellationToken,
    failure: AdapterError,
) -> Result<(), AdapterError> {
    shared.fail(failure);
    media_cancellation.cancel();
    io_cancellation.cancel();
    tasks.close_media().await;

    let child_cleanup = if child_reaped {
        Ok(())
    } else {
        let _ = child.start_kill();
        child
            .wait()
            .await
            .map(|_| ())
            .map_err(|_| AdapterError::new("failed to reap voice sidecar process"))
    };

    finish_task(tasks.control).await;
    finish_task(tasks.stdout).await;
    finish_task(tasks.input).await;
    let stderr_cleanup = finish_stderr_task(tasks.stderr).await;
    child_cleanup.and(stderr_cleanup)
}

async fn finish_task(mut task: JoinHandle<()>) {
    if tokio::time::timeout(TASK_CLEANUP_TIMEOUT, &mut task)
        .await
        .is_err()
    {
        task.abort();
        let _ = task.await;
    }
}

async fn finish_stderr_task(
    mut task: JoinHandle<std::io::Result<Vec<u8>>>,
) -> Result<(), AdapterError> {
    let result = match tokio::time::timeout(TASK_CLEANUP_TIMEOUT, &mut task).await {
        Ok(result) => result,
        Err(_) => {
            task.abort();
            match task.await {
                Err(error) if error.is_cancelled() => return Ok(()),
                result => result,
            }
        }
    };
    result
        .map_err(|_| AdapterError::new("failed to finish voice sidecar stderr capture"))?
        .map_err(|_| AdapterError::new("failed to read voice sidecar stderr"))
        .map(|_| ())
}

async fn send_control(
    sender: &mpsc::Sender<SidecarFrame>,
    frame: SidecarFrame,
    cancellation: &CancellationToken,
    io_cancellation: &CancellationToken,
) -> Result<(), ()> {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err(()),
        _ = io_cancellation.cancelled() => Err(()),
        result = sender.send(frame) => result.map_err(|_| ()),
    }
}

type InputDelivery = Result<VoiceInputEvent, AdapterError>;

#[derive(Clone)]
struct InputPublisher {
    reliable: mpsc::Sender<InputDelivery>,
    nonterminal: mpsc::Sender<InputDelivery>,
    supervisor: mpsc::UnboundedSender<SupervisorEvent>,
}

impl InputPublisher {
    fn publish_reliable(&self, event: InputDelivery) -> bool {
        match self.reliable.try_send(event) {
            Ok(()) => true,
            Err(_) => {
                send_fatal(
                    &self.supervisor,
                    "voice sidecar reliable input delivery overflowed",
                );
                false
            }
        }
    }

    fn publish_nonterminal(&self, event: InputDelivery) {
        let _ = self.nonterminal.try_send(event);
    }
}

async fn run_input_dispatcher(
    mut reliable: mpsc::Receiver<InputDelivery>,
    mut nonterminal: mpsc::Receiver<InputDelivery>,
    output: mpsc::Sender<InputDelivery>,
    cancellation: CancellationToken,
    supervisor_sender: mpsc::UnboundedSender<SupervisorEvent>,
) {
    let mut reliable_open = true;
    let mut nonterminal_open = true;
    while reliable_open || nonterminal_open {
        let event = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return,
            event = reliable.recv(), if reliable_open => match event {
                Some(event) => event,
                None => {
                    reliable_open = false;
                    continue;
                }
            },
            event = nonterminal.recv(), if nonterminal_open => match event {
                Some(event) => event,
                None => {
                    nonterminal_open = false;
                    continue;
                }
            },
        };
        let sent = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return,
            result = output.send(event) => result,
        };
        if sent.is_err() {
            send_fatal(&supervisor_sender, "voice sidecar input consumer closed");
            return;
        }
    }
}

async fn run_control_writer(
    mut stdin: ChildStdin,
    version: u16,
    mut receiver: mpsc::Receiver<SidecarFrame>,
    cancellation: CancellationToken,
    supervisor_sender: mpsc::UnboundedSender<SupervisorEvent>,
) {
    loop {
        let frame = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return,
            frame = receiver.recv() => match frame {
                Some(frame) => frame,
                None => return,
            }
        };
        let bytes = match encode_frame(&frame.at_version(version)) {
            Ok(bytes) => bytes,
            Err(_) => {
                send_fatal(
                    &supervisor_sender,
                    "failed to encode voice sidecar control frame",
                );
                return;
            }
        };
        let write = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return,
            result = stdin.write_all(&bytes) => result,
        };
        if write.is_err() {
            send_fatal(&supervisor_sender, "failed to write voice sidecar control");
            return;
        }
    }
}

async fn run_media_writer(
    mut media: UnixStream,
    mut receiver: mpsc::Receiver<MediaWrite>,
    shared: Arc<SessionShared>,
    media_cancellation: CancellationToken,
    io_cancellation: CancellationToken,
    supervisor_sender: mpsc::UnboundedSender<SupervisorEvent>,
) {
    loop {
        let write = tokio::select! {
            biased;
            _ = media_cancellation.cancelled() => return,
            _ = io_cancellation.cancelled() => return,
            write = receiver.recv() => match write {
                Some(write) => write,
                None => return,
            }
        };
        if !shared.begin_media_write(write.operation_id) {
            continue;
        }
        let result = tokio::select! {
            biased;
            _ = media_cancellation.cancelled() => return,
            _ = io_cancellation.cancelled() => return,
            result = media.write_all(&write.bytes) => result,
        };
        if result.is_err() {
            send_fatal(&supervisor_sender, "failed to write voice sidecar media");
            return;
        }
        if let Err(error) = shared.finish_media_write(write.operation_id) {
            let _ = supervisor_sender.send(SupervisorEvent::Fatal(error));
            return;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_stdout_reader<R>(
    mut stdout: R,
    max_payload_bytes: usize,
    turn_audio: Option<SidecarTurnAudio>,
    session_id: SessionId,
    shared: Arc<SessionShared>,
    input_publisher: InputPublisher,
    cancellation: CancellationToken,
    supervisor_sender: mpsc::UnboundedSender<SupervisorEvent>,
) where
    R: AsyncRead + Unpin,
{
    let version = session_version(turn_audio.as_ref());
    // Dropped however the reader stops, which ends the session's turn audio.
    let mut collector =
        turn_audio.map(|turn_audio| TurnAudioCollector::begin(turn_audio, session_id));
    let mut ready = false;
    let mut capture_started = false;
    loop {
        let frame = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return,
            frame = read_control_frame(&mut stdout, max_payload_bytes, version) => match frame {
                Ok(Some(frame)) => frame,
                Ok(None) => {
                    let _ = supervisor_sender.send(SupervisorEvent::Eof);
                    return;
                }
                Err(error) => {
                    let _ = supervisor_sender.send(SupervisorEvent::Fatal(error));
                    return;
                }
            }
        };

        let control = match frame {
            StdoutFrame::Control(control) => control,
            StdoutFrame::TurnAudio(frame) => {
                if frame.session_id != session_id {
                    send_fatal(
                        &supervisor_sender,
                        "voice sidecar session identity mismatch",
                    );
                    return;
                }
                if !ready {
                    send_fatal(
                        &supervisor_sender,
                        "voice sidecar event arrived before readiness",
                    );
                    return;
                }
                // Only a version 2 session reads this frame, and only a
                // session with a handle runs at version 2.
                if let Some(collector) = collector.as_mut() {
                    if let Err(error) = collector.turn_audio(&frame) {
                        let _ = supervisor_sender.send(SupervisorEvent::Fatal(error));
                        return;
                    }
                }
                continue;
            }
        };

        if control_session_id(&control) != session_id {
            send_fatal(
                &supervisor_sender,
                "voice sidecar session identity mismatch",
            );
            return;
        }
        if let SidecarControl::Failure { stage, code, .. } = control {
            let error = sidecar_failure(stage, code);
            if capture_started
                && stage == RuntimeStage::SpeechRecognizer
                && code == SidecarFailureCode::RecognitionFailed
            {
                input_publisher.publish_reliable(Err(error));
                continue;
            }
            input_publisher.publish_reliable(Err(error.clone()));
            let _ = supervisor_sender.send(SupervisorEvent::Fatal(error));
            return;
        }
        if !ready {
            if matches!(control, SidecarControl::Ready { .. }) {
                ready = true;
                let _ = supervisor_sender.send(SupervisorEvent::Ready);
                continue;
            }
            send_fatal(
                &supervisor_sender,
                "voice sidecar event arrived before readiness",
            );
            return;
        }

        let input_event = match control {
            // Device labels are informational: a name this session cannot
            // publish is dropped rather than allowed to end the session.
            SidecarControl::AudioDeviceStatus {
                input_label,
                output_label,
                ..
            } => AudioDeviceStatus::new(&input_label, &output_label)
                .ok()
                .map(|status| (VoiceInputEvent::DeviceStatus(status), true)),
            SidecarControl::VoiceActivity {
                activity: VoiceActivity::CaptureDiscontinuity { at_ms },
                ..
            } => {
                if let Some(collector) = collector.as_mut() {
                    collector.end_turn();
                }
                Some((
                    VoiceInputEvent::Capture(CaptureEvent::Discontinuity { at_ms }),
                    true,
                ))
            }
            SidecarControl::VoiceActivity { activity, .. } => {
                Some((VoiceInputEvent::Activity(activity), true))
            }
            SidecarControl::TranscriptHypothesis { hypothesis, .. } => {
                let hypothesis = match collector.as_mut() {
                    Some(collector) => match collector.hypothesis(&hypothesis) {
                        Ok(renumbered) => renumbered,
                        Err(error) => {
                            let _ = supervisor_sender.send(SupervisorEvent::Fatal(error));
                            return;
                        }
                    },
                    None => hypothesis,
                };
                let engine_final = hypothesis.is_engine_final();
                Some((
                    VoiceInputEvent::Recognition(RecognitionEvent::Hypothesis(hypothesis)),
                    engine_final,
                ))
            }
            SidecarControl::PlaybackAccepted {
                turn_id,
                generation_id,
                utterance_id,
                sequence,
                ..
            } => {
                let identity = MediaIdentity {
                    turn_id,
                    generation_id,
                    utterance_id,
                    sequence,
                };
                if let Err(error) = resolve_media_ack(&shared, identity, &cancellation).await {
                    let _ = supervisor_sender.send(SupervisorEvent::Fatal(error));
                    return;
                }
                None
            }
            SidecarControl::PlaybackRendered {
                turn_id,
                generation_id,
                utterance_id,
                sequence,
                ..
            } => {
                let identity = MediaIdentity {
                    turn_id,
                    generation_id,
                    utterance_id,
                    sequence,
                };
                match shared.resolve_render(identity) {
                    Ok(true) => Some((
                        VoiceInputEvent::Playback(PlaybackReceipt::new(
                            generation_id,
                            PlaybackState::Rendered,
                        )),
                        true,
                    )),
                    Ok(false) => None,
                    Err(error) => {
                        let _ = supervisor_sender.send(SupervisorEvent::Fatal(error));
                        return;
                    }
                }
            }
            SidecarControl::PlaybackFlushed {
                generation_id,
                operation_id,
                ..
            } => {
                if let Err(error) = shared.resolve_flush(generation_id, operation_id) {
                    let _ = supervisor_sender.send(SupervisorEvent::Fatal(error));
                    return;
                }
                None
            }
            SidecarControl::CaptureStarted { operation_id, .. } => {
                if let Err(error) =
                    shared.resolve_capture(CaptureOperationKind::Start, operation_id)
                {
                    let _ = supervisor_sender.send(SupervisorEvent::Fatal(error));
                    return;
                }
                capture_started = true;
                None
            }
            SidecarControl::CapturePaused { operation_id, .. } => {
                if let Err(error) =
                    shared.resolve_capture(CaptureOperationKind::Pause, operation_id)
                {
                    let _ = supervisor_sender.send(SupervisorEvent::Fatal(error));
                    return;
                }
                None
            }
            SidecarControl::CaptureResumed { operation_id, .. } => {
                if let Err(error) =
                    shared.resolve_capture(CaptureOperationKind::Resume, operation_id)
                {
                    let _ = supervisor_sender.send(SupervisorEvent::Fatal(error));
                    return;
                }
                None
            }
            SidecarControl::ShutdownComplete { .. } => {
                let _ = supervisor_sender.send(SupervisorEvent::ShutdownComplete);
                continue;
            }
            SidecarControl::Ready { .. }
            | SidecarControl::StartSession { .. }
            | SidecarControl::StartCapture { .. }
            | SidecarControl::PauseCapture { .. }
            | SidecarControl::ResumeCapture { .. }
            | SidecarControl::FlushGeneration { .. }
            | SidecarControl::Shutdown { .. } => {
                send_fatal(
                    &supervisor_sender,
                    "voice sidecar lifecycle event was out of order",
                );
                return;
            }
            SidecarControl::Failure { .. } => unreachable!("failure handled before readiness"),
        };

        if let Some((event, reliable)) = input_event {
            let published = if reliable {
                input_publisher.publish_reliable(Ok(event))
            } else {
                input_publisher.publish_nonterminal(Ok(event));
                true
            };
            if !published {
                return;
            }
        }
    }
}

async fn resolve_media_ack(
    shared: &SessionShared,
    identity: MediaIdentity,
    cancellation: &CancellationToken,
) -> Result<(), AdapterError> {
    loop {
        match shared.resolve_media(identity)? {
            ResolveMedia::Complete => return Ok(()),
            ResolveMedia::WaitForWrite(written) => {
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => return Ok(()),
                    () = written.notified() => {}
                }
            }
        }
    }
}

/// A version 2 session's turn audio. The sidecar restarts segment ids at 1 on
/// every turn; this gives each hypothesis and turn audio frame a session-unique
/// id (the sidecar's id plus the highest id the earlier turns used) and tells
/// the handle about each turn's audio and end, and reports each arrival to the
/// handle's observer, if it has one. Dropping it ends the session.
struct TurnAudioCollector {
    turn_audio: SidecarTurnAudio,
    run: TurnAudioRun,
    observer: Option<Arc<dyn TurnAudioArrivalObserver>>,
    /// When this reader began; arrivals are reported from here.
    started: Instant,
    /// The highest session-unique id used by the turns before this one.
    earlier: u64,
    /// The highest sidecar id this turn used, partial or final; zero if none.
    used: u64,
    /// The highest sidecar id final in this turn.
    final_through: Option<u64>,
}

impl TurnAudioCollector {
    fn begin(turn_audio: SidecarTurnAudio, session_id: SessionId) -> Self {
        let run = turn_audio.begin(session_id);
        let observer = turn_audio.observer();
        let started = Instant::now();
        if let Some(observer) = &observer {
            observer.session_began();
        }
        Self {
            turn_audio,
            run,
            observer,
            started,
            earlier: 0,
            used: 0,
            final_through: None,
        }
    }

    /// A hypothesis at or below an id already final in this turn starts the
    /// next turn.
    fn hypothesis(
        &mut self,
        hypothesis: &RecognitionHypothesis,
    ) -> Result<RecognitionHypothesis, AdapterError> {
        let segment_id = hypothesis.segment_id();
        if self
            .final_through
            .is_some_and(|final_through| segment_id <= final_through)
        {
            self.end_turn();
        }
        let unique = self.unique(segment_id)?;
        self.report(if hypothesis.is_engine_final() {
            TurnAudioArrival::Final { segment_id: unique }
        } else {
            TurnAudioArrival::Hypothesis { segment_id: unique }
        });
        Ok(if hypothesis.is_engine_final() {
            self.final_through = Some(self.final_through.unwrap_or(0).max(segment_id));
            RecognitionHypothesis::engine_final(unique, hypothesis.text())
        } else {
            RecognitionHypothesis::partial(unique, hypothesis.text())
        })
    }

    /// A turn audio frame carries its turn's audio and ends the turn. Audio
    /// that does not name the turn's latest final is never offered, so no
    /// request can receive another turn's audio whatever order the frames
    /// arrive in. Every frame is reported, offered or not.
    fn turn_audio(&mut self, frame: &SidecarTurnAudioFrame) -> Result<(), AdapterError> {
        let unique = self.unique(frame.segment_id)?;
        self.report(TurnAudioArrival::TurnAudio {
            segment_id: unique,
            final_segments: frame.final_segments,
            samples: u32::try_from(frame.samples.len()).unwrap_or(u32::MAX),
            speech_ms: turn_audio_speech_ms(frame),
            playback_overlap: frame.playback_overlap,
        });
        if self.final_through == Some(frame.segment_id) {
            self.turn_audio
                .offer(self.run, unique, captured_turn_audio(frame));
        }
        self.end_turn();
        Ok(())
    }

    /// Reports `arrival` unless a later reader has begun on the same handle.
    fn report(&self, arrival: TurnAudioArrival) {
        if let Some(observer) = &self.observer {
            if self.turn_audio.is_current(self.run) {
                observer.arrived(self.started.elapsed(), arrival);
            }
        }
    }

    fn end_turn(&mut self) {
        if self.used == 0 {
            return;
        }
        // `unique` already proved this sum fits.
        self.earlier += self.used;
        self.used = 0;
        self.final_through = None;
        self.turn_audio.turn_ended(self.run, self.earlier);
    }

    fn unique(&mut self, segment_id: u64) -> Result<u64, AdapterError> {
        // Ids start at 1; a zero would collide with the previous turn's last id.
        let unique = (segment_id != 0)
            .then(|| self.earlier.checked_add(segment_id))
            .flatten()
            .ok_or_else(|| AdapterError::new("voice sidecar event frame was malformed"))?;
        self.used = self.used.max(segment_id);
        Ok(unique)
    }
}

impl Drop for TurnAudioCollector {
    fn drop(&mut self) {
        self.turn_audio.end(self.run);
    }
}

/// The sidecar's turn audio opens with a 300 ms pre-roll before the person spoke and ends with
/// the 100 ms window that closed the speech; neither is speech.
const SIDECAR_NON_SPEECH_MS: u32 = 400;

/// How long the person spoke in a sidecar turn's audio.
fn turn_audio_speech_ms(frame: &SidecarTurnAudioFrame) -> u32 {
    let audio_ms = u32::try_from(frame.samples.len() * 1_000 / 16_000).unwrap_or(u32::MAX);
    audio_ms.saturating_sub(SIDECAR_NON_SPEECH_MS)
}

fn captured_turn_audio(frame: &SidecarTurnAudioFrame) -> CapturedTurnAudio {
    CapturedTurnAudio {
        samples: frame
            .samples
            .iter()
            .map(|sample| f32::from(*sample) / 32_768.0)
            .collect(),
        playback_overlap: frame.playback_overlap,
        final_segments: usize::from(frame.final_segments),
        speech_ms: turn_audio_speech_ms(frame),
    }
}

enum StdoutFrame {
    Control(SidecarControl),
    TurnAudio(SidecarTurnAudioFrame),
}

/// Reads one frame from standard output. Every frame must carry the session's
/// `version`. The declared length is checked on the header, before any
/// allocation, against the limit of the frame's kind: turn audio has its own
/// limit in a version 2 session; every other frame has the control limit.
async fn read_control_frame<R>(
    reader: &mut R,
    max_payload_bytes: usize,
    version: u16,
) -> Result<Option<StdoutFrame>, AdapterError>
where
    R: AsyncRead + Unpin,
{
    let mut header = [0_u8; 8];
    let header_bytes = read_until_eof(reader, &mut header)
        .await
        .map_err(|_| AdapterError::new("failed to read voice sidecar event"))?;
    if header_bytes == 0 {
        return Ok(None);
    }
    if header_bytes < header.len() {
        let _ = decode_frame_at_eof(&header[..header_bytes]);
        return Err(AdapterError::new("voice sidecar event frame was truncated"));
    }
    let declared = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
    let declared = usize::try_from(declared)
        .map_err(|_| AdapterError::new("voice sidecar event length overflowed"))?;
    let kind = u16::from_be_bytes([header[2], header[3]]);
    let maximum =
        if version == TURN_AUDIO_PROTOCOL_VERSION && kind == SidecarFrameKind::TurnAudio.code() {
            MAX_TURN_AUDIO_PAYLOAD_BYTES
        } else {
            max_payload_bytes.min(MAX_CONTROL_PAYLOAD_BYTES)
        };
    if declared > maximum {
        return Err(AdapterError::new(
            "voice sidecar event exceeded the configured limit",
        ));
    }
    let capacity = header
        .len()
        .checked_add(declared)
        .ok_or_else(|| AdapterError::new("voice sidecar event length overflowed"))?;
    let mut frame = Vec::with_capacity(capacity);
    frame.extend_from_slice(&header);
    frame.resize(capacity, 0);
    let payload_bytes = read_until_eof(reader, &mut frame[header.len()..])
        .await
        .map_err(|_| AdapterError::new("voice sidecar event frame was truncated"))?;
    if payload_bytes < declared {
        frame.truncate(header.len() + payload_bytes);
        let _ = decode_frame_at_eof(&frame);
        return Err(AdapterError::new("voice sidecar event frame was truncated"));
    }
    let decoded = decode_frame(&frame)
        .map_err(|_| AdapterError::new("voice sidecar event frame was malformed"))?;
    if decoded.version() != version {
        return Err(AdapterError::new("voice sidecar event frame was malformed"));
    }
    if decoded.as_audio().is_some() {
        return Err(AdapterError::new(
            "voice sidecar emitted media on standard output",
        ));
    }
    if let Some(turn_audio) = decoded.as_turn_audio() {
        return Ok(Some(StdoutFrame::TurnAudio(turn_audio.clone())));
    }
    decoded
        .as_control()
        .cloned()
        .ok_or_else(|| AdapterError::new("voice sidecar event frame was malformed"))
        .map(|control| Some(StdoutFrame::Control(control)))
}

async fn read_until_eof<R>(reader: &mut R, buffer: &mut [u8]) -> std::io::Result<usize>
where
    R: AsyncRead + Unpin,
{
    let mut filled = 0;
    while filled < buffer.len() {
        let read = reader.read(&mut buffer[filled..]).await?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}

async fn run_stderr_reader(
    stderr: ChildStderr,
    limit: usize,
    supervisor_sender: mpsc::UnboundedSender<SupervisorEvent>,
) -> std::io::Result<Vec<u8>> {
    let result = read_bounded_prefix(stderr, limit).await;
    if result.is_err() {
        send_fatal(&supervisor_sender, "failed to read voice sidecar stderr");
    }
    result
}

async fn read_bounded_prefix<R>(mut reader: R, limit: usize) -> std::io::Result<Vec<u8>>
where
    R: AsyncRead + Unpin,
{
    let mut retained = Vec::with_capacity(limit);
    let mut buffer = [0_u8; 4_096];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            return Ok(retained);
        }
        let remaining = limit.saturating_sub(retained.len());
        retained.extend_from_slice(&buffer[..read.min(remaining)]);
    }
}

enum SupervisorEvent {
    Ready,
    ShutdownComplete,
    Fatal(AdapterError),
    Eof,
}

fn send_fatal(sender: &mpsc::UnboundedSender<SupervisorEvent>, message: &'static str) {
    let _ = sender.send(SupervisorEvent::Fatal(AdapterError::new(message)));
}

fn control_session_id(control: &SidecarControl) -> SessionId {
    match control {
        SidecarControl::StartSession { session_id, .. }
        | SidecarControl::StartCapture { session_id, .. }
        | SidecarControl::PauseCapture { session_id, .. }
        | SidecarControl::ResumeCapture { session_id, .. }
        | SidecarControl::FlushGeneration { session_id, .. }
        | SidecarControl::Shutdown { session_id }
        | SidecarControl::Ready { session_id }
        | SidecarControl::VoiceActivity { session_id, .. }
        | SidecarControl::TranscriptHypothesis { session_id, .. }
        | SidecarControl::PlaybackAccepted { session_id, .. }
        | SidecarControl::PlaybackRendered { session_id, .. }
        | SidecarControl::PlaybackFlushed { session_id, .. }
        | SidecarControl::CaptureStarted { session_id, .. }
        | SidecarControl::CapturePaused { session_id, .. }
        | SidecarControl::CaptureResumed { session_id, .. }
        | SidecarControl::AudioDeviceStatus { session_id, .. }
        | SidecarControl::Failure { session_id, .. }
        | SidecarControl::ShutdownComplete { session_id } => *session_id,
    }
}

fn sidecar_failure(stage: RuntimeStage, code: SidecarFailureCode) -> AdapterError {
    let message = match code {
        SidecarFailureCode::PermissionDenied => "voice sidecar permission denied",
        SidecarFailureCode::InvalidState => "voice sidecar reported invalid state",
        SidecarFailureCode::MalformedFrame => "voice sidecar reported a malformed frame",
        SidecarFailureCode::AudioDeviceUnavailable => "voice sidecar audio device unavailable",
        SidecarFailureCode::RecognitionFailed => "voice sidecar recognition failed",
        SidecarFailureCode::PlaybackFailed => "voice sidecar playback failed",
        SidecarFailureCode::Internal => "voice sidecar internal failure",
    };
    let expected_stage = match code {
        SidecarFailureCode::PermissionDenied | SidecarFailureCode::AudioDeviceUnavailable => {
            matches!(
                stage,
                RuntimeStage::AudioCapture | RuntimeStage::AudioOutput
            )
        }
        SidecarFailureCode::RecognitionFailed => stage == RuntimeStage::SpeechRecognizer,
        SidecarFailureCode::PlaybackFailed => {
            matches!(
                stage,
                RuntimeStage::AudioOutput | RuntimeStage::ContinuousAudioOutput
            )
        }
        SidecarFailureCode::InvalidState
        | SidecarFailureCode::MalformedFrame
        | SidecarFailureCode::Internal => stage == RuntimeStage::VoiceSidecar,
    };
    if expected_stage {
        AdapterError::new(message).with_stage(stage)
    } else {
        AdapterError::new("voice sidecar failure stage mismatch")
    }
}

struct MediaWrite {
    operation_id: u64,
    bytes: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MediaIdentity {
    turn_id: TurnId,
    generation_id: GenerationId,
    utterance_id: UtteranceId,
    sequence: u64,
}

impl From<&AudioFrame> for MediaIdentity {
    fn from(frame: &AudioFrame) -> Self {
        Self {
            turn_id: frame.turn_id(),
            generation_id: frame.generation_id(),
            utterance_id: frame.utterance_id(),
            sequence: frame.sequence(),
        }
    }
}

struct SessionShared {
    session_id: SessionId,
    state: Mutex<SessionState>,
}

struct SessionState {
    next_operation_id: u64,
    latest_generation: Option<GenerationId>,
    flushed_through: Option<GenerationId>,
    media_operations: VecDeque<MediaOperation>,
    cancelled_media: VecDeque<CancelledMedia>,
    flush_operations: VecDeque<FlushOperation>,
    cancelled_flushes: VecDeque<CancelledFlush>,
    capture_operations: BTreeMap<u64, CaptureOperation>,
    failure: Option<AdapterError>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CaptureOperationKind {
    Start,
    Pause,
    Resume,
}

struct CaptureOperation {
    kind: CaptureOperationKind,
    completion: oneshot::Sender<Result<(), AdapterError>>,
}

struct MediaOperation {
    operation_id: u64,
    identity: MediaIdentity,
    write_state: MediaWriteState,
    write_finished: Arc<Notify>,
    acknowledgement_observed: bool,
    flushed_after_observation: bool,
    accepted: bool,
    completion: Option<oneshot::Sender<Result<PlaybackReceipt, AdapterError>>>,
    reservation: Option<MediaReservation>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MediaWriteState {
    Queued,
    Writing,
    Written,
}

struct CancelledMedia {
    operation_id: u64,
    identity: MediaIdentity,
    write_state: MediaWriteState,
    write_finished: Arc<Notify>,
    acknowledgement_observed: bool,
    flushed_after_observation: bool,
    accepted: bool,
    _reservation: Option<MediaReservation>,
}

struct FlushOperation {
    operation_id: u64,
    generation_id: GenerationId,
    completion: oneshot::Sender<Result<PlaybackReceipt, AdapterError>>,
}

struct CancelledFlush {
    operation_id: u64,
    generation_id: GenerationId,
}

enum ResolveMedia {
    Complete,
    WaitForWrite(Arc<Notify>),
}

struct MediaOperationGuard {
    shared: Arc<SessionShared>,
    operation_id: u64,
    armed: bool,
}

impl MediaOperationGuard {
    fn new(shared: Arc<SessionShared>, operation_id: u64) -> Self {
        Self {
            shared,
            operation_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for MediaOperationGuard {
    fn drop(&mut self) {
        if self.armed {
            self.shared.cancel_media(self.operation_id);
        }
    }
}

struct FlushOperationGuard {
    shared: Arc<SessionShared>,
    operation_id: u64,
    armed: bool,
}

struct CaptureOperationGuard {
    shared: Arc<SessionShared>,
    operation_id: u64,
    armed: bool,
}

impl CaptureOperationGuard {
    fn new(shared: Arc<SessionShared>, operation_id: u64) -> Self {
        Self {
            shared,
            operation_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CaptureOperationGuard {
    fn drop(&mut self) {
        if self.armed {
            self.shared.cancel_capture(self.operation_id);
        }
    }
}

impl FlushOperationGuard {
    fn new(shared: Arc<SessionShared>, operation_id: u64) -> Self {
        Self {
            shared,
            operation_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for FlushOperationGuard {
    fn drop(&mut self) {
        if self.armed {
            self.shared.cancel_flush(self.operation_id);
        }
    }
}

impl SessionShared {
    fn new(session_id: SessionId) -> Self {
        Self {
            session_id,
            state: Mutex::new(SessionState {
                next_operation_id: 1,
                latest_generation: None,
                flushed_through: None,
                media_operations: VecDeque::new(),
                cancelled_media: VecDeque::new(),
                flush_operations: VecDeque::new(),
                cancelled_flushes: VecDeque::new(),
                capture_operations: BTreeMap::new(),
                failure: None,
            }),
        }
    }

    fn register_capture(
        &self,
        kind: CaptureOperationKind,
    ) -> Result<(u64, oneshot::Receiver<Result<(), AdapterError>>), AdapterError> {
        let (completion, receiver) = oneshot::channel();
        let mut state = self.state.lock().expect("sidecar state lock poisoned");
        if let Some(error) = &state.failure {
            return Err(error.clone());
        }
        if state.capture_operations.len() >= CONTROL_QUEUE_CAPACITY {
            return Err(AdapterError::new(
                "voice sidecar outstanding capture control limit reached",
            ));
        }
        let operation_id = state.next_operation_id;
        state.next_operation_id = state
            .next_operation_id
            .checked_add(1)
            .ok_or_else(|| AdapterError::new("voice sidecar request identity overflowed"))?;
        state
            .capture_operations
            .insert(operation_id, CaptureOperation { kind, completion });
        Ok((operation_id, receiver))
    }

    fn cancel_capture(&self, operation_id: u64) {
        let operation = self
            .state
            .lock()
            .expect("sidecar state lock poisoned")
            .capture_operations
            .remove(&operation_id);
        if let Some(operation) = operation {
            let _ = operation.completion.send(Err(AdapterError::new(
                "voice sidecar capture control discarded",
            )));
        }
    }

    fn resolve_capture(
        &self,
        kind: CaptureOperationKind,
        operation_id: u64,
    ) -> Result<(), AdapterError> {
        let operation = {
            let mut state = self.state.lock().expect("sidecar state lock poisoned");
            if let Some(error) = &state.failure {
                return Err(error.clone());
            }
            let operation = state.capture_operations.get(&operation_id).ok_or_else(|| {
                AdapterError::new("voice sidecar capture acknowledgement mismatch")
            })?;
            if operation.kind != kind {
                return Err(AdapterError::new(
                    "voice sidecar capture acknowledgement kind mismatch",
                ));
            }
            state
                .capture_operations
                .remove(&operation_id)
                .expect("capture operation remains registered")
        };
        let _ = operation.completion.send(Ok(()));
        Ok(())
    }

    fn validate_enqueue(&self, generation_id: GenerationId) -> Result<(), AdapterError> {
        let state = self.state.lock().expect("sidecar state lock poisoned");
        validate_generation(&state, generation_id, false)
    }

    fn register_media(
        &self,
        identity: MediaIdentity,
        completion: oneshot::Sender<Result<PlaybackReceipt, AdapterError>>,
        reservation: MediaReservation,
    ) -> Result<u64, AdapterError> {
        let mut state = self.state.lock().expect("sidecar state lock poisoned");
        validate_generation(&state, identity.generation_id, false)?;
        if state
            .media_operations
            .iter()
            .any(|operation| operation.identity == identity)
            || state
                .cancelled_media
                .iter()
                .any(|operation| operation.identity == identity)
        {
            return Err(AdapterError::new(
                "voice sidecar media frame identity duplicated",
            ));
        }
        if state
            .media_operations
            .len()
            .saturating_add(state.cancelled_media.len())
            >= MEDIA_QUEUE_CAPACITY
        {
            return Err(AdapterError::new(
                "voice sidecar outstanding media limit reached",
            ));
        }
        if state
            .latest_generation
            .is_none_or(|latest| identity.generation_id > latest)
        {
            state.latest_generation = Some(identity.generation_id);
        }
        let operation_id = state.next_operation_id;
        state.next_operation_id = state
            .next_operation_id
            .checked_add(1)
            .ok_or_else(|| AdapterError::new("voice sidecar request identity overflowed"))?;
        state.media_operations.push_back(MediaOperation {
            operation_id,
            identity,
            write_state: MediaWriteState::Queued,
            write_finished: Arc::new(Notify::new()),
            acknowledgement_observed: false,
            flushed_after_observation: false,
            accepted: false,
            completion: Some(completion),
            reservation: Some(reservation),
        });
        Ok(operation_id)
    }

    fn cancel_media(&self, operation_id: u64) {
        let mut state = self.state.lock().expect("sidecar state lock poisoned");
        if let Some(index) = state
            .media_operations
            .iter()
            .position(|operation| operation.operation_id == operation_id)
        {
            let mut operation = state
                .media_operations
                .remove(index)
                .expect("media operation index");
            operation.write_finished.notify_one();
            if let Some(completion) = operation.completion.take() {
                let _ = completion.send(Err(AdapterError::new("voice sidecar media discarded")));
            }
            if operation.write_state != MediaWriteState::Queued {
                state.cancelled_media.push_back(CancelledMedia {
                    operation_id,
                    identity: operation.identity,
                    write_state: operation.write_state,
                    write_finished: operation.write_finished,
                    acknowledgement_observed: operation.acknowledgement_observed,
                    flushed_after_observation: operation.flushed_after_observation,
                    accepted: operation.accepted,
                    _reservation: operation.reservation,
                });
            }
        }
    }

    fn begin_media_write(&self, operation_id: u64) -> bool {
        let mut state = self.state.lock().expect("sidecar state lock poisoned");
        if state.failure.is_some() {
            return false;
        }
        let Some(operation) = state
            .media_operations
            .iter_mut()
            .find(|operation| operation.operation_id == operation_id)
        else {
            return false;
        };
        if operation.write_state != MediaWriteState::Queued {
            return false;
        }
        operation.write_state = MediaWriteState::Writing;
        true
    }

    fn finish_media_write(&self, operation_id: u64) -> Result<(), AdapterError> {
        let mut state = self.state.lock().expect("sidecar state lock poisoned");
        if let Some(operation) = state
            .media_operations
            .iter_mut()
            .find(|operation| operation.operation_id == operation_id)
        {
            if operation.write_state != MediaWriteState::Writing {
                return Err(AdapterError::new(
                    "voice sidecar media write state mismatch",
                ));
            }
            operation.write_state = MediaWriteState::Written;
            operation.write_finished.notify_one();
            return Ok(());
        }
        if let Some(operation) = state
            .cancelled_media
            .iter_mut()
            .find(|operation| operation.operation_id == operation_id)
        {
            if operation.write_state != MediaWriteState::Writing {
                return Err(AdapterError::new(
                    "voice sidecar media write state mismatch",
                ));
            }
            operation.write_state = MediaWriteState::Written;
            operation.write_finished.notify_one();
        }
        Ok(())
    }

    fn resolve_media(&self, identity: MediaIdentity) -> Result<ResolveMedia, AdapterError> {
        let mut state = self.state.lock().expect("sidecar state lock poisoned");
        if let Some(error) = &state.failure {
            return Err(error.clone());
        }
        let media_index = state
            .media_operations
            .iter()
            .position(|operation| operation.identity == identity);
        let cancelled_index = state
            .cancelled_media
            .iter()
            .position(|operation| operation.identity == identity);
        let acknowledgement_was_observed = media_index
            .is_some_and(|index| state.media_operations[index].acknowledgement_observed)
            || cancelled_index
                .is_some_and(|index| state.cancelled_media[index].acknowledgement_observed);
        if !acknowledgement_was_observed {
            if state
                .flushed_through
                .is_some_and(|flushed| identity.generation_id <= flushed)
            {
                if flush_is_unacknowledged(&state, identity.generation_id) {
                    return Ok(ResolveMedia::Complete);
                }
                return Err(AdapterError::new("voice sidecar generation is stale"));
            }
            validate_generation(&state, identity.generation_id, true)?;
        }
        if let Some(index) = media_index {
            return match state.media_operations[index].write_state {
                MediaWriteState::Queued => Err(AdapterError::new(
                    "voice sidecar media acknowledgement preceded its write",
                )),
                MediaWriteState::Writing => {
                    state.media_operations[index].acknowledgement_observed = true;
                    Ok(ResolveMedia::WaitForWrite(Arc::clone(
                        &state.media_operations[index].write_finished,
                    )))
                }
                MediaWriteState::Written if state.media_operations[index].accepted => Err(
                    AdapterError::new("voice sidecar media acknowledgement duplicated"),
                ),
                MediaWriteState::Written => {
                    let operation = &mut state.media_operations[index];
                    operation.acknowledgement_observed = false;
                    operation.accepted = true;
                    let generation_id = operation.identity.generation_id;
                    if let Some(completion) = operation.completion.take() {
                        let _ = completion.send(Ok(PlaybackReceipt::new(
                            generation_id,
                            PlaybackState::Accepted,
                        )));
                    }
                    if operation.flushed_after_observation {
                        state
                            .media_operations
                            .remove(index)
                            .expect("media operation index");
                    }
                    Ok(ResolveMedia::Complete)
                }
            };
        }
        if let Some(index) = cancelled_index {
            return match state.cancelled_media[index].write_state {
                MediaWriteState::Queued => Err(AdapterError::new(
                    "voice sidecar media acknowledgement preceded its write",
                )),
                MediaWriteState::Writing => {
                    state.cancelled_media[index].acknowledgement_observed = true;
                    Ok(ResolveMedia::WaitForWrite(Arc::clone(
                        &state.cancelled_media[index].write_finished,
                    )))
                }
                MediaWriteState::Written if state.cancelled_media[index].accepted => Err(
                    AdapterError::new("voice sidecar media acknowledgement duplicated"),
                ),
                MediaWriteState::Written => {
                    let cancelled = &mut state.cancelled_media[index];
                    cancelled.acknowledgement_observed = false;
                    cancelled.accepted = true;
                    if cancelled.flushed_after_observation {
                        state
                            .cancelled_media
                            .remove(index)
                            .expect("cancelled media index");
                    }
                    Ok(ResolveMedia::Complete)
                }
            };
        }
        Err(AdapterError::new(
            "voice sidecar media acknowledgement mismatch",
        ))
    }

    fn resolve_render(&self, identity: MediaIdentity) -> Result<bool, AdapterError> {
        let mut state = self.state.lock().expect("sidecar state lock poisoned");
        if state
            .flushed_through
            .is_some_and(|flushed| identity.generation_id <= flushed)
        {
            if flush_is_unacknowledged(&state, identity.generation_id) {
                return Ok(false);
            }
            return Err(AdapterError::new("voice sidecar generation is stale"));
        }
        validate_generation(&state, identity.generation_id, true)?;
        if let Some(index) = state
            .media_operations
            .iter()
            .position(|operation| operation.identity == identity)
        {
            if !state.media_operations[index].accepted {
                return Err(AdapterError::new(
                    "voice sidecar rendered media before acceptance",
                ));
            }
            state
                .media_operations
                .remove(index)
                .expect("media operation index");
            return Ok(true);
        }
        if let Some(index) = state
            .cancelled_media
            .iter()
            .position(|cancelled| cancelled.identity == identity)
        {
            if !state.cancelled_media[index].accepted {
                return Err(AdapterError::new(
                    "voice sidecar rendered media before acceptance",
                ));
            }
            state
                .cancelled_media
                .remove(index)
                .expect("cancelled media index");
            return Ok(false);
        }
        Err(AdapterError::new(
            "voice sidecar rendered media identity mismatch",
        ))
    }

    fn register_flush(
        &self,
        generation_id: GenerationId,
    ) -> Result<
        (
            u64,
            oneshot::Receiver<Result<PlaybackReceipt, AdapterError>>,
        ),
        AdapterError,
    > {
        let (completion, receiver) = oneshot::channel();
        let mut state = self.state.lock().expect("sidecar state lock poisoned");
        validate_flush_request(&state, generation_id)?;
        if state
            .latest_generation
            .is_none_or(|latest| generation_id > latest)
        {
            state.latest_generation = Some(generation_id);
        }
        if state
            .flushed_through
            .is_none_or(|flushed| generation_id > flushed)
        {
            state.flushed_through = Some(generation_id);
        }
        let operation_id = state.next_operation_id;
        state.next_operation_id = state
            .next_operation_id
            .checked_add(1)
            .ok_or_else(|| AdapterError::new("voice sidecar request identity overflowed"))?;
        let mut retained = VecDeque::new();
        while let Some(mut operation) = state.media_operations.pop_front() {
            if operation.identity.generation_id <= generation_id {
                if operation.acknowledgement_observed {
                    operation.flushed_after_observation = true;
                    operation.write_finished.notify_one();
                    retained.push_back(operation);
                } else {
                    operation.write_finished.notify_one();
                    if let Some(completion) = operation.completion {
                        let _ = completion
                            .send(Err(AdapterError::new("voice sidecar generation flushed")));
                    }
                }
            } else {
                retained.push_back(operation);
            }
        }
        state.media_operations = retained;
        let mut retained_cancelled = VecDeque::new();
        while let Some(mut cancelled) = state.cancelled_media.pop_front() {
            if cancelled.identity.generation_id <= generation_id {
                if cancelled.acknowledgement_observed {
                    cancelled.flushed_after_observation = true;
                    cancelled.write_finished.notify_one();
                    retained_cancelled.push_back(cancelled);
                } else {
                    cancelled.write_finished.notify_one();
                }
            } else {
                retained_cancelled.push_back(cancelled);
            }
        }
        state.cancelled_media = retained_cancelled;
        state.flush_operations.push_back(FlushOperation {
            operation_id,
            generation_id,
            completion,
        });
        Ok((operation_id, receiver))
    }

    fn cancel_flush(&self, operation_id: u64) {
        let mut state = self.state.lock().expect("sidecar state lock poisoned");
        if let Some(index) = state
            .flush_operations
            .iter()
            .position(|operation| operation.operation_id == operation_id)
        {
            let operation = state
                .flush_operations
                .remove(index)
                .expect("flush operation index");
            if state.cancelled_flushes.len() >= CONTROL_QUEUE_CAPACITY {
                state.cancelled_flushes.pop_front();
            }
            state.cancelled_flushes.push_back(CancelledFlush {
                operation_id,
                generation_id: operation.generation_id,
            });
            let _ = operation
                .completion
                .send(Err(AdapterError::new("voice sidecar flush discarded")));
        }
    }

    fn resolve_flush(
        &self,
        generation_id: GenerationId,
        operation_id: u64,
    ) -> Result<(), AdapterError> {
        let mut state = self.state.lock().expect("sidecar state lock poisoned");
        if let Some(index) = state
            .flush_operations
            .iter()
            .position(|operation| operation.operation_id == operation_id)
        {
            if state.flush_operations[index].generation_id != generation_id {
                return Err(AdapterError::new(
                    "voice sidecar flush acknowledgement identity mismatch",
                ));
            }
            let operation = state
                .flush_operations
                .remove(index)
                .expect("flush operation index");
            let _ = operation.completion.send(Ok(PlaybackReceipt::new(
                generation_id,
                PlaybackState::Flushed,
            )));
            return Ok(());
        }
        if let Some(index) = state
            .cancelled_flushes
            .iter()
            .position(|operation| operation.operation_id == operation_id)
        {
            if state.cancelled_flushes[index].generation_id != generation_id {
                return Err(AdapterError::new(
                    "voice sidecar flush acknowledgement identity mismatch",
                ));
            }
            state
                .cancelled_flushes
                .remove(index)
                .expect("cancelled flush index");
            return Ok(());
        }
        if state
            .flushed_through
            .is_some_and(|flushed| generation_id <= flushed)
        {
            return Err(AdapterError::new("voice sidecar generation is stale"));
        }
        Err(AdapterError::new(
            "voice sidecar flush acknowledgement mismatch",
        ))
    }

    fn active_generation(&self) -> Option<GenerationId> {
        self.state
            .lock()
            .expect("sidecar state lock poisoned")
            .latest_generation
    }

    fn fail(&self, error: AdapterError) {
        let (media, flushes, capture) = {
            let mut state = self.state.lock().expect("sidecar state lock poisoned");
            if state.failure.is_none() {
                state.failure = Some(error.clone());
            }
            for operation in &state.media_operations {
                operation.write_finished.notify_one();
            }
            for operation in &state.cancelled_media {
                operation.write_finished.notify_one();
            }
            state.cancelled_media.clear();
            state.cancelled_flushes.clear();
            (
                state.media_operations.drain(..).collect::<Vec<_>>(),
                state.flush_operations.drain(..).collect::<Vec<_>>(),
                std::mem::take(&mut state.capture_operations)
                    .into_values()
                    .collect::<Vec<_>>(),
            )
        };
        for operation in media {
            if let Some(completion) = operation.completion {
                let _ = completion.send(Err(error.clone()));
            }
        }
        for operation in flushes {
            let _ = operation.completion.send(Err(error.clone()));
        }
        for operation in capture {
            let _ = operation.completion.send(Err(error.clone()));
        }
    }
}

/// Whether a flush covering this generation still awaits its acknowledgement.
/// The sidecar may have reported playback before it read that flush.
fn flush_is_unacknowledged(state: &SessionState, generation_id: GenerationId) -> bool {
    state
        .flush_operations
        .iter()
        .map(|flush| flush.generation_id)
        .chain(
            state
                .cancelled_flushes
                .iter()
                .map(|flush| flush.generation_id),
        )
        .any(|flushed| generation_id <= flushed)
}

fn validate_flush_request(
    state: &SessionState,
    generation_id: GenerationId,
) -> Result<(), AdapterError> {
    if let Some(error) = &state.failure {
        return Err(error.clone());
    }
    if state
        .latest_generation
        .is_some_and(|latest| generation_id < latest)
    {
        return Err(AdapterError::new("voice sidecar generation is stale"));
    }
    Ok(())
}

fn validate_generation(
    state: &SessionState,
    generation_id: GenerationId,
    allow_flushed: bool,
) -> Result<(), AdapterError> {
    if let Some(error) = &state.failure {
        return Err(error.clone());
    }
    if state
        .latest_generation
        .is_some_and(|latest| generation_id < latest)
    {
        return Err(AdapterError::new("voice sidecar generation is stale"));
    }
    if !allow_flushed
        && state
            .flushed_through
            .is_some_and(|flushed| generation_id <= flushed)
    {
        return Err(AdapterError::new("voice sidecar generation is stale"));
    }
    if allow_flushed
        && state
            .latest_generation
            .is_some_and(|latest| generation_id > latest)
    {
        return Err(AdapterError::new(
            "voice sidecar generation identity mismatch",
        ));
    }
    Ok(())
}

struct MediaBudget {
    used_nanos: Mutex<u128>,
    released: Notify,
}

impl MediaBudget {
    fn new() -> Self {
        Self {
            used_nanos: Mutex::new(0),
            released: Notify::new(),
        }
    }

    async fn reserve(
        self: &Arc<Self>,
        duration_nanos: u128,
        frame_permit: OwnedSemaphorePermit,
        cancellation: &CancellationToken,
        session_cancellation: &CancellationToken,
    ) -> Result<MediaReservation, AdapterError> {
        if duration_nanos > MAX_QUEUED_MEDIA_NANOS {
            return Err(AdapterError::new(
                "voice sidecar frame exceeded two-second media limit",
            ));
        }
        loop {
            let released = self.released.notified();
            {
                let mut used = self.used_nanos.lock().expect("media budget lock poisoned");
                if used
                    .checked_add(duration_nanos)
                    .is_some_and(|total| total <= MAX_QUEUED_MEDIA_NANOS)
                {
                    *used += duration_nanos;
                    return Ok(MediaReservation {
                        budget: Arc::clone(self),
                        duration_nanos,
                        _frame_permit: frame_permit,
                    });
                }
            }
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => {
                    return Err(AdapterError::new("voice sidecar media enqueue cancelled"));
                }
                _ = session_cancellation.cancelled() => {
                    return Err(AdapterError::new("voice sidecar session cancelled"));
                }
                () = released => {}
            }
        }
    }
}

struct MediaReservation {
    budget: Arc<MediaBudget>,
    duration_nanos: u128,
    _frame_permit: OwnedSemaphorePermit,
}

impl Drop for MediaReservation {
    fn drop(&mut self) {
        let mut used = self
            .budget
            .used_nanos
            .lock()
            .expect("media budget lock poisoned");
        *used = used.saturating_sub(self.duration_nanos);
        drop(used);
        self.budget.released.notify_waiters();
    }
}

fn frame_duration_nanos(frame: &AudioFrame) -> Result<u128, AdapterError> {
    let alignment = frame.format().frame_alignment_bytes()?;
    let sample_frames = frame.bytes().len() / alignment;
    let numerator = (sample_frames as u128)
        .checked_mul(1_000_000_000)
        .ok_or_else(|| AdapterError::new("voice sidecar media duration overflowed"))?;
    let denominator = u128::from(frame.format().sample_rate_hz());
    let rounded = numerator
        .checked_add(denominator.saturating_sub(1))
        .ok_or_else(|| AdapterError::new("voice sidecar media duration overflowed"))?;
    Ok(rounded / denominator)
}

fn require_absolute_path(path: &Path, field: &str) -> Result<(), AdapterError> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err(configuration_error(format!("{field} must be absolute")))
    }
}

fn require_executable_file(path: &Path) -> Result<(), AdapterError> {
    let metadata = std::fs::metadata(path)
        .map_err(|_| configuration_error("sidecar executable does not exist"))?;
    if !metadata.is_file() {
        return Err(configuration_error(
            "sidecar executable must be a regular file",
        ));
    }
    if metadata.permissions().mode() & 0o111 == 0 {
        return Err(configuration_error("sidecar executable is not executable"));
    }
    Ok(())
}

fn configuration_error(message: impl AsRef<str>) -> AdapterError {
    AdapterError::new(format!(
        "invalid macOS voice sidecar configuration: {}",
        message.as_ref()
    ))
}

#[cfg(test)]
mod process_tests {
    use super::super::codec::{HEADER_BYTES, MAX_TURN_AUDIO_SAMPLES};
    use super::*;
    use futures_util::FutureExt;

    fn sidecar_config_fixture() -> (tempfile::TempDir, MacOsVoiceSidecarConfig) {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("sidecar");
        std::fs::write(&executable, b"#!/bin/sh\n").unwrap();
        let mut permissions = std::fs::metadata(&executable).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&executable, permissions).unwrap();
        let model = dir.path().join("model");
        std::fs::create_dir(&model).unwrap();
        let config = MacOsVoiceSidecarConfig::new(
            &executable,
            &model,
            SystemDevice::SystemDefault,
            false,
            400,
            1_000,
        )
        .unwrap();
        (dir, config)
    }

    #[test]
    fn pinned_language_is_stored_for_spawn() {
        let (_dir, config) = sidecar_config_fixture();
        let config = config.with_language("zh").unwrap();
        assert_eq!(config.language(), Some("zh"));
        let command = sidecar_command(&config);
        let arguments = command
            .as_std()
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(arguments
            .windows(2)
            .any(|pair| pair == ["--language", "zh"]));
    }

    #[test]
    fn language_defaults_to_engine_detection() {
        let (_dir, config) = sidecar_config_fixture();
        assert_eq!(config.language(), None);
        let command = sidecar_command(&config);
        assert!(!command
            .as_std()
            .get_args()
            .any(|argument| argument == "--language"));
    }

    #[test]
    fn default_asr_backend_omits_backend_argument() {
        let (_dir, config) = sidecar_config_fixture();
        assert_eq!(config.asr_backend(), SidecarAsrBackend::Whisperkit);
        let command = sidecar_command(&config);
        assert!(!command
            .as_std()
            .get_args()
            .any(|argument| argument == "--asr-backend"));
    }

    #[test]
    fn sensevoice_asr_backend_is_passed_to_spawn() {
        let (_dir, config) = sidecar_config_fixture();
        let config = config.with_asr_backend(SidecarAsrBackend::Sensevoice);
        assert_eq!(config.asr_backend(), SidecarAsrBackend::Sensevoice);
        let command = sidecar_command(&config);
        let arguments = command
            .as_std()
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(arguments
            .windows(2)
            .any(|pair| pair == ["--asr-backend", "sensevoice"]));
    }

    #[test]
    fn invalid_language_codes_are_rejected() {
        for invalid in ["", " zh", "ZH", "zh-TW", "中文", "abcdefghi"] {
            let (_dir, config) = sidecar_config_fixture();
            assert!(
                config.with_language(invalid).is_err(),
                "accepted {invalid:?}"
            );
        }
    }

    #[test]
    fn requested_shutdown_reports_success_after_cleanup() {
        let result = complete_supervision(
            Ok(()),
            AdapterError::new("voice sidecar session cancelled"),
            true,
        );

        assert!(result.is_ok());
    }

    #[test]
    fn failure_is_preserved_when_shutdown_was_not_requested() {
        let result = complete_supervision(
            Ok(()),
            AdapterError::new("voice sidecar process failed"),
            false,
        );

        assert!(result.is_err());
    }

    #[test]
    fn first_failure_is_preserved_when_cleanup_also_fails() {
        let result = complete_supervision(
            Err(AdapterError::new("cleanup failed")),
            AdapterError::new("first fatal failure"),
            false,
        );

        assert_eq!(result.unwrap_err().message(), "first fatal failure");
    }

    /// A sidecar without permission says so and exits at once. On a busy machine the exit is
    /// noticed first, and the person was told of a failure without its reason.
    #[tokio::test]
    async fn the_reason_a_sidecar_gave_outlives_its_exit() {
        async fn exited() -> Child {
            let mut child = Command::new("/usr/bin/true").spawn().unwrap();
            child.wait().await.unwrap();
            child
        }
        let late = |last: Option<&'static str>| {
            let (sender, events) = mpsc::unbounded_channel();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let event = last.map(|reason| SupervisorEvent::Fatal(AdapterError::new(reason)));
                let _ = sender.send(event.unwrap_or(SupervisorEvent::Eof));
            });
            events
        };
        let running = CancellationToken::new();

        for (said, starting, later) in [
            (
                Some("no permission"),
                Some("no permission"),
                "no permission",
            ),
            (None, None, "voice sidecar process exited unexpectedly"),
        ] {
            let mut child = exited().await;
            let outcome = wait_for_ready(&mut child, &mut late(said), running.clone()).await;
            let StartupOutcome::Exited(reason) = outcome else {
                panic!("the exit was not noticed");
            };
            assert_eq!(reason.as_ref().map(AdapterError::message), starting);

            let (error, reaped, requested) =
                wait_for_supervision_outcome(&mut child, &mut late(said), &running).await;
            assert_eq!(error.message(), later);
            assert!(reaped && !requested);
        }
    }

    #[tokio::test]
    async fn unusable_device_status_labels_are_dropped_without_a_fatal() {
        let frames = [
            SidecarFrame::control(SidecarControl::Ready {
                session_id: SessionId::new(1),
            }),
            SidecarFrame::control(SidecarControl::AudioDeviceStatus {
                session_id: SessionId::new(1),
                input_label: "   ".to_owned(),
                output_label: "Speakers".to_owned(),
            }),
            SidecarFrame::control(SidecarControl::AudioDeviceStatus {
                session_id: SessionId::new(1),
                input_label: "USB Audio Device ".to_owned(),
                output_label: "Speakers".to_owned(),
            }),
        ];
        let stdout = frames
            .iter()
            .flat_map(|frame| encode_frame(frame).unwrap())
            .collect::<Vec<_>>();
        let (reliable_sender, mut reliable) = mpsc::channel(RELIABLE_INPUT_QUEUE_CAPACITY);
        let (nonterminal_sender, _nonterminal) = mpsc::channel(NONTERMINAL_INPUT_QUEUE_CAPACITY);
        let (supervisor_sender, mut supervisor) = mpsc::unbounded_channel();

        run_stdout_reader(
            stdout.as_slice(),
            MAX_CONTROL_PAYLOAD_BYTES,
            None,
            SessionId::new(1),
            Arc::new(SessionShared::new(SessionId::new(1))),
            InputPublisher {
                reliable: reliable_sender,
                nonterminal: nonterminal_sender,
                supervisor: supervisor_sender.clone(),
            },
            CancellationToken::new(),
            supervisor_sender,
        )
        .await;

        let status = reliable.try_recv().unwrap().unwrap();
        assert_eq!(
            status,
            VoiceInputEvent::DeviceStatus(
                AudioDeviceStatus::new("USB Audio Device", "Speakers").unwrap()
            )
        );
        assert!(reliable.try_recv().is_err());
        assert!(matches!(supervisor.try_recv(), Ok(SupervisorEvent::Ready)));
        assert!(matches!(supervisor.try_recv(), Ok(SupervisorEvent::Eof)));
    }

    fn turn_audio_frame(samples: Vec<i16>) -> SidecarFrame {
        SidecarFrame::turn_audio(SidecarTurnAudioFrame {
            session_id: SessionId::new(1),
            segment_id: 3,
            final_segments: 2,
            playback_overlap: true,
            samples,
        })
    }

    #[tokio::test]
    async fn turn_audio_is_held_to_the_limit_of_its_kind_only_at_version_two() {
        let largest = encode_frame(&turn_audio_frame(vec![1; MAX_TURN_AUDIO_SAMPLES])).unwrap();
        assert_eq!(largest.len(), HEADER_BYTES + MAX_TURN_AUDIO_PAYLOAD_BYTES);

        let read = read_control_frame(&mut largest.as_slice(), 1_024, TURN_AUDIO_PROTOCOL_VERSION)
            .await
            .unwrap();
        assert!(matches!(
            read,
            Some(StdoutFrame::TurnAudio(frame)) if frame.samples.len() == MAX_TURN_AUDIO_SAMPLES
        ));

        let Err(error) = read_control_frame(&mut largest.as_slice(), 1_024, PROTOCOL_VERSION).await
        else {
            panic!("a version 1 session read an oversized turn audio frame");
        };
        assert_eq!(
            error.message(),
            "voice sidecar event exceeded the configured limit"
        );
    }

    #[tokio::test]
    async fn a_frame_in_another_version_than_the_session_is_malformed() {
        let ready = SidecarFrame::control(SidecarControl::Ready {
            session_id: SessionId::new(1),
        });
        let version_one = encode_frame(&ready).unwrap();
        let version_two = encode_frame(&ready.at_version(TURN_AUDIO_PROTOCOL_VERSION)).unwrap();

        for (bytes, session_version) in [
            (version_one, TURN_AUDIO_PROTOCOL_VERSION),
            (version_two, PROTOCOL_VERSION),
        ] {
            let Err(error) = read_control_frame(
                &mut bytes.as_slice(),
                MAX_CONTROL_PAYLOAD_BYTES,
                session_version,
            )
            .await
            else {
                panic!("a frame in another version was read");
            };
            assert_eq!(error.message(), "voice sidecar event frame was malformed");
        }
    }

    const READER_SESSION: SessionId = SessionId::new(1);
    const READER_TIMEOUT: Duration = Duration::from_secs(1);

    fn hypothesis(segment_id: u64, engine_final: bool) -> SidecarFrame {
        let hypothesis = if engine_final {
            RecognitionHypothesis::engine_final(segment_id, "hello")
        } else {
            RecognitionHypothesis::partial(segment_id, "hel")
        };
        SidecarFrame::control(SidecarControl::TranscriptHypothesis {
            session_id: READER_SESSION,
            hypothesis,
        })
    }

    fn discontinuity() -> SidecarFrame {
        SidecarFrame::control(SidecarControl::VoiceActivity {
            session_id: READER_SESSION,
            activity: VoiceActivity::CaptureDiscontinuity { at_ms: 30 },
        })
    }

    fn turn_audio_for(segment_id: u64, samples: Vec<i16>) -> SidecarFrame {
        SidecarFrame::turn_audio(SidecarTurnAudioFrame {
            session_id: READER_SESSION,
            segment_id,
            final_segments: 2,
            playback_overlap: true,
            samples,
        })
    }

    /// A stdout reader fed through an open stream, so the handle can be
    /// queried while the reader is still running.
    struct ReaderHarness {
        sidecar: tokio::io::DuplexStream,
        version: u16,
        reliable: mpsc::Receiver<InputDelivery>,
        nonterminal: mpsc::Receiver<InputDelivery>,
        supervisor: mpsc::UnboundedReceiver<SupervisorEvent>,
        reader: JoinHandle<()>,
    }

    impl ReaderHarness {
        async fn ready(turn_audio: Option<SidecarTurnAudio>) -> Self {
            let version = session_version(turn_audio.as_ref());
            let (sidecar, gateway) = tokio::io::duplex(1 << 20);
            let (reliable_sender, reliable) = mpsc::channel(RELIABLE_INPUT_QUEUE_CAPACITY);
            // Roomier than the session's lossy lane, so no partial is dropped.
            let (nonterminal_sender, nonterminal) = mpsc::channel(RELIABLE_INPUT_QUEUE_CAPACITY);
            let (supervisor_sender, supervisor) = mpsc::unbounded_channel();
            let reader = tokio::spawn(run_stdout_reader(
                gateway,
                MAX_CONTROL_PAYLOAD_BYTES,
                turn_audio,
                READER_SESSION,
                Arc::new(SessionShared::new(READER_SESSION)),
                InputPublisher {
                    reliable: reliable_sender,
                    nonterminal: nonterminal_sender,
                    supervisor: supervisor_sender.clone(),
                },
                CancellationToken::new(),
                supervisor_sender,
            ));
            let mut harness = Self {
                sidecar,
                version,
                reliable,
                nonterminal,
                supervisor,
                reader,
            };
            harness
                .send(SidecarFrame::control(SidecarControl::Ready {
                    session_id: READER_SESSION,
                }))
                .await;
            assert!(matches!(
                harness.next_supervisor_event().await,
                SupervisorEvent::Ready
            ));
            harness
        }

        async fn send(&mut self, frame: SidecarFrame) {
            let bytes = encode_frame(&frame.at_version(self.version)).unwrap();
            self.sidecar.write_all(&bytes).await.unwrap();
        }

        async fn next_supervisor_event(&mut self) -> SupervisorEvent {
            tokio::time::timeout(READER_TIMEOUT, self.supervisor.recv())
                .await
                .expect("supervisor event timeout")
                .expect("supervisor closed")
        }

        /// The next published final's segment id; other reliable events are skipped.
        async fn next_final(&mut self) -> u64 {
            loop {
                let event = tokio::time::timeout(READER_TIMEOUT, self.reliable.recv())
                    .await
                    .expect("final hypothesis timeout")
                    .expect("reliable input closed")
                    .expect("reliable input failed");
                if let VoiceInputEvent::Recognition(RecognitionEvent::Hypothesis(value)) = event {
                    assert!(value.is_engine_final());
                    return value.segment_id();
                }
            }
        }

        async fn next_partial(&mut self) -> u64 {
            let event = tokio::time::timeout(READER_TIMEOUT, self.nonterminal.recv())
                .await
                .expect("partial hypothesis timeout")
                .expect("nonterminal input closed")
                .expect("nonterminal input failed");
            let VoiceInputEvent::Recognition(RecognitionEvent::Hypothesis(value)) = event else {
                panic!("a nonterminal event was not a hypothesis");
            };
            assert!(!value.is_engine_final());
            value.segment_id()
        }

        async fn stop(self) -> mpsc::Receiver<InputDelivery> {
            drop(self.sidecar);
            tokio::time::timeout(READER_TIMEOUT, self.reader)
                .await
                .expect("reader did not stop")
                .unwrap();
            self.reliable
        }
    }

    /// The answer a take gives without waiting, or `None` when it would wait.
    fn answer_now(
        turn_audio: &SidecarTurnAudio,
        segment_id: u64,
    ) -> Option<Option<CapturedTurnAudio>> {
        turn_audio
            .take(READER_SESSION, segment_id, CancellationToken::new())
            .now_or_never()
    }

    #[tokio::test]
    async fn turn_audio_is_offered_to_the_handle_and_never_published() {
        let turn_audio = SidecarTurnAudio::new();
        let mut reader = ReaderHarness::ready(Some(turn_audio.clone())).await;
        reader.send(hypothesis(3, true)).await;
        reader
            .send(turn_audio_for(3, vec![-32_768, 0, 16_384]))
            .await;
        assert_eq!(reader.next_final().await, 3);

        let taken = tokio::time::timeout(
            READER_TIMEOUT,
            turn_audio.take(READER_SESSION, 3, CancellationToken::new()),
        )
        .await
        .expect("turn audio timeout");
        assert_eq!(
            taken,
            Some(CapturedTurnAudio {
                samples: vec![-1.0, 0.0, 0.5],
                playback_overlap: true,
                final_segments: 2,
                speech_ms: 0,
            })
        );
        let mut reliable = reader.stop().await;
        assert!(reliable.try_recv().is_err());
    }

    #[tokio::test]
    async fn turn_audio_ends_a_turn_and_the_next_turn_is_renumbered() {
        let turn_audio = SidecarTurnAudio::new();
        let mut reader = ReaderHarness::ready(Some(turn_audio.clone())).await;
        reader.send(hypothesis(1, true)).await;
        reader.send(turn_audio_for(1, vec![1])).await;
        reader.send(hypothesis(1, true)).await;
        assert_eq!(reader.next_final().await, 1);
        assert_eq!(reader.next_final().await, 2);

        assert!(matches!(answer_now(&turn_audio, 1), Some(Some(_))));
        // The second turn has not ended, so its request waits.
        assert_eq!(answer_now(&turn_audio, 2), None);
        reader.stop().await;
    }

    #[tokio::test]
    async fn a_capture_discontinuity_ends_a_turn() {
        let turn_audio = SidecarTurnAudio::new();
        let mut reader = ReaderHarness::ready(Some(turn_audio.clone())).await;
        reader.send(hypothesis(1, false)).await;
        reader.send(hypothesis(1, true)).await;
        reader.send(discontinuity()).await;
        reader.send(hypothesis(1, true)).await;
        assert_eq!(reader.next_partial().await, 1);
        assert_eq!(reader.next_final().await, 1);
        assert_eq!(reader.next_final().await, 2);

        // The first turn ended without audio, so its request answers at once.
        assert_eq!(answer_now(&turn_audio, 1), Some(None));
        assert_eq!(answer_now(&turn_audio, 2), None);
        reader.stop().await;
    }

    #[tokio::test]
    async fn a_repeated_segment_id_starts_a_turn_and_partials_count_as_used() {
        let turn_audio = SidecarTurnAudio::new();
        let mut reader = ReaderHarness::ready(Some(turn_audio.clone())).await;
        reader.send(hypothesis(1, true)).await;
        reader.send(hypothesis(3, false)).await;
        reader.send(hypothesis(2, true)).await;
        reader.send(hypothesis(1, true)).await;
        assert_eq!(reader.next_final().await, 1);
        assert_eq!(reader.next_partial().await, 3);
        assert_eq!(reader.next_final().await, 2);
        // Segment 1 is at or below the turn's final 2, so a new turn begins
        // after the highest id the first turn used, the partial's 3.
        assert_eq!(reader.next_final().await, 4);

        for ended in 1..=3 {
            assert_eq!(answer_now(&turn_audio, ended), Some(None));
        }
        assert_eq!(answer_now(&turn_audio, 4), None);
        reader.stop().await;
    }

    #[tokio::test]
    async fn version_one_keeps_the_sidecars_segment_ids() {
        let mut reader = ReaderHarness::ready(None).await;
        reader.send(hypothesis(1, true)).await;
        reader.send(hypothesis(3, false)).await;
        reader.send(hypothesis(2, true)).await;
        reader.send(discontinuity()).await;
        reader.send(hypothesis(1, true)).await;
        assert_eq!(reader.next_final().await, 1);
        assert_eq!(reader.next_partial().await, 3);
        assert_eq!(reader.next_final().await, 2);
        assert_eq!(reader.next_final().await, 1);
        reader.stop().await;
    }

    #[tokio::test]
    async fn a_zero_segment_id_is_malformed_in_a_version_two_session() {
        let mut reader = ReaderHarness::ready(Some(SidecarTurnAudio::new())).await;
        reader.send(hypothesis(0, true)).await;
        assert!(matches!(
            reader.next_supervisor_event().await,
            SupervisorEvent::Fatal(error)
                if error.message() == "voice sidecar event frame was malformed"
        ));
        reader.stop().await;
    }

    #[tokio::test]
    async fn turn_audio_that_is_not_for_the_turns_latest_final_is_dropped() {
        let turn_audio = SidecarTurnAudio::new();
        let mut reader = ReaderHarness::ready(Some(turn_audio.clone())).await;
        // Audio naming an earlier final of its turn.
        reader.send(hypothesis(1, true)).await;
        reader.send(hypothesis(2, true)).await;
        reader.send(turn_audio_for(1, vec![1])).await;
        reader.send(hypothesis(1, true)).await;
        assert_eq!(reader.next_final().await, 1);
        assert_eq!(reader.next_final().await, 2);
        assert_eq!(reader.next_final().await, 3);
        assert_eq!(answer_now(&turn_audio, 1), Some(None));
        assert_eq!(answer_now(&turn_audio, 2), Some(None));

        // Audio naming a segment of its turn that never became final.
        reader.send(hypothesis(2, false)).await;
        reader.send(turn_audio_for(2, vec![1])).await;
        reader.send(hypothesis(1, true)).await;
        assert_eq!(reader.next_final().await, 5);
        assert_eq!(answer_now(&turn_audio, 3), Some(None));
        assert_eq!(answer_now(&turn_audio, 4), Some(None));

        // Audio naming a segment its turn never used.
        reader.send(turn_audio_for(3, vec![1])).await;
        reader.send(hypothesis(1, true)).await;
        assert_eq!(reader.next_final().await, 8);
        assert_eq!(answer_now(&turn_audio, 5), Some(None));
        assert_eq!(answer_now(&turn_audio, 7), Some(None));
        reader.stop().await;
    }

    #[test]
    fn a_sidecar_turn_reports_speech_without_its_pre_roll_and_closing_window() {
        let frame = |samples: usize| SidecarTurnAudioFrame {
            session_id: READER_SESSION,
            segment_id: 1,
            final_segments: 1,
            playback_overlap: false,
            samples: vec![0; samples],
        };
        assert_eq!(captured_turn_audio(&frame(32_000)).speech_ms, 1_600);
        assert_eq!(captured_turn_audio(&frame(4_800)).speech_ms, 0);
    }

    #[tokio::test]
    async fn an_earlier_readers_end_leaves_a_newer_run_with_the_same_id_alone() {
        let turn_audio = SidecarTurnAudio::new();
        let earlier = TurnAudioCollector::begin(turn_audio.clone(), READER_SESSION);
        let mut newer = TurnAudioCollector::begin(turn_audio.clone(), READER_SESSION);
        // The earlier reader's cleanup outlived its stop.
        drop(earlier);

        // The newer run's request still waits for its audio, and gets it.
        assert_eq!(answer_now(&turn_audio, 1), None);
        newer
            .hypothesis(&RecognitionHypothesis::engine_final(1, "hello"))
            .unwrap();
        newer
            .turn_audio(&SidecarTurnAudioFrame {
                session_id: READER_SESSION,
                segment_id: 1,
                final_segments: 1,
                playback_overlap: false,
                samples: vec![16_384],
            })
            .unwrap();
        assert_eq!(
            answer_now(&turn_audio, 1),
            Some(Some(CapturedTurnAudio {
                samples: vec![0.5],
                playback_overlap: false,
                final_segments: 1,
                speech_ms: 0,
            }))
        );
    }

    /// Notes what a reader reports, in order.
    #[derive(Default)]
    struct RecordingObserver {
        sessions: std::sync::Mutex<usize>,
        arrivals: std::sync::Mutex<Vec<(Duration, TurnAudioArrival)>>,
    }

    impl RecordingObserver {
        fn sessions(&self) -> usize {
            *self.sessions.lock().unwrap()
        }

        fn arrivals(&self) -> Vec<TurnAudioArrival> {
            self.arrivals
                .lock()
                .unwrap()
                .iter()
                .map(|(_, arrival)| *arrival)
                .collect()
        }

        fn times(&self) -> Vec<Duration> {
            self.arrivals
                .lock()
                .unwrap()
                .iter()
                .map(|(time, _)| *time)
                .collect()
        }

        /// Waits, bounded by the reader timeout, until `count` arrivals are noted.
        async fn wait_for(&self, count: usize) {
            tokio::time::timeout(READER_TIMEOUT, async {
                while self.arrivals.lock().unwrap().len() < count {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("arrival timeout");
        }
    }

    impl TurnAudioArrivalObserver for RecordingObserver {
        fn session_began(&self) {
            *self.sessions.lock().unwrap() += 1;
        }

        fn arrived(&self, since_session_start: Duration, arrival: TurnAudioArrival) {
            self.arrivals
                .lock()
                .unwrap()
                .push((since_session_start, arrival));
        }
    }

    fn observed() -> (SidecarTurnAudio, Arc<RecordingObserver>) {
        let observer = Arc::new(RecordingObserver::default());
        let handle = SidecarTurnAudio::observed(Arc::clone(&observer) as _);
        (handle, observer)
    }

    /// One second of audio for a one-final turn, spoken without playback.
    fn one_second_of_turn_audio(segment_id: u64) -> SidecarFrame {
        SidecarFrame::turn_audio(SidecarTurnAudioFrame {
            session_id: READER_SESSION,
            segment_id,
            final_segments: 1,
            playback_overlap: false,
            samples: vec![1_000; 16_000],
        })
    }

    #[tokio::test]
    async fn every_hypothesis_final_and_turn_audio_frame_is_reported_in_arrival_order() {
        let (turn_audio, observer) = observed();
        let mut reader = ReaderHarness::ready(Some(turn_audio)).await;
        reader.send(hypothesis(4, false)).await;
        reader.send(hypothesis(4, true)).await;
        reader.send(one_second_of_turn_audio(4)).await;
        reader.stop().await;

        assert_eq!(observer.sessions(), 1);
        assert_eq!(
            observer.arrivals(),
            [
                TurnAudioArrival::Hypothesis { segment_id: 4 },
                TurnAudioArrival::Final { segment_id: 4 },
                TurnAudioArrival::TurnAudio {
                    segment_id: 4,
                    final_segments: 1,
                    samples: 16_000,
                    speech_ms: 600,
                    playback_overlap: false,
                },
            ]
        );
        let times = observer.times();
        assert!(times.windows(2).all(|pair| pair[0] <= pair[1]), "{times:?}");
    }

    #[tokio::test]
    async fn turn_audio_nobody_can_take_is_still_reported() {
        let (turn_audio, observer) = observed();
        let mut reader = ReaderHarness::ready(Some(turn_audio.clone())).await;
        // Audio naming an earlier final of its turn, which is never offered.
        reader.send(hypothesis(1, true)).await;
        reader.send(hypothesis(2, true)).await;
        reader.send(one_second_of_turn_audio(1)).await;
        observer.wait_for(3).await;
        assert_eq!(answer_now(&turn_audio, 1), Some(None));
        reader.stop().await;

        assert_eq!(
            observer.arrivals(),
            [
                TurnAudioArrival::Final { segment_id: 1 },
                TurnAudioArrival::Final { segment_id: 2 },
                TurnAudioArrival::TurnAudio {
                    segment_id: 1,
                    final_segments: 1,
                    samples: 16_000,
                    speech_ms: 600,
                    playback_overlap: false,
                },
            ]
        );
    }

    #[tokio::test]
    async fn the_second_turns_ids_are_the_session_unique_ones() {
        let (turn_audio, observer) = observed();
        let mut reader = ReaderHarness::ready(Some(turn_audio)).await;
        for _ in 0..2 {
            reader.send(hypothesis(1, true)).await;
            reader.send(one_second_of_turn_audio(1)).await;
        }
        reader.stop().await;

        let turn = |segment_id| {
            [
                TurnAudioArrival::Final { segment_id },
                TurnAudioArrival::TurnAudio {
                    segment_id,
                    final_segments: 1,
                    samples: 16_000,
                    speech_ms: 600,
                    playback_overlap: false,
                },
            ]
        };
        assert_eq!(observer.arrivals(), [turn(1), turn(2)].concat());
    }

    #[tokio::test]
    async fn an_observed_handle_still_offers_the_turns_audio_and_taking_it_reports_nothing() {
        let (turn_audio, observer) = observed();
        let mut reader = ReaderHarness::ready(Some(turn_audio.clone())).await;
        reader.send(hypothesis(4, true)).await;
        reader.send(one_second_of_turn_audio(4)).await;
        observer.wait_for(2).await;
        let before = observer.arrivals().len();

        let taken = tokio::time::timeout(
            READER_TIMEOUT,
            turn_audio.take(READER_SESSION, 4, CancellationToken::new()),
        )
        .await
        .expect("turn audio timeout")
        .expect("the turn's audio");
        assert_eq!(taken.samples.len(), 16_000);
        assert_eq!(observer.arrivals().len(), before);
        reader.stop().await;
        assert_eq!(observer.arrivals().len(), before);
    }

    #[tokio::test]
    async fn a_reader_that_is_no_longer_the_current_run_reports_nothing() {
        let (turn_audio, observer) = observed();
        let mut earlier = TurnAudioCollector::begin(turn_audio.clone(), READER_SESSION);
        let mut newer = TurnAudioCollector::begin(turn_audio.clone(), READER_SESSION);
        assert_eq!(observer.sessions(), 2);

        // The earlier reader outlived its stop and still reads frames.
        earlier
            .hypothesis(&RecognitionHypothesis::partial(1, "hel"))
            .unwrap();
        earlier
            .hypothesis(&RecognitionHypothesis::engine_final(1, "hello"))
            .unwrap();
        earlier
            .turn_audio(&SidecarTurnAudioFrame {
                session_id: READER_SESSION,
                segment_id: 1,
                final_segments: 1,
                playback_overlap: false,
                samples: vec![1_000; 16_000],
            })
            .unwrap();
        assert_eq!(observer.arrivals(), []);

        // The current reader still reports.
        newer
            .hypothesis(&RecognitionHypothesis::engine_final(1, "hello"))
            .unwrap();
        assert_eq!(
            observer.arrivals(),
            [TurnAudioArrival::Final { segment_id: 1 }]
        );
    }

    #[tokio::test]
    async fn turn_audio_is_dropped_when_the_reader_stops() {
        let turn_audio = SidecarTurnAudio::new();
        let mut reader = ReaderHarness::ready(Some(turn_audio.clone())).await;
        reader.send(hypothesis(3, true)).await;
        reader.send(turn_audio_for(3, vec![1])).await;
        assert_eq!(reader.next_final().await, 3);
        reader.stop().await;

        // Not cancelled: an ended session answers at once rather than waiting.
        let taken = tokio::time::timeout(
            READER_TIMEOUT,
            turn_audio.take(READER_SESSION, 3, CancellationToken::new()),
        )
        .await
        .expect("a take outlived its session");
        assert_eq!(taken, None);
    }

    #[tokio::test]
    async fn turn_audio_for_another_session_is_fatal() {
        let turn_audio = SidecarTurnAudio::new();
        let mut reader = ReaderHarness::ready(Some(turn_audio.clone())).await;
        reader
            .send(SidecarFrame::turn_audio(SidecarTurnAudioFrame {
                session_id: SessionId::new(2),
                segment_id: 3,
                final_segments: 1,
                playback_overlap: false,
                samples: vec![1],
            }))
            .await;
        assert!(matches!(
            reader.next_supervisor_event().await,
            SupervisorEvent::Fatal(error)
                if error.message() == "voice sidecar session identity mismatch"
        ));
        reader.stop().await;
        assert_eq!(answer_now(&turn_audio, 3), Some(None));
    }

    #[tokio::test]
    async fn fatal_event_wins_a_simultaneous_cancellation() {
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg("sleep 60")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (sender, mut receiver) = mpsc::unbounded_channel();
        sender
            .send(SupervisorEvent::Fatal(AdapterError::new(
                "deterministic fatal failure",
            )))
            .unwrap();
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        let (outcome, child_reaped, shutdown_requested) =
            wait_for_supervision_outcome(&mut child, &mut receiver, &cancellation).await;

        assert_eq!(outcome.message(), "deterministic fatal failure");
        assert!(!child_reaped);
        assert!(!shutdown_requested);
        child.kill().await.unwrap();
    }

    #[tokio::test]
    async fn graceful_shutdown_preserves_a_fatal_event() {
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg("sleep 60")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (event_sender, mut event_receiver) = mpsc::unbounded_channel();
        event_sender
            .send(SupervisorEvent::Fatal(AdapterError::new(
                "fatal during shutdown",
            )))
            .unwrap();
        let (control_sender, _control_receiver) = mpsc::channel(1);
        let shared = Arc::new(SessionShared::new(SessionId::new(1)));

        let result =
            graceful_shutdown(&mut child, &mut event_receiver, &control_sender, &shared).await;

        assert_eq!(result.unwrap_err().message(), "fatal during shutdown");
        child.kill().await.unwrap();
    }

    #[tokio::test]
    async fn graceful_shutdown_rejects_a_nonzero_process_exit() {
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg("exit 7")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (_event_sender, mut event_receiver) = mpsc::unbounded_channel();
        let (control_sender, _control_receiver) = mpsc::channel(1);
        let shared = Arc::new(SessionShared::new(SessionId::new(1)));

        let result =
            graceful_shutdown(&mut child, &mut event_receiver, &control_sender, &shared).await;

        assert_eq!(
            result.unwrap_err().message(),
            "voice sidecar process exited unsuccessfully during shutdown"
        );
    }

    #[tokio::test]
    async fn writing_ack_waiters_are_released_by_cancel_flush_and_shutdown_cleanup() {
        let cancelled = Arc::new(SessionShared::new(SessionId::new(1)));
        let cancelled_identity = test_identity(1);
        let cancelled_operation = register_writing_media(&cancelled, cancelled_identity).await;
        let cancelled_wait = wait_for_write(cancelled.resolve_media(cancelled_identity).unwrap());
        cancelled.cancel_media(cancelled_operation);
        notified(cancelled_wait).await;
        let cancelled_finish_wait =
            wait_for_write(cancelled.resolve_media(cancelled_identity).unwrap());
        cancelled.finish_media_write(cancelled_operation).unwrap();
        notified(cancelled_finish_wait).await;
        assert!(matches!(
            cancelled.resolve_media(cancelled_identity).unwrap(),
            ResolveMedia::Complete
        ));

        let flushed = Arc::new(SessionShared::new(SessionId::new(2)));
        let flushed_identity = test_identity(2);
        let _flushed_operation = register_writing_media(&flushed, flushed_identity).await;
        let flushed_wait = wait_for_write(flushed.resolve_media(flushed_identity).unwrap());
        let _flush = flushed
            .register_flush(flushed_identity.generation_id)
            .unwrap();
        notified(flushed_wait).await;
        let resumed_flush_wait = wait_for_write(flushed.resolve_media(flushed_identity).unwrap());
        flushed.finish_media_write(_flushed_operation).unwrap();
        notified(resumed_flush_wait).await;
        assert!(matches!(
            flushed.resolve_media(flushed_identity).unwrap(),
            ResolveMedia::Complete
        ));

        let shutdown = Arc::new(SessionShared::new(SessionId::new(3)));
        let shutdown_identity = test_identity(3);
        let _shutdown_operation = register_writing_media(&shutdown, shutdown_identity).await;
        let shutdown_wait = wait_for_write(shutdown.resolve_media(shutdown_identity).unwrap());
        shutdown.fail(AdapterError::new("test shutdown"));
        notified(shutdown_wait).await;
        assert!(shutdown.resolve_media(shutdown_identity).is_err());
    }

    #[tokio::test]
    async fn accepted_observed_while_writing_survives_covering_flush_and_resolver_continues() {
        let shared = Arc::new(SessionShared::new(SessionId::new(4)));
        let identity = test_identity(4);
        let (operation_id, accepted) =
            register_writing_media_with_completion(&shared, identity).await;
        let resolver_shared = Arc::clone(&shared);
        let resolver = tokio::spawn(async move {
            resolve_media_ack(&resolver_shared, identity, &CancellationToken::new()).await
        });
        wait_for_acknowledgement_observation(&shared, identity).await;

        let (flush_operation_id, flushed) = shared.register_flush(identity.generation_id).unwrap();
        shared.finish_media_write(operation_id).unwrap();
        resolver.await.unwrap().unwrap();
        assert_eq!(
            accepted.await.unwrap().unwrap().state(),
            PlaybackState::Accepted
        );

        shared
            .resolve_flush(identity.generation_id, flush_operation_id)
            .unwrap();
        assert_eq!(
            flushed.await.unwrap().unwrap().state(),
            PlaybackState::Flushed
        );

        let next_identity = test_identity(5);
        let (next_operation_id, next_accepted) =
            register_writing_media_with_completion(&shared, next_identity).await;
        let next_resolver_shared = Arc::clone(&shared);
        let next_resolver = tokio::spawn(async move {
            resolve_media_ack(
                &next_resolver_shared,
                next_identity,
                &CancellationToken::new(),
            )
            .await
        });
        wait_for_acknowledgement_observation(&shared, next_identity).await;
        shared.finish_media_write(next_operation_id).unwrap();
        next_resolver.await.unwrap().unwrap();
        assert_eq!(
            next_accepted.await.unwrap().unwrap().state(),
            PlaybackState::Accepted
        );
        let state = shared.state.lock().expect("sidecar state lock poisoned");
        let next_operation = state
            .media_operations
            .iter()
            .find(|operation| operation.identity == next_identity)
            .expect("accepted operation remains until rendered");
        assert!(!next_operation.acknowledgement_observed);
    }

    #[tokio::test]
    async fn accepted_media_retains_budget_until_rendered() {
        let shared = Arc::new(SessionShared::new(SessionId::new(6)));
        let identity = test_identity(6);
        let budget = Arc::new(MediaBudget::new());
        let capacity = Arc::new(Semaphore::new(1));
        let frame_permit = capacity.acquire_owned().await.unwrap();
        let cancellation = CancellationToken::new();
        let reservation = budget
            .reserve(1, frame_permit, &cancellation, &cancellation)
            .await
            .unwrap();
        let (completion, accepted) = oneshot::channel();
        let operation_id = shared
            .register_media(identity, completion, reservation)
            .unwrap();
        assert!(shared.begin_media_write(operation_id));
        shared.finish_media_write(operation_id).unwrap();
        assert!(matches!(
            shared.resolve_media(identity).unwrap(),
            ResolveMedia::Complete
        ));
        assert_eq!(
            accepted.await.unwrap().unwrap().state(),
            PlaybackState::Accepted
        );
        assert_eq!(
            *budget
                .used_nanos
                .lock()
                .expect("media budget lock poisoned"),
            1
        );

        assert!(shared.resolve_render(identity).unwrap());
        assert_eq!(
            *budget
                .used_nanos
                .lock()
                .expect("media budget lock poisoned"),
            0
        );
    }

    #[test]
    fn cancelled_flush_bookkeeping_never_exceeds_control_capacity() {
        let shared = SessionShared::new(SessionId::new(7));
        for _ in 0..(CONTROL_QUEUE_CAPACITY * 4) {
            let (operation_id, _completion) = shared.register_flush(GenerationId::new(1)).unwrap();
            shared.cancel_flush(operation_id);
        }
        let state = shared.state.lock().expect("sidecar state lock poisoned");
        assert!(state.cancelled_flushes.len() <= CONTROL_QUEUE_CAPACITY);
    }

    async fn register_writing_media(shared: &SessionShared, identity: MediaIdentity) -> u64 {
        register_writing_media_with_completion(shared, identity)
            .await
            .0
    }

    async fn register_writing_media_with_completion(
        shared: &SessionShared,
        identity: MediaIdentity,
    ) -> (
        u64,
        oneshot::Receiver<Result<PlaybackReceipt, AdapterError>>,
    ) {
        let budget = Arc::new(MediaBudget::new());
        let capacity = Arc::new(Semaphore::new(1));
        let frame_permit = capacity.acquire_owned().await.unwrap();
        let cancellation = CancellationToken::new();
        let reservation = budget
            .reserve(1, frame_permit, &cancellation, &cancellation)
            .await
            .unwrap();
        let (completion, receiver) = oneshot::channel();
        let operation_id = shared
            .register_media(identity, completion, reservation)
            .unwrap();
        assert!(shared.begin_media_write(operation_id));
        (operation_id, receiver)
    }

    async fn wait_for_acknowledgement_observation(shared: &SessionShared, identity: MediaIdentity) {
        tokio::time::timeout(Duration::from_millis(100), async {
            loop {
                let observed = shared
                    .state
                    .lock()
                    .expect("sidecar state lock poisoned")
                    .media_operations
                    .iter()
                    .any(|operation| {
                        operation.identity == identity && operation.acknowledgement_observed
                    });
                if observed {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("stdout resolver did not observe media acknowledgement");
    }

    fn test_identity(value: u64) -> MediaIdentity {
        MediaIdentity {
            turn_id: TurnId::new(value),
            generation_id: GenerationId::new(value),
            utterance_id: UtteranceId::new(value),
            sequence: value,
        }
    }

    fn wait_for_write(resolution: ResolveMedia) -> Arc<Notify> {
        match resolution {
            ResolveMedia::WaitForWrite(written) => written,
            ResolveMedia::Complete => panic!("media acknowledgement resolved before write"),
        }
    }

    async fn notified(written: Arc<Notify>) {
        tokio::time::timeout(Duration::from_millis(100), written.notified())
            .await
            .expect("media write waiter was orphaned");
    }
}
