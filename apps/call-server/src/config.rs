//! The call server's configuration file. Anything unknown, missing or out of range stops startup.

use std::fmt;
use std::net::SocketAddr;
use std::ops::RangeInclusive;
use std::path::Path;
use std::time::Duration;

use axum::http::HeaderName;
use conversation_model_adapters::{
    ClipSpeechRecognitionConfig, OpenAiCompatibleSpeechConfig, OpenAiCompatibleSpeechDialect,
    OpenAiCompatibleStreamingSpeechConfig,
};
use reqwest::Url;
use serde::Deserialize;

const MAX_CONFIG_BYTES: usize = 64 * 1024;
const MIN_SERVICE_KEY_BYTES: usize = 32;
/// Many servers answer at once and then make the whole sentence before sending any sound, so this
/// is how long one sentence may take and not a gap in a stream.
const SPEECH_STALL: Duration = Duration::from_secs(30);
pub(crate) const CONVERSATION_PLACEHOLDER: &str = "{conversation_id}";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigError(String);

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "invalid call server configuration: {}", self.0)
    }
}

impl std::error::Error for ConfigError {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    schema_version: u32,
    server: Server,
    #[serde(default)]
    limits: Limits,
    recognition: Recognition,
    agent: Agent,
    speech: Speech,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Server {
    bind: SocketAddr,
    /// States that TLS ends in front of this server. Required for any address but loopback.
    #[serde(default)]
    behind_tls_proxy: bool,
    service_key_env: String,
    allowed_origins: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Limits {
    max_calls: usize,
    max_calls_per_subject: usize,
    max_call_seconds: u64,
    idle_seconds: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_calls: 4,
            max_calls_per_subject: 1,
            max_call_seconds: 1_500,
            idle_seconds: 180,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recognition {
    endpoint: String,
    #[serde(default)]
    allow_plain_http: bool,
    model: Option<String>,
    language: Option<String>,
    credential_env: Option<String>,
    #[serde(default = "default_speech_start_ms")]
    speech_start_ms: u64,
    #[serde(default = "default_final_silence_ms")]
    final_silence_ms: u64,
    #[serde(default = "default_draft_interval_ms")]
    draft_interval_ms: u64,
    #[serde(default = "default_max_clip_seconds")]
    max_clip_seconds: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Agent {
    url: String,
    /// Stops a run. Must contain `{conversation_id}`.
    abort_url: Option<String>,
    #[serde(default)]
    allow_plain_http: bool,
    #[serde(default)]
    allowed_headers: Vec<String>,
    #[serde(default)]
    forward_events: Vec<String>,
    /// Said when a turn produced a forwarded event and no words.
    #[serde(default = "default_action_notice")]
    action_notice: String,
    #[serde(default = "default_stall_seconds")]
    stall_seconds: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Speech {
    endpoint: String,
    #[serde(default)]
    allow_plain_http: bool,
    model: String,
    voice: Option<String>,
    speed: Option<f32>,
    instructions: Option<String>,
    credential_env: Option<String>,
}

const fn default_speech_start_ms() -> u64 {
    300
}
const fn default_final_silence_ms() -> u64 {
    600
}
const fn default_draft_interval_ms() -> u64 {
    1_000
}
const fn default_max_clip_seconds() -> u64 {
    30
}
const fn default_stall_seconds() -> u64 {
    60
}
fn default_action_notice() -> String {
    "Please check the screen.".to_owned()
}

/// A checked configuration. Not `Debug`: it holds the service key's digest input.
pub struct CallServerConfig {
    pub(crate) bind: SocketAddr,
    pub(crate) service_key: String,
    pub(crate) allowed_origins: Vec<String>,
    pub(crate) max_calls: usize,
    pub(crate) max_calls_per_subject: usize,
    pub(crate) max_call: Duration,
    pub(crate) idle: Duration,
    pub(crate) speech_start_ms: u64,
    pub(crate) final_silence_ms: u64,
    pub(crate) recognition: ClipSpeechRecognitionConfig,
    pub(crate) agent: AgentConfig,
    pub(crate) speech: OpenAiCompatibleStreamingSpeechConfig,
}

#[derive(Clone)]
pub(crate) struct AgentConfig {
    pub(crate) url: Url,
    pub(crate) abort_url: Option<String>,
    pub(crate) allowed_headers: Vec<HeaderName>,
    pub(crate) forward_events: Vec<String>,
    pub(crate) action_notice: String,
    pub(crate) stall: Duration,
}

impl CallServerConfig {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path)
            .map_err(|_| error("the configuration file could not be read"))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        if text.len() > MAX_CONFIG_BYTES {
            return Err(error("the configuration file is too large"));
        }
        let file: File =
            toml::from_str(text).map_err(|problem| error(problem.message().to_owned()))?;
        if file.schema_version != 1 {
            return Err(error("schema_version must be 1"));
        }

        let server = file.server;
        if !server.bind.ip().is_loopback() && !server.behind_tls_proxy {
            return Err(error(
                "a server.bind address other than loopback needs behind_tls_proxy = true",
            ));
        }
        let service_key = read_secret(&server.service_key_env, "server.service_key_env")?;
        if service_key.len() < MIN_SERVICE_KEY_BYTES {
            return Err(error("the service key must be at least 32 characters"));
        }
        if server.allowed_origins.is_empty() {
            return Err(error(
                "server.allowed_origins must name at least one origin",
            ));
        }
        for origin in &server.allowed_origins {
            let valid =
                Url::parse(origin).is_ok_and(|url| url.origin().ascii_serialization() == *origin);
            if !valid {
                return Err(error(
                    "server.allowed_origins entries must be like https://portal.example",
                ));
            }
        }

        let limits = file.limits;
        within("limits.max_calls", limits.max_calls as u64, 1..=1_000)?;
        within(
            "limits.max_calls_per_subject",
            limits.max_calls_per_subject as u64,
            1..=limits.max_calls as u64,
        )?;
        within(
            "limits.max_call_seconds",
            limits.max_call_seconds,
            30..=14_400,
        )?;
        within("limits.idle_seconds", limits.idle_seconds, 10..=3_600)?;

        let recognition = file.recognition;
        check_url(
            "recognition.endpoint",
            &recognition.endpoint,
            recognition.allow_plain_http,
        )?;
        let mut clip = ClipSpeechRecognitionConfig::new(&recognition.endpoint)
            .and_then(|clip| {
                clip.with_turn_timing(recognition.speech_start_ms, recognition.final_silence_ms)
            })
            .and_then(|clip| {
                clip.with_draft_interval(Duration::from_millis(recognition.draft_interval_ms))
            })
            .and_then(|clip| clip.with_max_clip(Duration::from_secs(recognition.max_clip_seconds)))
            .map_err(adapter_error)?;
        if let Some(model) = recognition.model {
            clip = clip.with_model(model);
        }
        if let Some(language) = recognition.language {
            clip = clip.with_language(language);
        }
        if let Some(name) = recognition.credential_env {
            read_secret(&name, "recognition.credential_env")?;
            clip = clip.with_credential_env(name).map_err(adapter_error)?;
        }

        let agent = file.agent;
        let url = check_url("agent.url", &agent.url, agent.allow_plain_http)?;
        if let Some(abort_url) = &agent.abort_url {
            if !abort_url.contains(CONVERSATION_PLACEHOLDER) {
                return Err(error("agent.abort_url must contain {conversation_id}"));
            }
            let example = abort_url.replace(CONVERSATION_PLACEHOLDER, "example");
            let abort = check_url("agent.abort_url", &example, agent.allow_plain_http)?;
            // The user's token goes to both, so both must be the same server.
            if abort.origin() != url.origin() {
                return Err(error(
                    "agent.abort_url must be on the same server as agent.url",
                ));
            }
        }
        within("agent.stall_seconds", agent.stall_seconds, 5..=600)?;
        if agent.action_notice.trim().is_empty() || agent.action_notice.len() > 512 {
            return Err(error("agent.action_notice must be 1 to 512 bytes"));
        }
        let allowed_headers = agent
            .allowed_headers
            .iter()
            .map(|name| {
                HeaderName::try_from(name.as_str())
                    .ok()
                    .filter(|name| !RESERVED_HEADERS.contains(&name.as_str()))
                    .ok_or_else(|| error("agent.allowed_headers contains an unusable name"))
            })
            .collect::<Result<_, _>>()?;

        let speech = file.speech;
        check_url("speech.endpoint", &speech.endpoint, speech.allow_plain_http)?;
        let mut voice = OpenAiCompatibleSpeechConfig::new(speech.model)
            .and_then(|voice| voice.with_endpoint(&speech.endpoint))
            .map_err(adapter_error)?
            .with_dialect(OpenAiCompatibleSpeechDialect::OpenAi);
        if let Some(name) = speech.voice {
            voice = voice.with_voice(name).map_err(adapter_error)?;
        }
        if let Some(speed) = speech.speed {
            voice = voice.with_speed(speed).map_err(adapter_error)?;
        }
        if let Some(instructions) = speech.instructions {
            voice = voice
                .with_instructions(instructions)
                .map_err(adapter_error)?;
        }
        // The interval belongs to the other dialect and is not sent.
        let mut voice = OpenAiCompatibleStreamingSpeechConfig::new(voice, 1.0)
            .and_then(|voice| voice.with_stall_timeout(SPEECH_STALL))
            .map_err(adapter_error)?;
        if let Some(name) = speech.credential_env {
            read_secret(&name, "speech.credential_env")?;
            voice = voice.with_credential_env(name).map_err(adapter_error)?;
        }

        Ok(Self {
            bind: server.bind,
            service_key,
            allowed_origins: server.allowed_origins,
            max_calls: limits.max_calls,
            max_calls_per_subject: limits.max_calls_per_subject,
            max_call: Duration::from_secs(limits.max_call_seconds),
            idle: Duration::from_secs(limits.idle_seconds),
            speech_start_ms: recognition.speech_start_ms,
            final_silence_ms: recognition.final_silence_ms,
            recognition: clip,
            agent: AgentConfig {
                url,
                abort_url: agent.abort_url,
                allowed_headers,
                forward_events: agent.forward_events,
                action_notice: agent.action_notice,
                stall: Duration::from_secs(agent.stall_seconds),
            },
            speech: voice,
        })
    }
}

/// Headers the server sets itself or that change how a request is routed or framed.
const RESERVED_HEADERS: [&str; 9] = [
    "authorization",
    "accept",
    "connection",
    "content-length",
    "content-type",
    "cookie",
    "host",
    "transfer-encoding",
    "upgrade",
];

fn check_url(field: &str, value: &str, allow_plain_http: bool) -> Result<Url, ConfigError> {
    let url = Url::parse(value).map_err(|_| error(format!("{field} is not a valid URL")))?;
    let loopback = match url.host() {
        Some(host) => match host.to_string().trim_matches(['[', ']']).parse() {
            Ok(address) => std::net::IpAddr::is_loopback(&address),
            Err(_) => host.to_string() == "localhost",
        },
        None => return Err(error(format!("{field} must name a host"))),
    };
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(error(format!(
            "{field} must not carry credentials or a fragment"
        )));
    }
    match url.scheme() {
        "https" => Ok(url),
        "http" if loopback || allow_plain_http => Ok(url),
        "http" => Err(error(format!(
            "{field} uses plain HTTP; use HTTPS or set allow_plain_http = true"
        ))),
        _ => Err(error(format!("{field} must be an HTTP(S) URL"))),
    }
}

fn read_secret(name: &str, field: &str) -> Result<String, ConfigError> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| error(format!("the variable named by {field} is not set")))
}

fn within(field: &str, value: u64, range: RangeInclusive<u64>) -> Result<(), ConfigError> {
    if range.contains(&value) {
        return Ok(());
    }
    Err(error(format!(
        "{field} must be within {}..={}",
        range.start(),
        range.end()
    )))
}

fn error(message: impl Into<String>) -> ConfigError {
    ConfigError(message.into())
}

fn adapter_error(problem: conversation_model_adapters::AdapterError) -> ConfigError {
    ConfigError(problem.message().to_owned())
}
