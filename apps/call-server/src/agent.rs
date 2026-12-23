//! The product's own agent as the runtime's language model.
//!
//! One turn is one `POST` answered with server-sent events. The product keeps the history, so only
//! the new words are sent. An agent run can outlive its connection, so an interrupted turn is
//! aborted by name.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::http::header::{ACCEPT, AUTHORIZATION};
use conversation_model_adapters::{
    AdapterError, GenerationLanguageModel, GenerationLanguageRequest, GenerationTextDelta,
};
use conversation_protocol::RuntimeStage;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::config::{AgentConfig, CONVERSATION_PLACEHOLDER};
use crate::tickets::AgentGrant;
use crate::wire::{Outbound, ServerMessage};

const DELTA_CAPACITY: usize = 32;
const MAX_FRAME_BYTES: usize = 1024 * 1024;
const MAX_FORWARDED_EVENT_BYTES: usize = 64 * 1024;
const MAX_CONVERSATION_ID_BYTES: usize = 256;
/// How long an interrupted turn waits to learn which run it must abort.
const ABORT_GRACE: Duration = Duration::from_secs(3);

/// Request fields the server fills in.
pub(crate) const RESERVED_BODY_FIELDS: [&str; 2] = ["query", "conversationId"];

/// The id becomes one segment of the abort URL, where `.` and `..` would name another path.
pub(crate) fn is_usable_conversation_id(id: &str) -> bool {
    id.len() <= MAX_CONVERSATION_ID_BYTES && id != "." && id != ".."
}

pub(crate) struct AgentModel(Arc<Shared>);

struct Shared {
    client: reqwest::Client,
    config: AgentConfig,
    grant: AgentGrant,
    conversation_id: Mutex<String>,
    /// Held by a turn until its run has ended or been aborted. The next turn waits for it.
    running: tokio::sync::Mutex<()>,
    outbound: mpsc::Sender<Outbound>,
    tasks: TaskTracker,
}

type Deltas = mpsc::Sender<Result<GenerationTextDelta, AdapterError>>;

impl AgentModel {
    pub(crate) fn new(
        client: reqwest::Client,
        config: AgentConfig,
        grant: AgentGrant,
        outbound: mpsc::Sender<Outbound>,
    ) -> Self {
        Self(Arc::new(Shared {
            client,
            config,
            conversation_id: Mutex::new(grant.conversation_id.clone()),
            grant,
            running: tokio::sync::Mutex::new(()),
            outbound,
            tasks: TaskTracker::new(),
        }))
    }

    /// Waits until every turn has ended or been aborted. The runtime must have stopped.
    pub(crate) async fn close(&self) {
        self.0.tasks.close();
        self.0.tasks.wait().await;
    }
}

impl GenerationLanguageModel for AgentModel {
    fn stream(
        &self,
        request: GenerationLanguageRequest,
        cancellation: CancellationToken,
    ) -> mpsc::Receiver<Result<GenerationTextDelta, AdapterError>> {
        let (sender, receiver) = mpsc::channel(DELTA_CAPACITY);
        let shared = Arc::clone(&self.0);
        self.0.tasks.spawn(async move {
            shared.turn(request, cancellation, sender).await;
        });
        receiver
    }
}

impl Shared {
    async fn turn(
        &self,
        request: GenerationLanguageRequest,
        cancellation: CancellationToken,
        deltas: Deltas,
    ) {
        let _running = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return,
            running = self.running.lock() => running,
        };
        let mut turn = Turn {
            deltas: Some(deltas),
            cancellation,
            give_up: None,
        };
        if let Err(error) = self.exchange(&request, &mut turn).await {
            if let Some(deltas) = turn.deltas.take() {
                tokio::select! {
                    biased;
                    _ = turn.cancellation.cancelled() => {}
                    _ = deltas.send(Err(error)) => {}
                }
            }
        }
    }

    async fn exchange(
        &self,
        request: &GenerationLanguageRequest,
        turn: &mut Turn,
    ) -> Result<(), AdapterError> {
        let mut body = self.grant.body.clone();
        body.insert("query".into(), request.transcript().into());
        body.insert("conversationId".into(), self.conversation().into());
        let mut post = self
            .client
            .post(self.config.url.clone())
            .header(ACCEPT, "text/event-stream")
            .header(AUTHORIZATION, self.grant.authorization.clone())
            .json(&body);
        for (name, value) in &self.grant.headers {
            post = post.header(name.clone(), value.clone());
        }

        let stall = self.config.stall;
        // An abort that overtakes its own run would stop nothing, so an interruption waits here.
        let response = match turn.wait(post.send(), stall, true).await {
            Waited::Done(Ok(response)) => response,
            Waited::Done(Err(_)) => return Err(agent_error("the agent request failed")),
            Waited::Stalled => {
                self.abort().await;
                return Err(agent_error("the agent did not answer in time"));
            }
            Waited::Abandoned => {
                self.abort().await;
                return Ok(());
            }
        };
        if !response.status().is_success() {
            return Err(agent_error(format!(
                "the agent returned HTTP status {}",
                response.status().as_u16()
            )));
        }

        let mut frames = Frames {
            response,
            buffer: Vec::new(),
        };
        let mut spoke = false;
        let mut forwarded = false;
        loop {
            // Without an id there is nothing to abort yet; the next events may bring one.
            let unnamed = self.conversation().is_empty();
            let frame = match turn.wait(frames.next(), stall, unnamed).await {
                Waited::Done(frame) => frame?,
                Waited::Stalled => {
                    self.abort().await;
                    return Err(agent_error("the agent stopped answering"));
                }
                Waited::Abandoned => {
                    self.abort().await;
                    return Ok(());
                }
            };
            let Some(frame) = frame else {
                return Err(agent_error("the agent stream ended early"));
            };
            let Ok(Value::Object(frame)) = serde_json::from_slice::<Value>(&frame) else {
                continue;
            };
            let field = |name: &str| frame.get(name).and_then(Value::as_str).unwrap_or_default();
            match field("event") {
                "conversation_bound" => {
                    let id = field("conversation_id");
                    if !id.is_empty() {
                        if !is_usable_conversation_id(id) {
                            return Err(agent_error("the agent sent an unusable conversation id"));
                        }
                        *self
                            .conversation_id
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) = id.to_owned();
                    }
                }
                "message" | "agent_message" => {
                    let delta = field("answer");
                    if !delta.is_empty() {
                        spoke |= !delta.trim().is_empty();
                        turn.say(request, delta).await;
                    }
                }
                "message_end" | "workflow_finished" => {
                    if !spoke && forwarded {
                        turn.say(request, &self.config.action_notice).await;
                    }
                    return Ok(());
                }
                "error" | "aborted" => return Err(agent_error("the agent reported an error")),
                name if self.config.forward_events.iter().any(|event| event == name)
                    && !turn.interrupted() =>
                {
                    forwarded = true;
                    self.forward(Value::Object(frame)).await?;
                }
                _ => {}
            }
        }
    }

    fn conversation(&self) -> String {
        self.conversation_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn forward(&self, event: Value) -> Result<(), AdapterError> {
        if event.to_string().len() > MAX_FORWARDED_EVENT_BYTES {
            return Err(agent_error("an agent event was too large to forward"));
        }
        let _ = self
            .outbound
            .send(Outbound::Message(ServerMessage::AgentEvent { event }))
            .await;
        Ok(())
    }

    async fn abort(&self) {
        let conversation = self.conversation();
        let Some(abort_url) = self.config.abort_url.as_deref() else {
            return;
        };
        if conversation.is_empty() {
            return;
        }
        let encoded: String = conversation
            .bytes()
            .map(|byte| match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    char::from(byte).to_string()
                }
                _ => format!("%{byte:02X}"),
            })
            .collect();
        let mut post = self
            .client
            .post(abort_url.replace(CONVERSATION_PLACEHOLDER, &encoded))
            .header(AUTHORIZATION, self.grant.authorization.clone());
        for (name, value) in &self.grant.headers {
            post = post.header(name.clone(), value.clone());
        }
        let _ = tokio::time::timeout(ABORT_GRACE, post.send()).await;
    }
}

struct Turn {
    /// Dropped as soon as the turn is interrupted, so the runtime never waits for the abort.
    deltas: Option<Deltas>,
    cancellation: CancellationToken,
    /// When an interrupted turn stops waiting, however lively its agent is.
    give_up: Option<Instant>,
}

enum Waited<T> {
    Done(T),
    Stalled,
    /// Interrupted, and there is nothing left to wait for.
    Abandoned,
}

impl Turn {
    fn interrupted(&mut self) -> bool {
        if self.cancellation.is_cancelled()
            || self
                .deltas
                .as_ref()
                .is_some_and(|deltas| deltas.is_closed())
        {
            self.deltas = None;
        }
        self.deltas.is_none()
    }

    /// Waits for `work`. An interrupted turn goes on waiting only when `linger` is set, and then no
    /// longer than the grace period in all.
    async fn wait<T>(
        &mut self,
        work: impl std::future::Future<Output = T>,
        stall: Duration,
        linger: bool,
    ) -> Waited<T> {
        tokio::pin!(work);
        if !self.interrupted() {
            tokio::select! {
                biased;
                _ = self.cancellation.cancelled() => self.deltas = None,
                done = &mut work => return Waited::Done(done),
                _ = tokio::time::sleep(stall) => return Waited::Stalled,
            }
        }
        if !linger {
            return Waited::Abandoned;
        }
        let give_up = *self
            .give_up
            .get_or_insert_with(|| Instant::now() + ABORT_GRACE);
        match tokio::time::timeout_at(give_up, work).await {
            Ok(done) => Waited::Done(done),
            Err(_) => Waited::Abandoned,
        }
    }

    async fn say(&mut self, request: &GenerationLanguageRequest, text: &str) {
        if self.interrupted() {
            return;
        }
        if let Some(deltas) = &self.deltas {
            let delta = GenerationTextDelta::new(request.turn_id(), request.generation_id(), text);
            tokio::select! {
                biased;
                _ = self.cancellation.cancelled() => {}
                _ = deltas.send(Ok(delta)) => {}
            }
        }
    }
}

/// The `data` of each server-sent event. Comments, such as heartbeats, are skipped here but still
/// count as the agent being alive, because `next` reads them from the network.
struct Frames {
    response: reqwest::Response,
    buffer: Vec<u8>,
}

impl Frames {
    /// Safe to drop while waiting: everything read so far stays in `buffer`.
    async fn next(&mut self) -> Result<Option<Vec<u8>>, AdapterError> {
        loop {
            while let Some((end, separator)) = event_end(&self.buffer) {
                let event: Vec<u8> = self.buffer.drain(..end + separator).take(end).collect();
                let data = event_data(&event);
                if !data.is_empty() {
                    return Ok(Some(data));
                }
            }
            if self.buffer.len() > MAX_FRAME_BYTES {
                return Err(agent_error("an agent event was too large"));
            }
            match self.response.chunk().await {
                Ok(Some(chunk)) => self.buffer.extend_from_slice(&chunk),
                Ok(None) => return Ok(None),
                Err(_) => return Err(agent_error("the agent stream failed")),
            }
        }
    }
}

/// Where the first event ends and how long the blank line after it is.
fn event_end(buffer: &[u8]) -> Option<(usize, usize)> {
    let position = |needle: &[u8]| {
        buffer
            .windows(needle.len())
            .position(|window| window == needle)
            .map(|at| (at, needle.len()))
    };
    match (position(b"\n\n"), position(b"\r\n\r\n")) {
        (Some(unix), Some(dos)) => Some(if unix.0 < dos.0 { unix } else { dos }),
        (unix, dos) => unix.or(dos),
    }
}

fn event_data(event: &[u8]) -> Vec<u8> {
    let lines: Vec<&[u8]> = event
        .split(|byte| *byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter_map(|line| line.strip_prefix(b"data:"))
        .map(|data| data.strip_prefix(b" ").unwrap_or(data))
        .collect();
    lines.join(&b'\n')
}

fn agent_error(message: impl Into<String>) -> AdapterError {
    AdapterError::new(message).with_stage(RuntimeStage::LanguageModel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_split_on_either_kind_of_blank_line() {
        assert_eq!(event_end(b"data: a\n\ndata: b"), Some((7, 2)));
        assert_eq!(event_end(b"data: a\r\n\r\ndata: b\n\n"), Some((7, 4)));
        assert_eq!(event_end(b"data: a\n"), None);
    }

    #[test]
    fn data_lines_are_joined_and_comments_are_skipped() {
        assert_eq!(event_data(b": keep-alive"), b"");
        assert_eq!(event_data(b"event: x\r\ndata: {\r\ndata:}"), b"{\n}");
    }
}
