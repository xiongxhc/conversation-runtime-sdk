use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use conversation_protocol::{RuntimeStage, SessionId};
use futures_util::{FutureExt, StreamExt};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::credential::{validate_credential_env_name, Credential};
use crate::{
    AdapterError, AdapterFuture, AudioCapture, AudioFrame, CaptureEvent, FinalizedUtterance,
    PcmFormat, PcmSampleFormat, RecognitionEvent, RecognitionStream, SpeechRecognizer,
};

const SEGMENT_CHANNEL_CAPACITY: usize = 1;
/// Undelivered events the recognizer holds before it stops reading the provider.
const MAX_PENDING_EVENTS: usize = 32;
const DEFAULT_SAMPLE_RATE_HZ: u32 = 24_000;
const MAX_MODEL_BYTES: usize = 256;
const MAX_LANGUAGE_BYTES: usize = 64;
const DEFAULT_RESPONSE_START_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_STALL_TIMEOUT: Duration = Duration::from_secs(5);
/// Real-time capture the recognizer holds beyond its startup window, for bridge jitter.
const STARTUP_CAPTURE_MARGIN: Duration = Duration::from_secs(2);

mod capture_evidence;
mod items;
mod wire;

/// Configuration for the streaming online speech-to-text adapter.
///
/// The endpoint is this adapter's own field rather than the gateway's, and the
/// credential is named, never held: `credential_env` is the *name* of an
/// environment variable the operator sets before the gateway starts. The value
/// is read once per session, kept in a wrapper that cannot be printed, and
/// never reaches a status, a payload field, a command line, or an error.
#[derive(Clone, Debug)]
pub struct OpenAiSpeechRecognitionConfig {
    endpoint: reqwest::Url,
    model: String,
    credential_env: String,
    input_format: PcmFormat,
    response_start_timeout: Duration,
    stall_timeout: Duration,
    language: Option<String>,
    server_vad_threshold: Option<f64>,
}

impl OpenAiSpeechRecognitionConfig {
    pub fn new(
        endpoint: impl AsRef<str>,
        model: impl Into<String>,
        credential_env: impl Into<String>,
    ) -> Result<Self, AdapterError> {
        let model = model.into();
        validate_configured_text(&model, MAX_MODEL_BYTES, "model identifiers")?;

        Ok(Self {
            endpoint: parse_endpoint(endpoint.as_ref())?,
            model,
            credential_env: validate_credential_env(credential_env.into())?,
            input_format: PcmFormat::new(
                DEFAULT_SAMPLE_RATE_HZ,
                1,
                PcmSampleFormat::Signed16LittleEndian,
            )
            .expect("default online speech recognition input format is valid"),
            response_start_timeout: DEFAULT_RESPONSE_START_TIMEOUT,
            stall_timeout: DEFAULT_STALL_TIMEOUT,
            language: None,
            server_vad_threshold: None,
        })
    }

    pub fn with_endpoint(mut self, endpoint: impl AsRef<str>) -> Result<Self, AdapterError> {
        self.endpoint = parse_endpoint(endpoint.as_ref())?;
        Ok(self)
    }

    pub fn with_credential_env(
        mut self,
        credential_env: impl Into<String>,
    ) -> Result<Self, AdapterError> {
        self.credential_env = validate_credential_env(credential_env.into())?;
        Ok(self)
    }

    /// The PCM format this adapter accepts from capture and declares to the
    /// provider. A capture frame in any other format ends the session instead
    /// of being resampled or reinterpreted.
    pub fn with_input_format(mut self, input_format: PcmFormat) -> Self {
        self.input_format = input_format;
        self
    }

    pub fn with_response_start_timeout(
        mut self,
        response_start_timeout: Duration,
    ) -> Result<Self, AdapterError> {
        if response_start_timeout.is_zero()
            || response_start_timeout > DEFAULT_RESPONSE_START_TIMEOUT
        {
            return Err(invalid_config(
                "response start timeout must be positive and at most 30 seconds",
            ));
        }
        self.response_start_timeout = response_start_timeout;
        Ok(self)
    }

    pub fn with_stall_timeout(mut self, stall_timeout: Duration) -> Result<Self, AdapterError> {
        if stall_timeout.is_zero() || stall_timeout > DEFAULT_STALL_TIMEOUT {
            return Err(invalid_config(
                "stall timeout must be positive and at most 5 seconds",
            ));
        }
        self.stall_timeout = stall_timeout;
        Ok(self)
    }

    pub fn with_language(mut self, language: impl Into<String>) -> Result<Self, AdapterError> {
        let language = language.into();
        validate_configured_text(&language, MAX_LANGUAGE_BYTES, "language tags")?;
        self.language = Some(language);
        Ok(self)
    }

    /// Explicit first-profile VAD policy; no private configuration is upgraded
    /// merely by constructing the adapter. Prefix/silence support is deliberately
    /// limited to the documented 300/500 ms profile.
    pub fn with_server_vad(
        mut self,
        threshold: f64,
        prefix_padding_ms: u32,
        silence_duration_ms: u32,
    ) -> Result<Self, AdapterError> {
        if !threshold.is_finite()
            || !(0.0..=1.0).contains(&threshold)
            || prefix_padding_ms != 300
            || silence_duration_ms != 500
        {
            return Err(invalid_config("unsupported server VAD configuration"));
        }
        if self.model == "gpt-realtime-whisper" {
            return Err(invalid_config(
                "configured model does not support server VAD",
            ));
        }
        self.server_vad_threshold = Some(threshold);
        Ok(self)
    }

    pub const fn endpoint(&self) -> &reqwest::Url {
        &self.endpoint
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    /// The NAME of the environment variable holding the credential, never its
    /// value.
    pub fn credential_env(&self) -> &str {
        &self.credential_env
    }

    pub const fn input_format(&self) -> PcmFormat {
        self.input_format
    }
}

/// One authoritative completed utterance carrying an adapter-minted identifier.
///
/// `segment_id` is opaque to the runtime: nothing parses it. It is unique
/// within the session's single recognition epoch. Socket loss terminates that
/// epoch; the adapter does not replay audio or automatically reconnect.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OnlineRecognitionSegment {
    segment_id: String,
    segment_index: u64,
    text: String,
    is_final: bool,
    provider_start_ms: Option<u64>,
    provider_end_ms: Option<u64>,
    capture_evidence: conversation_protocol::UtteranceCaptureEvidence,
}

impl OnlineRecognitionSegment {
    pub fn segment_id(&self) -> &str {
        &self.segment_id
    }

    /// The identifier this segment carries on the runtime recognition port.
    pub const fn segment_index(&self) -> u64 {
        self.segment_index
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub const fn is_final(&self) -> bool {
        self.is_final
    }

    pub const fn provider_start_ms(&self) -> Option<u64> {
        self.provider_start_ms
    }

    pub const fn provider_end_ms(&self) -> Option<u64> {
        self.provider_end_ms
    }

    pub fn capture_evidence(&self) -> &conversation_protocol::UtteranceCaptureEvidence {
        &self.capture_evidence
    }
}

/// Streaming online speech-to-text behind the runtime's recognition port.
///
/// The adapter owns the session's audio path: it starts the supplied capture
/// with the session's own cancellation token, uploads PCM to the provider in
/// bounded frames, and releases ordered authoritative utterances. Audio stays in
/// memory; nothing is written to disk.
pub struct OpenAiSpeechRecognizer {
    config: OpenAiSpeechRecognitionConfig,
    capture: Arc<dyn AudioCapture>,
}

impl OpenAiSpeechRecognizer {
    pub fn new(config: OpenAiSpeechRecognitionConfig, capture: Arc<dyn AudioCapture>) -> Self {
        Self { config, capture }
    }

    /// The stable identifier for one session's segment.
    ///
    /// The value is derived from the session and the segment's index within
    /// it, so a segment identifier minted for one session can never name a
    /// segment of another, and the same index always names the same segment
    /// within its one provider connection. There is no automatic re-establishment.
    pub fn segment_id(session_id: SessionId, segment_index: u64) -> String {
        format!("s{session_id}-seg{segment_index}")
    }

    /// Starts one recognition session and streams segments carrying their
    /// stable identifiers.
    ///
    /// Like [`SpeechRecognizer::start`], the returned stream includes actual
    /// owned completion. Owners cancel and await it; receiver EOF alone is not
    /// proof of cleanup. A full consumer can observe failure through completion.
    pub fn start_segments(
        &self,
        session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'_, RecognitionStream<OnlineRecognitionSegment>> {
        Box::pin(async move {
            let (sender, events) = mpsc::channel(SEGMENT_CHANNEL_CAPACITY);
            let completion = self
                .start_actor(
                    session_id,
                    cancellation,
                    RecognitionOutput::Segments(sender),
                )
                .await?;
            Ok(RecognitionStream { events, completion })
        })
    }

    fn start_actor(
        &self,
        session_id: SessionId,
        cancellation: CancellationToken,
        sender: RecognitionOutput,
    ) -> AdapterFuture<'_, tokio::task::JoinHandle<Result<(), AdapterError>>> {
        let config = self.config.clone();
        let capture = Arc::clone(&self.capture);

        Box::pin(async move {
            if config.server_vad_threshold.is_none() {
                return Err(invalid_config(
                    "explicit server VAD configuration is required",
                ));
            }
            provider_encoding(config.input_format)?;
            let startup_deadline = tokio::time::Instant::now() + config.response_start_timeout;
            let epoch_cancellation = cancellation.child_token();
            let capture_guard = epoch_cancellation.clone().drop_guard();
            let credential = read_credential(&config.credential_env)?;
            let captures = tokio::select! {
                biased;
                _ = epoch_cancellation.cancelled() => return Err(wire::protocol_error("startup cancelled")),
                captures = tokio::time::timeout_at(startup_deadline,capture.start(session_id,epoch_cancellation.clone())) => {
                    captures.map_err(|_|wire::protocol_error("startup deadline expired"))??
                }
            };
            let completion = tokio::spawn(async move {
                // Also cancelled on startup failure, actor failure, task abort,
                // or receiver drop; never cancels the independent parent media.
                let _capture_guard = capture_guard;
                RecognitionSession {
                    config,
                    credential,
                    session_id,
                    cancellation: epoch_cancellation,
                    startup_deadline,
                    sender,
                }
                .run(captures)
                .await
            });

            Ok(completion)
        })
    }
}

impl SpeechRecognizer for OpenAiSpeechRecognizer {
    fn start<'a>(
        &'a self,
        session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, RecognitionStream> {
        Box::pin(async move {
            let (sender, events) = mpsc::channel(SEGMENT_CHANNEL_CAPACITY);
            let completion = self
                .start_actor(session_id, cancellation, RecognitionOutput::Events(sender))
                .await?;
            Ok(RecognitionStream { events, completion })
        })
    }
}

/// Both public ports share the same socket actor; no relay owns an inner task
/// that could be detached if an enclosing cancellation deadline aborts it.
enum RecognitionOutput {
    Segments(mpsc::Sender<Result<OnlineRecognitionSegment, AdapterError>>),
    Events(mpsc::Sender<Result<RecognitionEvent, AdapterError>>),
}

impl RecognitionOutput {
    /// Hands over the oldest pending event. Cancel safe: an event leaves the
    /// queue only once the consumer has room for it.
    async fn deliver(&self, events: &mut VecDeque<PendingEvent>) -> Result<(), ()> {
        match self {
            Self::Segments(sender) => {
                let permit = sender.reserve().await.map_err(|_| ())?;
                if let Some(PendingEvent::Segment(segment)) = events.pop_front() {
                    permit.send(Ok(segment));
                }
            }
            Self::Events(sender) => {
                let permit = sender.reserve().await.map_err(|_| ())?;
                match events.pop_front() {
                    Some(PendingEvent::Activity(event)) => permit.send(Ok(event)),
                    Some(PendingEvent::Segment(segment)) => permit.send(finalized(segment)),
                    None => {}
                }
            }
        }
        Ok(())
    }

    async fn closed(&self) {
        match self {
            Self::Segments(sender) => sender.closed().await,
            Self::Events(sender) => sender.closed().await,
        }
    }

    async fn send_error(&self, error: AdapterError) {
        let _ = match self {
            Self::Segments(sender) => sender.send(Err(error)).await.map_err(|_| ()),
            Self::Events(sender) => sender.send(Err(error)).await.map_err(|_| ()),
        };
    }
}

fn finalized(segment: OnlineRecognitionSegment) -> Result<RecognitionEvent, AdapterError> {
    FinalizedUtterance::new(segment.segment_index, segment.text)
        .and_then(|utterance| utterance.with_capture_evidence(segment.capture_evidence))
        .map(RecognitionEvent::FinalizedUtterance)
}

enum PendingEvent {
    Activity(RecognitionEvent),
    Segment(OnlineRecognitionSegment),
}

/// Events waiting for the consumer, delivered beside capture so a busy consumer
/// does not stop the recognizer from draining audio.
struct Delivery<'a> {
    output: &'a RecognitionOutput,
    stall_timeout: Duration,
    events: VecDeque<PendingEvent>,
    /// When the oldest event must have been taken.
    deadline: tokio::time::Instant,
}

impl<'a> Delivery<'a> {
    fn new(output: &'a RecognitionOutput, stall_timeout: Duration) -> Self {
        Self {
            output,
            stall_timeout,
            events: VecDeque::new(),
            deadline: tokio::time::Instant::now(),
        }
    }

    /// The provider is not read while this is full, so events stay bounded.
    fn has_room(&self) -> bool {
        self.events.len() < MAX_PENDING_EVENTS
    }

    fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    fn push(&mut self, event: PendingEvent) {
        if matches!(
            (self.output, &event),
            (RecognitionOutput::Segments(_), PendingEvent::Activity(_))
        ) {
            return;
        }
        if self.events.is_empty() {
            self.deadline = tokio::time::Instant::now() + self.stall_timeout;
        }
        self.events.push_back(event);
    }

    async fn next(&mut self) -> Result<(), AdapterError> {
        tokio::time::timeout_at(self.deadline, self.output.deliver(&mut self.events))
            .await
            .map_err(|_| wire::protocol_error("event delivery deadline expired"))?
            .map_err(|_| wire::protocol_error("event receiver closed"))?;
        self.deadline = tokio::time::Instant::now() + self.stall_timeout;
        Ok(())
    }
}

struct RecognitionSession {
    config: OpenAiSpeechRecognitionConfig,
    credential: Credential,
    session_id: SessionId,
    cancellation: CancellationToken,
    startup_deadline: tokio::time::Instant,
    sender: RecognitionOutput,
}

impl RecognitionSession {
    async fn run(
        self,
        captures: mpsc::Receiver<Result<CaptureEvent, AdapterError>>,
    ) -> Result<(), AdapterError> {
        let result = tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => return Ok(()),
            _ = self.sender.closed() => return Ok(()),
            result = self.exchange(captures) => result,
        };
        if let Err(error) = result {
            tokio::select! {
                biased;
                _ = self.cancellation.cancelled() => {},
                _ = self.sender.closed() => {},
                _ = tokio::time::sleep(self.config.stall_timeout) => {},
                _ = self.sender.send_error(error.clone().with_stage(RuntimeStage::SpeechRecognizer)) => {},
            }
            return Err(error.with_stage(RuntimeStage::SpeechRecognizer));
        }
        Ok(())
    }

    async fn exchange(
        &self,
        captures: mpsc::Receiver<Result<CaptureEvent, AdapterError>>,
    ) -> Result<(), AdapterError> {
        let mut delivery = Delivery::new(&self.sender, self.config.stall_timeout);
        let result = self.stream(captures, &mut delivery).await;
        // Events recognized before a failure are delivered before it.
        while !delivery.is_empty() && delivery.next().await.is_ok() {}
        result
    }

    async fn stream(
        &self,
        mut captures: mpsc::Receiver<Result<CaptureEvent, AdapterError>>,
        delivery: &mut Delivery<'_>,
    ) -> Result<(), AdapterError> {
        let deadline = self.startup_deadline;
        if tokio::time::Instant::now() >= deadline {
            return Err(wire::protocol_error("startup deadline expired"));
        }
        let mut backlog = CaptureBacklog::new(&self.config)?;
        let mut capture_open = true;
        // Capture keeps flowing while the provider connects; drain it into the bounded backlog so
        // the media hub's small recognition queue does not overflow into a gap at startup.
        let connect =
            tokio::time::timeout_at(deadline, wire::connect(&self.config, &self.credential));
        tokio::pin!(connect);
        let socket = loop {
            tokio::select! {
                biased;
                socket = &mut connect => {
                    break socket.map_err(|_| wire::protocol_error("startup deadline expired"))??;
                }
                event = captures.recv(), if capture_open && backlog.has_room() => {
                    capture_open = backlog.accept(event, self.config.input_format)?;
                }
            }
        };
        let (writer, mut reader) = socket.split();
        let mut outbound = wire::Outbound::new(writer, self.config.stall_timeout);
        let mut items = items::Items::default();
        let mut segment_index = 0_u64;
        loop {
            backlog.feed(&mut outbound)?;
            let finals = items.ready(tokio::time::Instant::now())?;
            if let Some(end) = items.take_owed_end() {
                delivery.push(PendingEvent::Activity(end));
            }
            for completed in finals {
                segment_index = segment_index
                    .checked_add(1)
                    .ok_or_else(|| wire::protocol_error("runtime segment identity exhausted"))?;
                let segment = OnlineRecognitionSegment {
                    segment_id: OpenAiSpeechRecognizer::segment_id(self.session_id, segment_index),
                    segment_index,
                    text: completed.text,
                    is_final: true,
                    provider_start_ms: completed.start_ms,
                    provider_end_ms: completed.end_ms,
                    capture_evidence: completed.capture,
                };
                delivery.push(PendingEvent::Segment(segment));
            }
            if !capture_open && backlog.is_empty() && outbound.is_empty() && delivery.is_empty() {
                return Err(capture_ended());
            }
            let deadline = items.deadline();
            let provider_room = delivery.has_room();
            tokio::select! {
                _ = async {
                    match deadline {
                        Some(deadline) => tokio::time::sleep_until(deadline).await,
                        None => std::future::pending().await,
                    }
                } => {},
                delivered = delivery.next(), if !delivery.is_empty() => delivered?,
                event = captures.recv(), if capture_open && backlog.has_room() => {
                    capture_open = backlog.accept(event, self.config.input_format)?;
                }
                sent = outbound.sent() => { if let Some(frame) = sent? { items.submitted(&frame)?; } }
                event = reader.next(), if provider_room => {
                    match event {
                        Some(Ok(tokio_tungstenite::tungstenite::Message::Ping(_))) => outbound.request_flush(),
                        Some(Ok(tokio_tungstenite::tungstenite::Message::Pong(_))) => {},
                        Some(Ok(tokio_tungstenite::tungstenite::Message::Text(text))) => {
                            // A provider can answer immediately after flush. Harvest
                            // an already-completed send before freezing its offsets;
                            // the persistent future is never restarted when pending.
                            if let Some(sent) = outbound.sent().now_or_never() {
                                if let Some(frame) = sent? { items.submitted(&frame)?; }
                            }
                            let event = wire::parse_json(&text)?;
                            if let Some(activity) = items.apply(&event, tokio::time::Instant::now())? {
                                delivery.push(PendingEvent::Activity(activity));
                            }
                        }
                        _ => return Err(wire::protocol_error("socket closed")),
                    }
                }
            }
        }
    }
}

/// Capture accepted from the media source but not yet queued for the socket. Bounded by audio
/// duration: the startup window (`response_start_timeout`, at most 30 s) plus
/// `STARTUP_CAPTURE_MARGIN`, in bytes of the configured input format. At the only accepted
/// format (24 kHz mono s16le, 48,000 B/s) the default is 32 s = 1,536,000 bytes. When it is full
/// the recognizer stops reading, so an overflow becomes the source's accounted gap. A
/// discontinuity ends this recognition session once it has taken any audio.
struct CaptureBacklog {
    frames: VecDeque<AudioFrame>,
    bytes: usize,
    budget_bytes: usize,
    started: bool,
}

impl CaptureBacklog {
    fn new(config: &OpenAiSpeechRecognitionConfig) -> Result<Self, AdapterError> {
        let bytes_per_second = u128::from(config.input_format.sample_rate_hz())
            * config.input_format.frame_alignment_bytes()? as u128;
        let window = config.response_start_timeout + STARTUP_CAPTURE_MARGIN;
        let budget_bytes = usize::try_from(bytes_per_second * window.as_millis() / 1000)
            .map_err(|_| invalid_config("capture backlog budget overflowed"))?;
        Ok(Self {
            frames: VecDeque::new(),
            bytes: 0,
            budget_bytes,
            started: false,
        })
    }

    fn has_room(&self) -> bool {
        self.bytes < self.budget_bytes
    }

    fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Returns whether capture remains open.
    fn accept(
        &mut self,
        event: Option<Result<CaptureEvent, AdapterError>>,
        format: PcmFormat,
    ) -> Result<bool, AdapterError> {
        match event {
            Some(Ok(CaptureEvent::Frame(frame))) => {
                if frame.format() != format {
                    return Err(unsupported_audio_format());
                }
                self.bytes += frame.bytes().len();
                self.frames.push_back(frame);
                self.started = true;
                Ok(true)
            }
            // A source that reconnects reports its gap to the epoch that follows
            // the one its disconnect ended; that epoch has lost no audio.
            Some(Ok(CaptureEvent::Discontinuity { .. })) if !self.started => Ok(true),
            Some(Ok(CaptureEvent::Discontinuity { .. })) => {
                Err(wire::protocol_error("capture discontinuity"))
            }
            Some(Err(_)) => Err(wire::protocol_error("capture failed")),
            None => Ok(false),
        }
    }

    fn feed(&mut self, outbound: &mut wire::Outbound) -> Result<(), AdapterError> {
        while outbound.has_room() {
            let Some(frame) = self.frames.pop_front() else {
                break;
            };
            self.bytes -= frame.bytes().len();
            outbound.enqueue(frame)?;
        }
        Ok(())
    }
}

fn read_credential(name: &str) -> Result<Credential, AdapterError> {
    Credential::read(name)
        .ok_or_else(|| AdapterError::new("online speech recognition credential is not available"))
}

fn provider_encoding(format: PcmFormat) -> Result<&'static str, AdapterError> {
    if format.sample_format() == PcmSampleFormat::Signed16LittleEndian
        && format.sample_rate_hz() == 24_000
        && format.channels() == 1
    {
        Ok("pcm_s16le")
    } else {
        Err(invalid_config(
            "input format must be 24000 Hz mono signed 16-bit little-endian PCM",
        ))
    }
}

fn parse_endpoint(endpoint: &str) -> Result<reqwest::Url, AdapterError> {
    let endpoint = reqwest::Url::parse(endpoint)
        .map_err(|_| invalid_config("endpoint must be a valid URL"))?;
    let local_ws = endpoint.scheme() == "ws"
        && endpoint
            .host_str()
            .is_some_and(|host| host == "127.0.0.1" || host == "[::1]" || host == "localhost");
    if (endpoint.scheme() != "wss" && !local_ws) || endpoint.host_str().is_none() {
        return Err(invalid_config("endpoint must be WSS or loopback-only WS"));
    }
    if !endpoint.username().is_empty() || endpoint.password().is_some() {
        return Err(invalid_config("endpoint must not carry credentials"));
    }
    if endpoint.fragment().is_some() {
        return Err(invalid_config("endpoint must not carry a fragment"));
    }
    Ok(endpoint)
}

fn validate_credential_env(name: String) -> Result<String, AdapterError> {
    validate_credential_env_name(&name).map_err(invalid_config)?;
    Ok(name)
}

fn validate_configured_text(
    value: &str,
    maximum_bytes: usize,
    subject: &str,
) -> Result<(), AdapterError> {
    if value.trim().is_empty() || value.len() > maximum_bytes || value.chars().any(char::is_control)
    {
        return Err(invalid_config(&format!("{subject} must be bounded text")));
    }
    Ok(())
}

fn invalid_config(detail: &str) -> AdapterError {
    AdapterError::new(format!(
        "invalid online speech recognition configuration: {detail}"
    ))
}

fn transport_failed() -> AdapterError {
    AdapterError::new("online speech recognition transport failed")
}

fn unsupported_audio_format() -> AdapterError {
    AdapterError::new("online speech recognition received an unsupported audio format")
}

fn capture_ended() -> AdapterError {
    AdapterError::new("online speech recognition audio capture ended")
}

#[cfg(test)]
mod tests {
    use conversation_protocol::SessionId;

    #[test]
    fn segment_identifiers_are_unique_per_session_and_index() {
        let first = super::OpenAiSpeechRecognizer::segment_id(SessionId::new(1), 1);

        assert_ne!(
            first,
            super::OpenAiSpeechRecognizer::segment_id(SessionId::new(1), 2)
        );
        assert_ne!(
            first,
            super::OpenAiSpeechRecognizer::segment_id(SessionId::new(2), 1)
        );
    }
}
