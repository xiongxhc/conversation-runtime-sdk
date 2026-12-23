//! Live recognition on a server that transcribes one uploaded clip at a time.
//!
//! The server has no notion of a stream, so this adapter finds the turns itself: it detects speech,
//! re-sends the clip so far for a draft, and sends the whole clip once more when the person stops.
//! A long turn is cut at a quiet moment and its pieces are joined.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use conversation_protocol::{RuntimeStage, SessionId};
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::credential::{validate_credential_env_name, Credential};
use crate::speech_level::SpeechLevel;
use crate::{
    AdapterError, AdapterFuture, AudioCapture, CaptureEvent, FinalizedUtterance, PcmSampleFormat,
    RecognitionEvent, RecognitionHypothesis, RecognitionStream, SpeechRecognizer,
};

/// The capture format this adapter accepts: 16-bit mono PCM at this rate.
pub const CLIP_RECOGNITION_SAMPLE_RATE_HZ: u32 = 16_000;

const WINDOW_SAMPLES: usize = 1_600;
const WINDOW_MS: u64 = 100;
/// Audio kept from before the first window that counted as speech, so an onset is not clipped.
const PRE_ROLL_WINDOWS: usize = 3;
/// A long turn looks for a quiet window to be cut at for this long before it is cut regardless.
const QUIET_CUT_WINDOWS: usize = 50;
/// A turn that never pauses is ended here, whatever the detector says.
const MAX_CLIPS_PER_TURN: usize = 10;
/// A turn whose audio stops coming for this long, as when a headset is unplugged, is over.
const AUDIO_GAP: Duration = Duration::from_secs(2);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_TRANSCRIPT_BYTES: usize = 16 * 1024;
const EVENT_CAPACITY: usize = 16;

#[derive(Clone, Debug)]
pub struct ClipSpeechRecognitionConfig {
    endpoint: reqwest::Url,
    model: Option<String>,
    language: Option<String>,
    credential_env: Option<String>,
    speech_start_windows: usize,
    final_silence_windows: usize,
    draft_interval: Duration,
    max_clip_windows: usize,
    request_timeout: Duration,
}

impl ClipSpeechRecognitionConfig {
    /// `endpoint` is the API base; requests go to `<endpoint>/audio/transcriptions`.
    pub fn new(endpoint: &str) -> Result<Self, AdapterError> {
        let mut endpoint = reqwest::Url::parse(endpoint)
            .map_err(|_| configuration_error("endpoint is not a valid URL"))?;
        if !matches!(endpoint.scheme(), "http" | "https") || endpoint.host_str().is_none() {
            return Err(configuration_error("endpoint must be an HTTP(S) URL"));
        }
        if !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(configuration_error(
                "endpoint must not carry credentials, a query or a fragment",
            ));
        }
        let path = format!(
            "{}/audio/transcriptions",
            endpoint.path().trim_end_matches('/')
        );
        endpoint.set_path(&path);
        Ok(Self {
            endpoint,
            model: None,
            language: None,
            credential_env: None,
            speech_start_windows: 3,
            final_silence_windows: 6,
            draft_interval: Duration::from_secs(1),
            max_clip_windows: 300,
            request_timeout: Duration::from_secs(30),
        })
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    pub fn with_language(mut self, language: impl Into<String>) -> Self {
        self.language = Some(language.into());
        self
    }

    /// The NAME of an environment variable holding the credential, never its value.
    pub fn with_credential_env(mut self, name: impl Into<String>) -> Result<Self, AdapterError> {
        let name = name.into();
        validate_credential_env_name(&name).map_err(configuration_error)?;
        self.credential_env = Some(name);
        Ok(self)
    }

    /// How much unbroken speech opens a turn and how much silence ends it. Both are measured in
    /// 100 ms windows, so they are rounded up to the next tenth of a second.
    pub fn with_turn_timing(
        mut self,
        speech_start_ms: u64,
        final_silence_ms: u64,
    ) -> Result<Self, AdapterError> {
        if !(100..=1_000).contains(&speech_start_ms) || !(200..=3_000).contains(&final_silence_ms) {
            return Err(configuration_error("turn timing is outside its range"));
        }
        self.speech_start_windows = windows(speech_start_ms);
        self.final_silence_windows = windows(final_silence_ms);
        Ok(self)
    }

    pub fn with_draft_interval(mut self, interval: Duration) -> Result<Self, AdapterError> {
        if !(Duration::from_millis(200)..=Duration::from_secs(10)).contains(&interval) {
            return Err(configuration_error("draft interval is outside its range"));
        }
        self.draft_interval = interval;
        Ok(self)
    }

    /// The longest clip sent in one request.
    pub fn with_max_clip(mut self, longest: Duration) -> Result<Self, AdapterError> {
        if !(Duration::from_secs(6)..=Duration::from_secs(120)).contains(&longest) {
            return Err(configuration_error("clip length is outside its range"));
        }
        self.max_clip_windows = windows(longest.as_millis() as u64);
        Ok(self)
    }

    pub fn with_request_timeout(mut self, timeout: Duration) -> Result<Self, AdapterError> {
        if timeout.is_zero() {
            return Err(configuration_error("request timeout must be non-zero"));
        }
        self.request_timeout = timeout;
        Ok(self)
    }
}

pub struct ClipSpeechRecognizer {
    client: reqwest::Client,
    config: ClipSpeechRecognitionConfig,
    capture: Arc<dyn AudioCapture>,
}

impl ClipSpeechRecognizer {
    pub fn new(config: ClipSpeechRecognitionConfig, capture: Arc<dyn AudioCapture>) -> Self {
        Self {
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                // Shorter than the idle close of the servers this was written against, so a
                // request is rarely written to a connection the server has already dropped.
                .pool_idle_timeout(Duration::from_secs(3))
                .build()
                .expect("clip recognition client configuration is valid"),
            config,
            capture,
        }
    }
}

impl SpeechRecognizer for ClipSpeechRecognizer {
    fn start<'a>(
        &'a self,
        session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, RecognitionStream> {
        Box::pin(async move {
            if let Some(name) = self.config.credential_env.as_deref() {
                Credential::read(name).ok_or_else(credential_error)?;
            }
            let capture = self.capture.start(session_id, cancellation.clone()).await?;
            let (sender, events) = mpsc::channel(EVENT_CAPACITY);
            let worker = Worker::new(self.client.clone(), self.config.clone(), sender);
            let completion = tokio::spawn(async move {
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => {}
                    _ = worker.run(capture) => {}
                }
                Ok(())
            });
            Ok(RecognitionStream { events, completion })
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    /// Nobody is speaking; `clip` holds only the pre-roll.
    Idle,
    /// A turn is being recorded.
    Open,
    /// The person stopped; the final answer is on its way.
    Closing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Purpose {
    Draft,
    /// The first part of a turn that outgrew one clip.
    Part,
    Final,
}

type Request = Pin<Box<dyn Future<Output = Result<String, AdapterError>> + Send>>;

/// The consumer went away; there is nobody left to recognise for.
struct Closed;

struct Worker {
    client: reqwest::Client,
    config: ClipSpeechRecognitionConfig,
    events: mpsc::Sender<Result<RecognitionEvent, AdapterError>>,
    level: SpeechLevel,
    phase: Phase,
    /// Samples short of a whole window.
    pending: Vec<i16>,
    clip: VecDeque<Vec<i16>>,
    /// Text of the parts already cut from this turn.
    joined: String,
    parts: usize,
    /// Whether `clip` holds any speech. After a cut it may hold only the silence that ends the turn.
    clip_has_speech: bool,
    /// The turn reached its longest length: it is closing and cannot be taken up again.
    full: bool,
    last_audio: Instant,
    speech_run: usize,
    silence_run: usize,
    segment: u64,
    request: Option<(Purpose, Request)>,
    last_draft: Instant,
}

impl Worker {
    fn new(
        client: reqwest::Client,
        config: ClipSpeechRecognitionConfig,
        events: mpsc::Sender<Result<RecognitionEvent, AdapterError>>,
    ) -> Self {
        Self {
            client,
            config,
            events,
            level: SpeechLevel::default(),
            phase: Phase::Idle,
            pending: Vec::with_capacity(WINDOW_SAMPLES),
            clip: VecDeque::new(),
            joined: String::new(),
            parts: 0,
            clip_has_speech: false,
            full: false,
            last_audio: Instant::now(),
            speech_run: 0,
            silence_run: 0,
            segment: 1,
            request: None,
            last_draft: Instant::now(),
        }
    }

    async fn run(mut self, mut capture: mpsc::Receiver<Result<CaptureEvent, AdapterError>>) {
        loop {
            let step = tokio::select! {
                biased;
                _ = self.events.closed() => return,
                answer = poll_request(&mut self.request) => {
                    let (purpose, answer) = answer;
                    self.request = None;
                    self.answered(purpose, answer).await
                }
                event = capture.recv() => match event {
                    Some(Ok(CaptureEvent::Frame(frame))) => {
                        let format = frame.format();
                        if format.sample_rate_hz() != CLIP_RECOGNITION_SAMPLE_RATE_HZ
                            || format.channels() != 1
                            || format.sample_format() != PcmSampleFormat::Signed16LittleEndian
                        {
                            let _ = self
                                .fail("clip recognition needs 16 kHz mono 16-bit audio")
                                .await;
                            return;
                        }
                        self.heard(frame.bytes()).await
                    }
                    Some(Ok(CaptureEvent::Discontinuity { .. })) => self.interrupted().await,
                    Some(Err(error)) => {
                        let _ = self.send(Err(error)).await;
                        return;
                    }
                    None => return,
                },
                _ = tokio::time::sleep_until(self.last_audio + AUDIO_GAP),
                    if self.phase == Phase::Open => self.interrupted().await,
            };
            if step.is_err() {
                return;
            }
        }
    }

    async fn heard(&mut self, bytes: &[u8]) -> Result<(), Closed> {
        self.last_audio = Instant::now();
        for sample in bytes.chunks_exact(2) {
            self.pending
                .push(i16::from_le_bytes([sample[0], sample[1]]));
            if self.pending.len() == WINDOW_SAMPLES {
                let window =
                    std::mem::replace(&mut self.pending, Vec::with_capacity(WINDOW_SAMPLES));
                self.window(window).await?;
            }
        }
        Ok(())
    }

    async fn window(&mut self, window: Vec<i16>) -> Result<(), Closed> {
        let speech = self.level.observe(&window, self.phase == Phase::Open);
        self.speech_run = if speech { self.speech_run + 1 } else { 0 };
        self.silence_run = if speech { 0 } else { self.silence_run + 1 };
        self.clip.push_back(window);
        self.clip_has_speech |= speech;
        match self.phase {
            Phase::Idle => {
                if self.speech_run >= self.config.speech_start_windows {
                    self.open().await?;
                } else {
                    let kept = PRE_ROLL_WINDOWS + self.speech_run;
                    while self.clip.len() > kept {
                        self.clip.pop_front();
                    }
                }
            }
            Phase::Open => {
                self.full = self.parts + 1 >= MAX_CLIPS_PER_TURN
                    && self.clip.len() >= self.config.max_clip_windows;
                if self.full {
                    // What follows belongs to the next turn, which must not repeat this one.
                    self.speech_run = 0;
                }
                if self.full || self.silence_run >= self.config.final_silence_windows {
                    self.close().await?;
                } else {
                    self.cut_or_draft(speech);
                }
            }
            // The person went on before the answer came back. They had not finished, so the
            // turn goes on and the answer to the shorter clip is dropped.
            Phase::Closing => {
                if !self.full && self.speech_run >= self.config.speech_start_windows {
                    if matches!(self.request, Some((Purpose::Final, _))) {
                        self.request = None;
                    }
                    self.open().await?;
                }
            }
        }
        Ok(())
    }

    async fn open(&mut self) -> Result<(), Closed> {
        self.phase = Phase::Open;
        self.last_draft = Instant::now();
        self.send(Ok(RecognitionEvent::SpeechStarted)).await
    }

    async fn close(&mut self) -> Result<(), Closed> {
        self.phase = Phase::Closing;
        self.send(Ok(RecognitionEvent::SpeechEnded)).await?;
        // A part still being recognised comes first; its answer leads here again.
        if matches!(self.request, Some((Purpose::Part, _))) {
            return Ok(());
        }
        self.finish().await
    }

    async fn finish(&mut self) -> Result<(), Closed> {
        if self.clip_has_speech {
            self.ask(Purpose::Final);
            return Ok(());
        }
        let text = std::mem::take(&mut self.joined);
        self.conclude(text).await
    }

    fn cut_or_draft(&mut self, speech: bool) {
        let limit = self.config.max_clip_windows;
        let part_out = matches!(self.request, Some((Purpose::Part, _)));
        let long_enough =
            self.clip.len() >= limit || (!speech && self.clip.len() + QUIET_CUT_WINDOWS >= limit);
        if long_enough && !part_out {
            self.ask(Purpose::Part);
            self.clip.clear();
            self.clip_has_speech = false;
            self.parts += 1;
        } else if self.request.is_none()
            && self.clip_has_speech
            && self.last_draft.elapsed() >= self.config.draft_interval
        {
            self.last_draft = Instant::now();
            self.ask(Purpose::Draft);
        }
    }

    /// Sends the clip so far. Replaces a draft that is still out, which is stale by now.
    fn ask(&mut self, purpose: Purpose) {
        let clip = wav(self.clip.iter());
        let client = self.client.clone();
        let config = self.config.clone();
        self.request = Some((
            purpose,
            Box::pin(async move { transcribe(&client, &config, clip).await }),
        ));
    }

    async fn answered(
        &mut self,
        purpose: Purpose,
        answer: Result<String, AdapterError>,
    ) -> Result<(), Closed> {
        let text = match (purpose, answer) {
            (_, Ok(text)) => text,
            // The next draft or the final replaces it.
            (Purpose::Draft, Err(_)) => return Ok(()),
            (_, Err(error)) => {
                let closing = self.phase == Phase::Closing;
                self.reset_turn();
                if !closing {
                    self.send(Ok(RecognitionEvent::SpeechEnded)).await?;
                }
                return self.send(Err(error)).await;
            }
        };
        match purpose {
            Purpose::Draft => {
                let text = join(&self.joined, &text);
                if self.phase == Phase::Open && !text.is_empty() {
                    self.send(Ok(RecognitionEvent::Hypothesis(
                        RecognitionHypothesis::partial(self.segment, text),
                    )))
                    .await?;
                }
            }
            Purpose::Part => {
                self.joined = join(&self.joined, &text);
                if self.phase == Phase::Closing {
                    self.finish().await?;
                }
            }
            Purpose::Final => {
                let text = join(&self.joined, &text);
                self.conclude(text).await?;
            }
        }
        Ok(())
    }

    async fn conclude(&mut self, mut text: String) -> Result<(), Closed> {
        truncate(&mut text, MAX_TRANSCRIPT_BYTES);
        self.reset_turn();
        // The detector also opens on a cough or a door. No words means no turn.
        if text.is_empty() {
            return Ok(());
        }
        let segment = self.segment;
        self.segment += 1;
        let event =
            FinalizedUtterance::new(segment, text).map(RecognitionEvent::FinalizedUtterance);
        self.send(event).await
    }

    /// Audio was lost or the microphone was muted. What was heard so far is still answered.
    async fn interrupted(&mut self) -> Result<(), Closed> {
        self.pending.clear();
        self.level.reset();
        self.speech_run = 0;
        match self.phase {
            Phase::Idle => self.clip.clear(),
            Phase::Open => self.close().await?,
            Phase::Closing => {}
        }
        Ok(())
    }

    fn reset_turn(&mut self) {
        self.phase = Phase::Idle;
        self.joined.clear();
        self.parts = 0;
        self.full = false;
        self.clip_has_speech = self.speech_run > 0;
        self.request = None;
        // Windows heard since the turn closed may be the start of the next one.
        let kept = PRE_ROLL_WINDOWS + self.speech_run;
        while self.clip.len() > kept {
            self.clip.pop_front();
        }
    }

    async fn fail(&mut self, message: &'static str) -> Result<(), Closed> {
        self.send(Err(recognition_error(message))).await
    }

    async fn send(&mut self, event: Result<RecognitionEvent, AdapterError>) -> Result<(), Closed> {
        self.events.send(event).await.map_err(|_| Closed)
    }
}

async fn poll_request(
    request: &mut Option<(Purpose, Request)>,
) -> (Purpose, Result<String, AdapterError>) {
    match request {
        Some((purpose, request)) => (*purpose, request.await),
        None => std::future::pending().await,
    }
}

#[derive(Deserialize)]
struct Transcription {
    text: String,
}

/// Transcribing a clip changes nothing on the server, so a request that never got an answer is
/// sent once more.
async fn transcribe(
    client: &reqwest::Client,
    config: &ClipSpeechRecognitionConfig,
    clip: Vec<u8>,
) -> Result<String, AdapterError> {
    let exchange = async {
        let response = match send_clip(client, config, clip.clone()).await? {
            Some(response) => response,
            None => send_clip(client, config, clip)
                .await?
                .ok_or_else(|| recognition_error("speech recognition request failed"))?,
        };
        read_transcription(response).await
    };
    tokio::time::timeout(config.request_timeout, exchange)
        .await
        .map_err(|_| recognition_error("speech recognition timed out"))?
}

/// `None` when the connection failed before any answer.
async fn send_clip(
    client: &reqwest::Client,
    config: &ClipSpeechRecognitionConfig,
    clip: Vec<u8>,
) -> Result<Option<reqwest::Response>, AdapterError> {
    let file = reqwest::multipart::Part::bytes(clip)
        .file_name("speech.wav")
        .mime_str("audio/wav")
        .map_err(|_| recognition_error("speech recognition request failed"))?;
    let mut form = reqwest::multipart::Form::new()
        .part("file", file)
        .text("response_format", "json");
    if let Some(model) = &config.model {
        form = form.text("model", model.clone());
    }
    if let Some(language) = &config.language {
        form = form.text("language", language.clone());
    }
    let mut request = client.post(config.endpoint.clone()).multipart(form);
    if let Some(name) = config.credential_env.as_deref() {
        let credential = Credential::read(name).ok_or_else(credential_error)?;
        request = request.bearer_auth(credential.expose());
    }
    let Ok(response) = request.send().await else {
        return Ok(None);
    };
    if !response.status().is_success() {
        return Err(recognition_error(format!(
            "speech recognition returned HTTP status {}",
            response.status().as_u16()
        )));
    }
    Ok(Some(response))
}

async fn read_transcription(mut response: reqwest::Response) -> Result<String, AdapterError> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| recognition_error("speech recognition answer could not be read"))?
    {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(recognition_error("speech recognition answer was too large"));
        }
        body.extend_from_slice(&chunk);
    }
    let answer: Transcription = serde_json::from_slice(&body)
        .map_err(|_| recognition_error("speech recognition answer was not valid"))?;
    Ok(answer.text.trim().to_owned())
}

/// Chinese and Japanese are written without spaces, so pieces ending or starting with such a
/// character are joined directly.
fn join(first: &str, second: &str) -> String {
    let spaceless = |character: Option<char>| {
        character.is_some_and(|character| {
            matches!(character as u32, 0x3000..=0x30FF | 0x3400..=0x9FFF | 0xFF00..=0xFFEF)
        })
    };
    let separator = if first.is_empty()
        || second.is_empty()
        || spaceless(first.chars().next_back())
        || spaceless(second.chars().next())
    {
        ""
    } else {
        " "
    };
    format!("{first}{separator}{second}")
}

fn truncate(text: &mut String, max_bytes: usize) {
    if text.len() > max_bytes {
        let mut end = max_bytes;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
}

fn wav<'a>(windows: impl ExactSizeIterator<Item = &'a Vec<i16>>) -> Vec<u8> {
    let data_bytes = windows.len() * WINDOW_SAMPLES * 2;
    let mut wav = Vec::with_capacity(44 + data_bytes);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&CLIP_RECOGNITION_SAMPLE_RATE_HZ.to_le_bytes());
    wav.extend_from_slice(&(CLIP_RECOGNITION_SAMPLE_RATE_HZ * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data_bytes as u32).to_le_bytes());
    for window in windows {
        for sample in window {
            wav.extend_from_slice(&sample.to_le_bytes());
        }
    }
    wav
}

const fn windows(milliseconds: u64) -> usize {
    milliseconds.div_ceil(WINDOW_MS) as usize
}

fn recognition_error(message: impl Into<String>) -> AdapterError {
    AdapterError::new(message).with_stage(RuntimeStage::SpeechRecognizer)
}

fn credential_error() -> AdapterError {
    recognition_error("speech recognition credential is unavailable")
}

fn configuration_error(message: &str) -> AdapterError {
    AdapterError::new(format!(
        "invalid clip speech recognition configuration: {message}"
    ))
}
