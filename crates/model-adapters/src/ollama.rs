use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use conversation_protocol::MAX_HISTORY_BYTES;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::{
    tagged_user_text, AdapterError, GenerationLanguageModel, GenerationLanguageRequest,
    GenerationTextDelta, LanguageModel, LanguageModelRequest,
};

const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:11434";
const DEFAULT_TEMPERATURE: f32 = 0.7;
const STREAM_BUFFER_SIZE: usize = 16;
const GENERATION_STREAM_BUFFER_SIZE: usize = 32;
const MAX_NDJSON_RECORD_BYTES: usize = 64 * 1024;
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_MAX_ASSISTANT_CONTENT_BYTES: usize = 64 * 1024;
const DEFAULT_RESPONSE_START_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_RESPONSE_CHUNK_TIMEOUT: Duration = Duration::from_secs(5);
/// Longer than any model should take to load, so a server that hangs is asked again one day.
const LOAD_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_GENERATION_TOKENS_PER_SPOKEN_SECOND: usize = 4;
/// Window kept for the reply. A turn's reply is capped by its spoken length long before this.
const MAX_REPLY_RESERVE_TOKENS: usize = 1_024;
/// Window kept for everything else that is not history: the system prompt, the guidance, the
/// memories and what the person just said.
const PROMPT_RESERVE_TOKENS: usize = 3_072;
/// Low on purpose: Chinese measured 4.4 bytes a token on a local model, and other scripts are denser.
const MIN_HISTORY_BYTES_PER_TOKEN: usize = 3;
const MIN_HISTORY_BUDGET_BYTES: usize = 4 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OllamaThinkingLevel {
    Low,
    Medium,
    High,
    Max,
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(untagged)]
enum OllamaThinking {
    Boolean(bool),
    Level(OllamaThinkingLevel),
}

#[derive(Clone, Debug)]
pub struct OllamaConfig {
    endpoint: reqwest::Url,
    model: String,
    system_prompt: Option<String>,
    keep_alive: Option<String>,
    thinking: Option<OllamaThinking>,
    temperature: f32,
    seed: Option<u64>,
    num_predict: Option<usize>,
    num_ctx: Option<usize>,
    max_assistant_content_bytes: usize,
    response_start_timeout: Duration,
    response_chunk_timeout: Duration,
}

impl OllamaConfig {
    pub fn new(model: impl Into<String>) -> Result<Self, AdapterError> {
        let model = model.into();
        if model.trim().is_empty() {
            return Err(AdapterError::new(
                "Ollama model identifiers cannot be empty",
            ));
        }
        if model.chars().any(char::is_control) {
            return Err(AdapterError::new(
                "Ollama model identifiers cannot contain control characters",
            ));
        }

        Ok(Self {
            endpoint: reqwest::Url::parse(DEFAULT_ENDPOINT)
                .expect("default Ollama endpoint is valid"),
            model,
            system_prompt: None,
            keep_alive: None,
            thinking: None,
            temperature: DEFAULT_TEMPERATURE,
            seed: None,
            num_predict: None,
            num_ctx: None,
            max_assistant_content_bytes: DEFAULT_MAX_ASSISTANT_CONTENT_BYTES,
            response_start_timeout: DEFAULT_RESPONSE_START_TIMEOUT,
            response_chunk_timeout: DEFAULT_RESPONSE_CHUNK_TIMEOUT,
        })
    }

    pub fn with_endpoint(mut self, endpoint: impl AsRef<str>) -> Result<Self, AdapterError> {
        let endpoint = reqwest::Url::parse(endpoint.as_ref())
            .map_err(|error| AdapterError::new(format!("invalid Ollama endpoint: {error}")))?;
        if !matches!(endpoint.scheme(), "http" | "https") || endpoint.host_str().is_none() {
            return Err(AdapterError::new(
                "Ollama endpoints must be valid HTTP(S) URLs",
            ));
        }

        self.endpoint = endpoint;
        Ok(self)
    }

    pub fn with_system_prompt(mut self, system_prompt: impl Into<String>) -> Self {
        self.system_prompt = Some(system_prompt.into());
        self
    }

    pub fn with_keep_alive(mut self, keep_alive: impl Into<String>) -> Self {
        self.keep_alive = Some(keep_alive.into());
        self
    }

    pub fn with_thinking(mut self, thinking: bool) -> Self {
        self.thinking = Some(OllamaThinking::Boolean(thinking));
        self
    }

    pub fn with_thinking_level(mut self, thinking: OllamaThinkingLevel) -> Self {
        self.thinking = Some(OllamaThinking::Level(thinking));
        self
    }

    pub fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = temperature;
        self
    }

    pub fn with_seed(mut self, seed: u64) -> Self {
        self.seed = Some(seed);
        self
    }

    pub fn with_num_predict(mut self, num_predict: usize) -> Result<Self, AdapterError> {
        if num_predict == 0 {
            return Err(AdapterError::new(
                "Ollama prediction limit must be non-zero",
            ));
        }

        self.num_predict = Some(num_predict);
        Ok(self)
    }

    pub fn with_num_ctx(mut self, num_ctx: usize) -> Result<Self, AdapterError> {
        if num_ctx == 0 {
            return Err(AdapterError::new("Ollama context window must be non-zero"));
        }

        self.num_ctx = Some(num_ctx);
        Ok(self)
    }

    /// How many bytes of history fit the window beside the rest of the prompt and the reply.
    ///
    /// Ollama cuts the oldest messages of a prompt that is too long without saying so, and then
    /// reads the whole prompt again on every turn, so the history has to stay below that point.
    pub fn history_byte_budget(&self) -> usize {
        let Some(num_ctx) = self.num_ctx else {
            return MAX_HISTORY_BYTES;
        };
        let reply = self.num_predict.map_or(MAX_REPLY_RESERVE_TOKENS, |limit| {
            limit.min(MAX_REPLY_RESERVE_TOKENS)
        });
        num_ctx
            .saturating_sub(reply + PROMPT_RESERVE_TOKENS)
            .saturating_mul(MIN_HISTORY_BYTES_PER_TOKEN)
            .clamp(MIN_HISTORY_BUDGET_BYTES, MAX_HISTORY_BYTES)
    }

    pub fn with_max_assistant_content_bytes(
        mut self,
        max_assistant_content_bytes: usize,
    ) -> Result<Self, AdapterError> {
        if max_assistant_content_bytes == 0 {
            return Err(AdapterError::new(
                "Ollama assistant content byte limit must be non-zero",
            ));
        }

        self.max_assistant_content_bytes = max_assistant_content_bytes;
        Ok(self)
    }

    pub fn with_response_start_timeout(
        mut self,
        response_start_timeout: Duration,
    ) -> Result<Self, AdapterError> {
        if response_start_timeout.is_zero() {
            return Err(AdapterError::new(
                "Ollama response start timeout must be non-zero",
            ));
        }
        self.response_start_timeout = response_start_timeout;
        Ok(self)
    }

    pub fn with_response_chunk_timeout(
        mut self,
        response_chunk_timeout: Duration,
    ) -> Result<Self, AdapterError> {
        if response_chunk_timeout.is_zero() {
            return Err(AdapterError::new(
                "Ollama response chunk timeout must be non-zero",
            ));
        }
        self.response_chunk_timeout = response_chunk_timeout;
        Ok(self)
    }
}

#[derive(Clone)]
pub struct OllamaLanguageModel {
    client: reqwest::Client,
    config: OllamaConfig,
    /// A request to load the model is on its way.
    loading: Arc<AtomicBool>,
}

impl OllamaLanguageModel {
    pub fn new(config: OllamaConfig) -> Self {
        Self::with_client(config, reqwest::Client::builder())
    }

    pub fn new_direct(config: OllamaConfig) -> Self {
        Self::with_client(config, reqwest::Client::builder().no_proxy())
    }

    fn with_client(config: OllamaConfig, builder: reqwest::ClientBuilder) -> Self {
        Self {
            client: builder
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("Ollama HTTP client configuration is valid"),
            config,
            loading: Arc::default(),
        }
    }

    /// Asks the server to load the model, apart from any turn.
    ///
    /// Ollama stops loading when the request that needed the model goes away. Someone who says
    /// "hello?" while they wait for the first answer ends their turn, so without this the model
    /// never finishes loading and they never get one.
    fn load(&self) {
        if self.loading.swap(true, Ordering::AcqRel) {
            return;
        }
        let model = self.clone();
        tokio::spawn(async move {
            let request = LoadRequest {
                model: &model.config.model,
                keep_alive: model.config.keep_alive.as_deref(),
                options: LoadOptions {
                    num_ctx: model.config.num_ctx,
                },
            };
            let url = api_url(&model.config.endpoint, "generate");
            // The next turn finds the model loaded, or says what is wrong.
            let sent = model.client.post(url).json(&request).send();
            let _ = tokio::time::timeout(LOAD_TIMEOUT, sent).await;
            model.loading.store(false, Ordering::Release);
        });
    }

    /// One request on its own, such as a check of a model. Giving it up leaves nothing behind.
    pub fn stream_chat(
        &self,
        request: LanguageModelRequest,
        cancellation: CancellationToken,
    ) -> OllamaChatStream {
        self.start_chat(request, cancellation, false)
    }

    fn start_chat(
        &self,
        request: LanguageModelRequest,
        cancellation: CancellationToken,
        in_conversation: bool,
    ) -> OllamaChatStream {
        let (sender, receiver) = mpsc::channel(STREAM_BUFFER_SIZE);
        let (metrics_sender, metrics_receiver) = oneshot::channel();
        let model = self.clone();

        tokio::spawn(async move {
            let running = cancellation.clone();
            match run_chat(model, request, running, &sender, in_conversation).await {
                Ok(ChatOutcome::Completed(metrics)) if !cancellation.is_cancelled() => {
                    let _ = metrics_sender.send(Ok(metrics));
                }
                Ok(ChatOutcome::Completed(_)) | Ok(ChatOutcome::Cancelled) => {
                    let _ = metrics_sender.send(Err(AdapterError::new("Ollama request cancelled")));
                }
                Ok(ChatOutcome::ReceiverClosed) => {
                    let _ = metrics_sender
                        .send(Err(AdapterError::new("Ollama stream receiver closed")));
                }
                Err(error) => {
                    send_error(error.clone(), cancellation, &sender).await;
                    let _ = metrics_sender.send(Err(error));
                }
            }
        });

        OllamaChatStream {
            receiver,
            metrics_receiver,
        }
    }
}

pub struct OllamaChatStream {
    receiver: mpsc::Receiver<Result<String, AdapterError>>,
    metrics_receiver: oneshot::Receiver<Result<OllamaChatMetrics, AdapterError>>,
}

impl OllamaChatStream {
    pub async fn recv_delta(&mut self) -> Option<Result<String, AdapterError>> {
        self.receiver.recv().await
    }

    pub async fn final_metrics(self) -> Result<OllamaChatMetrics, AdapterError> {
        self.metrics_receiver
            .await
            .map_err(|_| AdapterError::new("Ollama stream ended before final metrics"))?
    }

    fn into_delta_receiver(self) -> mpsc::Receiver<Result<String, AdapterError>> {
        self.receiver
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OllamaChatMetrics {
    total_duration_ns: Option<u64>,
    load_duration_ns: Option<u64>,
    prompt_eval_count: Option<u64>,
    prompt_eval_duration_ns: Option<u64>,
    eval_count: Option<u64>,
    eval_duration_ns: Option<u64>,
}

impl OllamaChatMetrics {
    pub const fn total_duration_ns(&self) -> Option<u64> {
        self.total_duration_ns
    }

    pub const fn load_duration_ns(&self) -> Option<u64> {
        self.load_duration_ns
    }

    pub const fn prompt_eval_count(&self) -> Option<u64> {
        self.prompt_eval_count
    }

    pub const fn prompt_eval_duration_ns(&self) -> Option<u64> {
        self.prompt_eval_duration_ns
    }

    pub const fn eval_count(&self) -> Option<u64> {
        self.eval_count
    }

    pub const fn eval_duration_ns(&self) -> Option<u64> {
        self.eval_duration_ns
    }
}

impl LanguageModel for OllamaLanguageModel {
    fn stream(
        &self,
        request: LanguageModelRequest,
        cancellation: CancellationToken,
    ) -> mpsc::Receiver<Result<String, AdapterError>> {
        self.stream_chat(request, cancellation)
            .into_delta_receiver()
    }
}

impl GenerationLanguageModel for OllamaLanguageModel {
    fn stream(
        &self,
        request: GenerationLanguageRequest,
        cancellation: CancellationToken,
    ) -> mpsc::Receiver<Result<GenerationTextDelta, AdapterError>> {
        let (sender, receiver) = mpsc::channel(GENERATION_STREAM_BUFFER_SIZE);
        let turn_id = request.turn_id();
        let generation_id = request.generation_id();
        let language_request =
            match LanguageModelRequest::from_input(turn_id, request.input().clone()) {
                Ok(request) => request,
                Err(error) => {
                    let _ = sender.try_send(Err(error));
                    return receiver;
                }
            };
        let mut deltas = self
            .start_chat(language_request, cancellation.clone(), true)
            .into_delta_receiver();

        tokio::spawn(async move {
            loop {
                let delta = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => {
                        while deltas.recv().await.is_some() {}
                        return;
                    }
                    delta = deltas.recv() => delta,
                };
                let Some(delta) = delta else {
                    return;
                };
                let tagged =
                    delta.map(|delta| GenerationTextDelta::new(turn_id, generation_id, delta));
                let sent = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => {
                        while deltas.recv().await.is_some() {}
                        return;
                    }
                    sent = sender.send(tagged) => sent,
                };
                if sent.is_err() {
                    return;
                }
            }
        });

        receiver
    }

    fn prepare(&self) {
        self.load();
    }
}

async fn run_chat(
    model: OllamaLanguageModel,
    request: LanguageModelRequest,
    cancellation: CancellationToken,
    sender: &mpsc::Sender<Result<String, AdapterError>>,
    in_conversation: bool,
) -> Result<ChatOutcome, AdapterError> {
    let config = &model.config;
    let chat_url = api_url(&config.endpoint, "chat");
    let chat_request = ChatRequest::new(config, request.input())?;
    let response_start_deadline = tokio::time::Instant::now() + config.response_start_timeout;
    // Whoever stops waiting before the answer starts may have waited for the model to load. In a
    // conversation the next turn needs it too.
    let given_up = || {
        if in_conversation {
            model.load();
        }
    };
    let mut response = tokio::select! {
        biased;
        _ = cancellation.cancelled() => {
            given_up();
            return Ok(ChatOutcome::Cancelled);
        }
        result = tokio::time::timeout_at(
            response_start_deadline,
            model.client.post(chat_url).json(&chat_request).send(),
        ) => {
            result
                .map_err(|_| {
                    given_up();
                    AdapterError::new("Ollama response did not start before the timeout")
                })?
                .map_err(|_| AdapterError::new("Ollama request failed"))?
        }
    };

    if !response.status().is_success() {
        return Err(AdapterError::new(format!(
            "Ollama request failed with HTTP status {}",
            response.status().as_u16()
        )));
    }

    let mut parser = NdjsonResponseParser::new();
    let mut assistant_content_bytes = 0;
    let mut response_bytes = 0_usize;
    let mut received_chunk = false;
    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Ok(ChatOutcome::Cancelled),
            result = async {
                if received_chunk {
                    tokio::time::timeout(config.response_chunk_timeout, response.chunk()).await
                } else {
                    tokio::time::timeout_at(response_start_deadline, response.chunk()).await
                }
            } => {
                result
                    .map_err(|_| AdapterError::new(if received_chunk {
                        "Ollama response stalled between chunks"
                    } else {
                        "Ollama response did not start before the timeout"
                    }))?
                    .map_err(|_| AdapterError::new("Ollama response could not be read"))?
            }
        };
        let Some(chunk) = chunk else {
            parser.finish()?;
            return Err(AdapterError::new("Ollama response ended before done: true"));
        };
        received_chunk = true;
        if chunk.len() > MAX_RESPONSE_BYTES.saturating_sub(response_bytes) {
            return Err(AdapterError::new(format!(
                "Ollama response exceeds the maximum size of {MAX_RESPONSE_BYTES} bytes"
            )));
        }
        response_bytes += chunk.len();

        let mut remaining = chunk.as_ref();
        while let Some(response) = parser.next_response(&mut remaining)? {
            let metrics = response.metrics();
            match process_response(
                response,
                &cancellation,
                sender,
                &mut assistant_content_bytes,
                config.max_assistant_content_bytes,
            )
            .await?
            {
                RecordOutcome::Continue => {}
                RecordOutcome::Completed => return Ok(ChatOutcome::Completed(metrics)),
                RecordOutcome::Cancelled => return Ok(ChatOutcome::Cancelled),
                RecordOutcome::ReceiverClosed => return Ok(ChatOutcome::ReceiverClosed),
            }
        }
    }
}

async fn process_response(
    response: ChatResponse,
    cancellation: &CancellationToken,
    sender: &mpsc::Sender<Result<String, AdapterError>>,
    assistant_content_bytes: &mut usize,
    max_assistant_content_bytes: usize,
) -> Result<RecordOutcome, AdapterError> {
    if response.error.is_some() {
        return Err(AdapterError::new("Ollama returned an error"));
    }
    if let Some(content) = response.message.and_then(|message| message.content) {
        if !content.is_empty() {
            if content.len() > max_assistant_content_bytes.saturating_sub(*assistant_content_bytes)
            {
                return Err(AdapterError::new(format!(
                    "Ollama assistant content exceeds the maximum size of {max_assistant_content_bytes} bytes"
                )));
            }
            *assistant_content_bytes += content.len();
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => return Ok(RecordOutcome::Cancelled),
                result = sender.send(Ok(content)) => {
                    if result.is_err() {
                        return Ok(RecordOutcome::ReceiverClosed);
                    }
                }
            }
        }
    }

    if cancellation.is_cancelled() {
        return Ok(RecordOutcome::Cancelled);
    }
    if response.done {
        Ok(RecordOutcome::Completed)
    } else {
        Ok(RecordOutcome::Continue)
    }
}

enum ChatOutcome {
    Completed(OllamaChatMetrics),
    Cancelled,
    ReceiverClosed,
}

enum RecordOutcome {
    Continue,
    Completed,
    Cancelled,
    ReceiverClosed,
}

fn api_url(endpoint: &reqwest::Url, call: &str) -> reqwest::Url {
    let mut url = endpoint.clone();
    let base_path = endpoint.path().trim_end_matches('/');
    url.set_path(&format!("{base_path}/api/{call}"));
    url.set_query(None);
    url.set_fragment(None);
    url
}

async fn send_error(
    error: AdapterError,
    cancellation: CancellationToken,
    sender: &mpsc::Sender<Result<String, AdapterError>>,
) {
    if cancellation.is_cancelled() {
        return;
    }

    tokio::select! {
        biased;
        _ = cancellation.cancelled() => {}
        _ = sender.send(Err(error)) => {}
    }
}

/// A request without a prompt only loads the model. The window has to be the one the chat asks
/// for, or the server loads it a second time.
#[derive(serde::Serialize)]
struct LoadRequest<'a> {
    model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    keep_alive: Option<&'a str>,
    options: LoadOptions,
}

#[derive(serde::Serialize)]
struct LoadOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    num_ctx: Option<usize>,
}

#[derive(serde::Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: Vec<ChatMessage<'a>>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    keep_alive: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    think: Option<OllamaThinking>,
    /// Ollama's own structured-output field: the schema the answer must match. Absent unless
    /// the request asked for one, so an ordinary turn's payload is unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<serde_json::Value>,
    options: ChatOptions,
}

impl<'a> ChatRequest<'a> {
    fn new(
        config: &'a OllamaConfig,
        input: &'a crate::LanguageModelInput,
    ) -> Result<Self, AdapterError> {
        let mut messages = Vec::with_capacity(input.recent_messages().len() + 4);
        match (config.system_prompt.as_deref(), input.runtime_guidance()) {
            (Some(system_prompt), Some(runtime_guidance)) => messages.push(
                ChatMessage::owned_system(format!("{system_prompt}\n\n{runtime_guidance}")),
            ),
            (Some(system_prompt), None) => messages.push(ChatMessage::system(system_prompt)),
            (None, Some(runtime_guidance)) => {
                messages.push(ChatMessage::system(runtime_guidance));
            }
            (None, None) => {}
        }
        for message in input.recent_messages() {
            messages.push(match message.role() {
                conversation_protocol::ConversationRole::User => ChatMessage {
                    role: "user",
                    content: tagged_user_text(message.text(), message.speaker()),
                },
                conversation_protocol::ConversationRole::Assistant => {
                    ChatMessage::assistant(message.text())
                }
                _ => {
                    return Err(AdapterError::new(
                        "conversation history contains an unsupported role",
                    ));
                }
            });
        }
        if !input.memory_items().is_empty() {
            messages.push(ChatMessage::memory(input.memory_items())?);
        }
        // The guidance for this turn goes behind the history, because it changes on almost every
        // turn and the model reads again everything that follows the first change. It goes into the
        // person's message, because some of Ollama's templates drop a system message that is not
        // the first and others move it to the front.
        let said = tagged_user_text(input.transcript(), input.speaker());
        messages.push(ChatMessage {
            role: "user",
            content: match input.turn_guidance() {
                Some(guidance) => Cow::Owned(format!(
                    "(For this reply, not said by the person: {guidance})\n\n{said}"
                )),
                None => said,
            },
        });

        let format = match input.response_schema() {
            Some(schema) => Some(
                serde_json::from_str(schema)
                    .map_err(|_| AdapterError::new("response schema must be JSON"))?,
            ),
            None => None,
        };

        Ok(Self {
            model: &config.model,
            messages,
            stream: true,
            keep_alive: config.keep_alive.as_deref(),
            think: config.thinking,
            format,
            options: ChatOptions {
                temperature: config.temperature,
                seed: config.seed,
                num_predict: resolved_num_predict(config.num_predict, input),
                num_ctx: config.num_ctx,
            },
        })
    }
}

fn resolved_num_predict(
    configured: Option<usize>,
    input: &crate::LanguageModelInput,
) -> Option<usize> {
    let quality_limit = input.quality_decision().map(|decision| {
        usize::from(decision.controls().maximum_spoken_seconds())
            .saturating_mul(MAX_GENERATION_TOKENS_PER_SPOKEN_SECOND)
            .max(1)
    });
    match (configured, quality_limit) {
        (Some(configured), Some(quality_limit)) => Some(configured.min(quality_limit)),
        (configured, quality_limit) => configured.or(quality_limit),
    }
}

#[derive(serde::Serialize)]
struct ChatMessage<'a> {
    role: &'static str,
    content: Cow<'a, str>,
}

impl<'a> ChatMessage<'a> {
    fn system(content: &'a str) -> Self {
        Self {
            role: "system",
            content: Cow::Borrowed(content),
        }
    }

    fn owned_system(content: String) -> Self {
        Self {
            role: "system",
            content: Cow::Owned(content),
        }
    }

    fn assistant(content: &'a str) -> Self {
        Self {
            role: "assistant",
            content: Cow::Borrowed(content),
        }
    }

    fn memory(items: &'a [conversation_protocol::MemoryContextItem]) -> Result<Self, AdapterError> {
        Ok(Self {
            role: "user",
            content: Cow::Owned(crate::language_model::memory_context_content(items)?),
        })
    }
}

#[derive(serde::Serialize)]
struct ChatOptions {
    temperature: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    num_predict: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    num_ctx: Option<usize>,
}

#[derive(serde::Deserialize)]
struct ChatResponse {
    message: Option<ChatResponseMessage>,
    #[serde(default)]
    done: bool,
    error: Option<String>,
    total_duration: Option<u64>,
    load_duration: Option<u64>,
    prompt_eval_count: Option<u64>,
    prompt_eval_duration: Option<u64>,
    eval_count: Option<u64>,
    eval_duration: Option<u64>,
}

impl ChatResponse {
    fn metrics(&self) -> OllamaChatMetrics {
        OllamaChatMetrics {
            total_duration_ns: self.total_duration,
            load_duration_ns: self.load_duration,
            prompt_eval_count: self.prompt_eval_count,
            prompt_eval_duration_ns: self.prompt_eval_duration,
            eval_count: self.eval_count,
            eval_duration_ns: self.eval_duration,
        }
    }
}

#[derive(serde::Deserialize)]
struct ChatResponseMessage {
    content: Option<String>,
}

struct NdjsonResponseParser {
    partial_record: Vec<u8>,
}

impl NdjsonResponseParser {
    fn new() -> Self {
        Self {
            partial_record: Vec::new(),
        }
    }

    fn next_response(
        &mut self,
        remaining: &mut &[u8],
    ) -> Result<Option<ChatResponse>, AdapterError> {
        loop {
            if remaining.is_empty() {
                return Ok(None);
            }

            let chunk = *remaining;
            if let Some(newline) = chunk.iter().position(|byte| *byte == b'\n') {
                let (segment, rest) = chunk.split_at(newline);
                *remaining = &rest[1..];

                if self.partial_record.is_empty() {
                    if let Some(response) = parse_response(segment)? {
                        return Ok(Some(response));
                    }
                } else {
                    self.append_partial(segment)?;
                    let response = parse_response(&self.partial_record)?;
                    self.partial_record.clear();
                    if let Some(response) = response {
                        return Ok(Some(response));
                    }
                }
            } else {
                self.append_partial(chunk)?;
                *remaining = &[];
                return Ok(None);
            }
        }
    }

    fn finish(&self) -> Result<(), AdapterError> {
        if self.partial_record.is_empty() {
            Ok(())
        } else {
            Err(AdapterError::new(
                "Ollama response ended with an unterminated NDJSON record",
            ))
        }
    }

    fn append_partial(&mut self, segment: &[u8]) -> Result<(), AdapterError> {
        if segment.len() > MAX_NDJSON_RECORD_BYTES.saturating_sub(self.partial_record.len()) {
            return Err(record_size_error());
        }

        self.partial_record.extend_from_slice(segment);
        Ok(())
    }
}

fn parse_response(record: &[u8]) -> Result<Option<ChatResponse>, AdapterError> {
    if record.len() > MAX_NDJSON_RECORD_BYTES {
        return Err(record_size_error());
    }

    let record = std::str::from_utf8(record)
        .map_err(|_| AdapterError::new("Ollama response is malformed"))?
        .trim();
    if record.is_empty() {
        return Ok(None);
    }

    serde_json::from_str(record)
        .map(Some)
        .map_err(|_| AdapterError::new("Ollama response is malformed"))
}

fn record_size_error() -> AdapterError {
    AdapterError::new(format!(
        "Ollama response record exceeds the maximum size of {MAX_NDJSON_RECORD_BYTES} bytes"
    ))
}

#[cfg(test)]
mod tests {
    use super::NdjsonResponseParser;

    #[test]
    fn reassembles_a_record_from_explicit_fragments() {
        let mut parser = NdjsonResponseParser::new();
        let mut first_fragment = br#"{"message":{"content":"hel"#.as_slice();

        assert!(parser.next_response(&mut first_fragment).unwrap().is_none());

        let mut second_fragment = b"lo\"},\"done\":false}\n".as_slice();
        let response = parser.next_response(&mut second_fragment).unwrap().unwrap();

        assert_eq!(response.message.unwrap().content.as_deref(), Some("hello"));
        assert!(!response.done);
        parser.finish().unwrap();
    }

    #[test]
    fn processes_completed_records_before_rejecting_an_oversized_partial_record() {
        let mut chunk = String::new();
        for index in 0..8 {
            chunk.push_str(&format!(
                r#"{{"message":{{"content":"{index}"}},"done":false}}"#
            ));
            chunk.push('\n');
        }
        chunk.push_str(&format!(
            r#"{{"message":{{"content":"{}"}},"done":false}}"#,
            "x".repeat(128 * 1024)
        ));

        let mut parser = NdjsonResponseParser::new();
        let mut remaining = chunk.as_bytes();

        for index in 0..8 {
            let response = parser.next_response(&mut remaining).unwrap().unwrap();
            let expected = index.to_string();

            assert_eq!(
                response.message.unwrap().content.as_deref(),
                Some(expected.as_str())
            );
        }

        let error = match parser.next_response(&mut remaining) {
            Err(error) => error,
            Ok(_) => panic!("oversized partial record must fail"),
        };

        assert!(error.message().contains("maximum size"));
    }
}
