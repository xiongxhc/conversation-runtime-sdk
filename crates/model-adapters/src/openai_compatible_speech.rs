use std::net::IpAddr;
use std::pin::Pin;
use std::time::Duration;

use reqwest::redirect::Policy;
use serde::Serialize;
use tokio::time::{Instant, Sleep};
use tokio_util::sync::CancellationToken;

use crate::{
    AdapterError, AdapterFuture, AudioFormat, SpeechRequest, SpeechSynthesizer, SynthesizedAudio,
};

const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:8000/v1";
const DEFAULT_MAX_TEXT_BYTES: usize = 64 * 1024;
const DEFAULT_MAX_AUDIO_BYTES: usize = 16 * 1024 * 1024;
/// Buffered servers synthesize the whole reply before the first audio byte.
const DEFAULT_RESPONSE_START_TIMEOUT: Duration = Duration::from_secs(120);
pub(crate) const DEFAULT_STALL_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct OpenAiCompatibleSpeechConfig {
    endpoint: reqwest::Url,
    model: String,
    voice: Option<String>,
    speed: Option<f32>,
    language: Option<String>,
    instructions: Option<String>,
    max_tokens: Option<usize>,
    repetition_penalty: Option<f32>,
    max_text_bytes: usize,
    max_audio_bytes: usize,
    response_start_timeout: Duration,
    stall_timeout: Duration,
    dialect: OpenAiCompatibleSpeechDialect,
}

/// Which server's `/audio/speech` request fields the body carries.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OpenAiCompatibleSpeechDialect {
    /// mlx-audio: `lang_code`, `instruct`, generation controls and streaming fields.
    #[default]
    MlxAudio,
    /// OpenAI: `instructions` and none of the mlx-audio fields.
    OpenAi,
}

#[derive(Clone, Debug)]
pub struct OpenAiCompatibleSpeechSynthesizer {
    client: reqwest::Client,
    config: OpenAiCompatibleSpeechConfig,
}

impl OpenAiCompatibleSpeechConfig {
    pub fn new(model: impl Into<String>) -> Result<Self, AdapterError> {
        let model = model.into();
        validate_configured_text(&model, "model identifiers")?;

        Ok(Self {
            endpoint: reqwest::Url::parse(DEFAULT_ENDPOINT)
                .expect("default OpenAI-compatible speech endpoint is valid"),
            model,
            voice: None,
            speed: None,
            language: None,
            instructions: None,
            max_tokens: None,
            repetition_penalty: None,
            max_text_bytes: DEFAULT_MAX_TEXT_BYTES,
            max_audio_bytes: DEFAULT_MAX_AUDIO_BYTES,
            response_start_timeout: DEFAULT_RESPONSE_START_TIMEOUT,
            stall_timeout: DEFAULT_STALL_TIMEOUT,
            dialect: OpenAiCompatibleSpeechDialect::MlxAudio,
        })
    }

    pub fn with_endpoint(mut self, endpoint: impl AsRef<str>) -> Result<Self, AdapterError> {
        let endpoint = reqwest::Url::parse(endpoint.as_ref()).map_err(|error| {
            AdapterError::new(format!(
                "invalid OpenAI-compatible speech endpoint: {error}"
            ))
        })?;
        if !matches!(endpoint.scheme(), "http" | "https") || endpoint.host_str().is_none() {
            return Err(AdapterError::new(
                "OpenAI-compatible speech endpoints must be valid HTTP(S) URLs",
            ));
        }

        self.endpoint = endpoint;
        Ok(self)
    }

    pub fn with_voice(mut self, voice: impl Into<String>) -> Result<Self, AdapterError> {
        let voice = voice.into();
        validate_configured_text(&voice, "voice")?;
        self.voice = Some(voice);
        Ok(self)
    }

    pub fn with_speed(mut self, speed: f32) -> Result<Self, AdapterError> {
        if !speed.is_finite() || speed <= 0.0 {
            return Err(configuration_error(
                "speed must be finite and greater than zero",
            ));
        }
        self.speed = Some(speed);
        Ok(self)
    }

    pub fn with_language(mut self, language: impl Into<String>) -> Result<Self, AdapterError> {
        let language = language.into();
        validate_configured_text(&language, "language")?;
        self.language = Some(language);
        Ok(self)
    }

    pub fn with_instructions(
        mut self,
        instructions: impl Into<String>,
    ) -> Result<Self, AdapterError> {
        let instructions = instructions.into();
        validate_configured_text(&instructions, "instructions")?;
        self.instructions = Some(instructions);
        Ok(self)
    }

    pub fn with_max_tokens(mut self, max_tokens: usize) -> Result<Self, AdapterError> {
        self.max_tokens = Some(require_non_zero(max_tokens, "max tokens")?);
        Ok(self)
    }

    pub fn with_repetition_penalty(
        mut self,
        repetition_penalty: f32,
    ) -> Result<Self, AdapterError> {
        if !repetition_penalty.is_finite() || repetition_penalty <= 0.0 {
            return Err(configuration_error(
                "repetition penalty must be finite and greater than zero",
            ));
        }
        self.repetition_penalty = Some(repetition_penalty);
        Ok(self)
    }

    pub fn with_max_text_bytes(mut self, max_text_bytes: usize) -> Result<Self, AdapterError> {
        self.max_text_bytes = require_non_zero(max_text_bytes, "text byte limit")?;
        Ok(self)
    }

    pub fn with_max_audio_bytes(mut self, max_audio_bytes: usize) -> Result<Self, AdapterError> {
        self.max_audio_bytes = require_non_zero(max_audio_bytes, "audio byte limit")?;
        Ok(self)
    }

    /// How long buffered synthesis may take to deliver its first audio byte.
    /// Streaming synthesis has its own limits.
    pub fn with_response_start_timeout(
        mut self,
        response_start_timeout: Duration,
    ) -> Result<Self, AdapterError> {
        if response_start_timeout.is_zero() {
            return Err(configuration_error(
                "response start timeout must be non-zero",
            ));
        }
        self.response_start_timeout = response_start_timeout;
        Ok(self)
    }

    /// How long a started buffered response may pause between reads.
    pub fn with_stall_timeout(mut self, stall_timeout: Duration) -> Result<Self, AdapterError> {
        if stall_timeout.is_zero() {
            return Err(configuration_error("stall timeout must be non-zero"));
        }
        self.stall_timeout = stall_timeout;
        Ok(self)
    }

    pub fn with_dialect(mut self, dialect: OpenAiCompatibleSpeechDialect) -> Self {
        self.dialect = dialect;
        self
    }

    pub(crate) const fn endpoint(&self) -> &reqwest::Url {
        &self.endpoint
    }

    pub(crate) const fn max_text_bytes(&self) -> usize {
        self.max_text_bytes
    }

    pub(crate) const fn max_audio_bytes(&self) -> usize {
        self.max_audio_bytes
    }
}

impl OpenAiCompatibleSpeechSynthesizer {
    pub fn new(config: OpenAiCompatibleSpeechConfig) -> Self {
        Self {
            client: speech_client(&config.endpoint),
            config,
        }
    }
}

impl SpeechSynthesizer for OpenAiCompatibleSpeechSynthesizer {
    fn synthesize<'a>(
        &'a self,
        request: SpeechRequest,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, SynthesizedAudio> {
        Box::pin(async move {
            ensure_not_cancelled(&cancellation)?;
            let result = async {
                validate_speech_text(request.text(), self.config.max_text_bytes)?;

                let payload = OpenAiCompatibleSpeechRequest::buffered(&self.config, request.text());
                let request_future = self
                    .client
                    .post(speech_endpoint(&self.config.endpoint))
                    .json(&payload)
                    .send();
                let start_timeout = tokio::time::sleep(self.config.response_start_timeout);
                tokio::pin!(start_timeout);
                let response = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => return Err(cancelled_error()),
                    response = request_future => response
                        .map_err(|_| AdapterError::new("speech synthesis request failed"))?,
                    _ = &mut start_timeout => return Err(stalled_error()),
                };

                if !response.status().is_success() {
                    return Err(http_error(response.status().as_u16()));
                }

                let bytes = read_audio(
                    response,
                    self.config.max_audio_bytes,
                    start_timeout,
                    self.config.stall_timeout,
                    &cancellation,
                )
                .await?;
                let audio = SynthesizedAudio::new(bytes, AudioFormat::Wav);
                audio.validate().map_err(|_| invalid_wav_error())?;
                Ok(audio)
            }
            .await;

            prioritize_terminal_result(result, &cancellation)
        })
    }
}

#[derive(Serialize)]
pub(crate) struct OpenAiCompatibleSpeechRequest<'a> {
    model: &'a str,
    input: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    voice: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    speed: Option<f32>,
    #[serde(rename = "lang_code", skip_serializing_if = "Option::is_none")]
    language: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instruct: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repetition_penalty: Option<f32>,
    response_format: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    streaming_interval: Option<f32>,
}

impl<'a> OpenAiCompatibleSpeechRequest<'a> {
    fn new(
        config: &'a OpenAiCompatibleSpeechConfig,
        input: &'a str,
        stream: Option<bool>,
        streaming_interval: Option<f32>,
    ) -> Self {
        let request = Self {
            model: &config.model,
            input,
            voice: config.voice.as_deref(),
            speed: config.speed,
            language: None,
            instruct: None,
            instructions: None,
            max_tokens: None,
            repetition_penalty: None,
            response_format: "wav",
            stream: None,
            streaming_interval: None,
        };
        match config.dialect {
            OpenAiCompatibleSpeechDialect::MlxAudio => Self {
                language: config.language.as_deref(),
                instruct: config.instructions.as_deref(),
                max_tokens: config.max_tokens,
                repetition_penalty: config.repetition_penalty,
                stream,
                streaming_interval,
                ..request
            },
            // OpenAI streams `/audio/speech` without a request flag.
            OpenAiCompatibleSpeechDialect::OpenAi => Self {
                instructions: config.instructions.as_deref(),
                ..request
            },
        }
    }

    fn buffered(config: &'a OpenAiCompatibleSpeechConfig, input: &'a str) -> Self {
        Self::new(config, input, None, None)
    }

    pub(crate) fn streaming(
        config: &'a OpenAiCompatibleSpeechConfig,
        input: &'a str,
        streaming_interval: f32,
    ) -> Self {
        Self::new(config, input, Some(true), Some(streaming_interval))
    }
}

/// A loopback endpoint is dialled directly: an environment proxy would carry local
/// speech text off this machine.
pub(crate) fn speech_client(endpoint: &reqwest::Url) -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .redirect(Policy::none())
        // Shorter than the idle close of common speech servers, so a sentence is rarely sent on a
        // connection the server has already dropped.
        .pool_idle_timeout(Duration::from_secs(3));
    let builder = if is_loopback(endpoint) {
        builder.no_proxy()
    } else {
        builder
    };
    builder
        .build()
        .expect("OpenAI-compatible speech client configuration is valid")
}

fn is_loopback(endpoint: &reqwest::Url) -> bool {
    endpoint.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

pub(crate) fn speech_endpoint(endpoint: &reqwest::Url) -> reqwest::Url {
    let mut endpoint = endpoint.clone();
    endpoint.set_query(None);
    endpoint.set_fragment(None);
    let path = endpoint.path().trim_end_matches('/');
    endpoint.set_path(&format!("{path}/audio/speech"));
    endpoint
}

pub(crate) fn validate_speech_text(text: &str, max_text_bytes: usize) -> Result<(), AdapterError> {
    if text.is_empty() {
        return Err(AdapterError::new("speech synthesis text must not be empty"));
    }
    if text.len() > max_text_bytes {
        return Err(AdapterError::new(
            "speech synthesis text exceeded the configured limit",
        ));
    }
    Ok(())
}

async fn read_audio(
    mut response: reqwest::Response,
    max_audio_bytes: usize,
    mut read_timeout: Pin<&mut Sleep>,
    stall_timeout: Duration,
    cancellation: &CancellationToken,
) -> Result<Vec<u8>, AdapterError> {
    let mut bytes = Vec::new();
    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(cancelled_error()),
            chunk = response.chunk() => chunk
                .map_err(|_| AdapterError::new("failed to read speech synthesis output"))?,
            _ = &mut read_timeout => return Err(stalled_error()),
        };
        let Some(chunk) = chunk else {
            break;
        };

        let total_bytes = bytes.len().checked_add(chunk.len()).ok_or_else(|| {
            AdapterError::new("speech synthesis output exceeded the configured limit")
        })?;
        if total_bytes > max_audio_bytes {
            return Err(AdapterError::new(
                "speech synthesis output exceeded the configured limit",
            ));
        }
        bytes.extend_from_slice(&chunk);
        read_timeout.as_mut().reset(Instant::now() + stall_timeout);
    }

    if bytes.is_empty() {
        return Err(AdapterError::new("speech synthesis output was empty"));
    }
    Ok(bytes)
}

fn invalid_wav_error() -> AdapterError {
    AdapterError::new("speech synthesis output was not a valid WAV file")
}

pub(crate) fn http_error(status: u16) -> AdapterError {
    AdapterError::new(format!(
        "speech synthesis request failed with HTTP status {status}"
    ))
}

fn ensure_not_cancelled(cancellation: &CancellationToken) -> Result<(), AdapterError> {
    if cancellation.is_cancelled() {
        return Err(cancelled_error());
    }
    Ok(())
}

fn prioritize_terminal_result<T>(
    result: Result<T, AdapterError>,
    cancellation: &CancellationToken,
) -> Result<T, AdapterError> {
    ensure_not_cancelled(cancellation)?;
    result
}

pub(crate) fn cancelled_error() -> AdapterError {
    AdapterError::new("speech synthesis cancelled")
}

pub(crate) fn stalled_error() -> AdapterError {
    AdapterError::new("speech synthesis response stalled")
}

fn validate_configured_text(value: &str, field: &str) -> Result<(), AdapterError> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err(configuration_error(format!(
            "{field} must be non-empty and contain no control characters"
        )));
    }
    Ok(())
}

fn require_non_zero(value: usize, field: &str) -> Result<usize, AdapterError> {
    if value == 0 {
        return Err(configuration_error(format!("{field} must be non-zero")));
    }
    Ok(value)
}

fn configuration_error(message: impl AsRef<str>) -> AdapterError {
    AdapterError::new(format!(
        "invalid OpenAI-compatible speech configuration: {}",
        message.as_ref()
    ))
}
