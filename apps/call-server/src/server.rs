//! HTTP routes: create a call, join it, and say the server is up.

use std::collections::{HashMap, VecDeque};
use std::future::IntoFuture;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, ORIGIN};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::agent::{is_usable_conversation_id, RESERVED_BODY_FIELDS};
use crate::call::run_call;
use crate::config::CallServerConfig;
use crate::tickets::{
    random_hex, sha256, AgentGrant, CallGrant, CallSlots, Tickets, TICKET_LIFETIME,
};
use crate::wire::{
    ClientMessage, EndReason, ServerMessage, MAX_AUDIO_MESSAGE_BYTES, PROTOCOL_VERSION,
};

const MAX_REQUEST_BYTES: usize = 64 * 1024;
const MAX_FIELD_BYTES: usize = 256;
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const START_TIMEOUT: Duration = Duration::from_secs(5);
/// Sockets that have not shown a ticket yet.
const MAX_WAITING_SOCKETS: usize = 64;
const STOP_TIMEOUT: Duration = Duration::from_secs(20);

/// Sockets that have not shown a ticket yet. A full room lets go of whoever has waited longest,
/// because an honest page shows its ticket at once and a silent stranger does not.
#[derive(Default)]
struct WaitingRoom(Mutex<VecDeque<CancellationToken>>);

impl WaitingRoom {
    fn enter(&self) -> CancellationToken {
        let mut waiting = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.retain(|one| !one.is_cancelled());
        if waiting.len() >= MAX_WAITING_SOCKETS {
            if let Some(oldest) = waiting.pop_front() {
                oldest.cancel();
            }
        }
        let evicted = CancellationToken::new();
        waiting.push_back(evicted.clone());
        evicted
    }
}

pub struct CallServer {
    listener: TcpListener,
    state: Arc<Shared>,
}

struct Shared {
    config: CallServerConfig,
    service_key: [u8; 32],
    tickets: Tickets,
    slots: Arc<CallSlots>,
    waiting: WaitingRoom,
    agent_client: reqwest::Client,
    stopping: CancellationToken,
    calls: TaskTracker,
}

impl CallServer {
    pub async fn bind(config: CallServerConfig) -> std::io::Result<Self> {
        let listener = TcpListener::bind(config.bind).await?;
        Ok(Self {
            listener,
            state: Arc::new(Shared {
                service_key: sha256(&config.service_key),
                tickets: Tickets::default(),
                slots: Arc::new(CallSlots::new(
                    config.max_calls,
                    config.max_calls_per_subject,
                )),
                waiting: WaitingRoom::default(),
                agent_client: reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .pool_idle_timeout(Duration::from_secs(3))
                    .build()
                    .map_err(std::io::Error::other)?,
                stopping: CancellationToken::new(),
                calls: TaskTracker::new(),
                config,
            }),
        })
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves until `stop` completes, then ends every call and waits for them.
    pub async fn serve(self, stop: impl std::future::Future<Output = ()>) -> std::io::Result<()> {
        let state = self.state;
        let router = Router::new()
            .route(
                "/healthz",
                get(|| async { Json(json!({ "status": "ok" })) }),
            )
            .route("/v1/calls", post(create_call))
            .route("/v1/call", get(join_call))
            .with_state(Arc::clone(&state));
        let sweeper = {
            let state = Arc::clone(&state);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(TICKET_LIFETIME).await;
                    state.tickets.sweep();
                }
            })
        };
        let served = tokio::select! {
            served = axum::serve(self.listener, router).into_future() => served,
            _ = stop => Ok(()),
        };
        sweeper.abort();
        state.stopping.cancel();
        state.calls.close();
        let _ = tokio::time::timeout(STOP_TIMEOUT, state.calls.wait()).await;
        served
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateCall {
    subject: String,
    agent: CreateAgent,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateAgent {
    bearer_token: String,
    #[serde(default)]
    conversation_id: String,
    #[serde(default)]
    body: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    headers: HashMap<String, String>,
}

async fn create_call(State(state): State<Arc<Shared>>, request: Request) -> Response {
    let authorized = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        // Digests are compared, so how long the comparison takes says nothing about the key.
        .is_some_and(|key| sha256(key) == state.service_key);
    if !authorized {
        return refuse(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let body = axum::body::to_bytes(request.into_body(), MAX_REQUEST_BYTES);
    let Ok(Ok(body)) = tokio::time::timeout(READ_TIMEOUT, body).await else {
        return refuse(StatusCode::BAD_REQUEST, "invalid_request");
    };
    // The parser's own message could quote the token, so it is not returned.
    let Ok(request) = serde_json::from_slice::<CreateCall>(&body) else {
        return refuse(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let grant = match grant(request, &state.config) {
        Ok(grant) => grant,
        Err(code) => return refuse(StatusCode::BAD_REQUEST, code),
    };
    let call_id = grant.call_id.clone();
    match state.tickets.issue(grant) {
        Some(ticket) => (
            StatusCode::CREATED,
            [("cache-control", "no-store")],
            Json(json!({
                "call_id": call_id,
                "ticket": ticket,
                "expires_in_ms": TICKET_LIFETIME.as_millis() as u64,
            })),
        )
            .into_response(),
        None => refuse(StatusCode::TOO_MANY_REQUESTS, "too_many_waiting_calls"),
    }
}

fn grant(request: CreateCall, config: &CallServerConfig) -> Result<CallGrant, &'static str> {
    let CreateCall { subject, agent } = request;
    if subject.is_empty() || subject.len() > MAX_FIELD_BYTES {
        return Err("invalid_subject");
    }
    if !is_usable_conversation_id(&agent.conversation_id) {
        return Err("invalid_conversation_id");
    }
    if agent.bearer_token.is_empty() {
        return Err("invalid_bearer_token");
    }
    let mut authorization = HeaderValue::from_str(&format!("Bearer {}", agent.bearer_token))
        .map_err(|_| "invalid_bearer_token")?;
    authorization.set_sensitive(true);
    if RESERVED_BODY_FIELDS
        .iter()
        .any(|field| agent.body.contains_key(*field))
    {
        return Err("reserved_body_field");
    }
    let headers = agent
        .headers
        .into_iter()
        .map(|(name, value)| {
            let name = HeaderName::try_from(name).map_err(|_| "header_not_allowed")?;
            if !config.agent.allowed_headers.contains(&name) {
                return Err("header_not_allowed");
            }
            let value = HeaderValue::from_str(&value).map_err(|_| "invalid_header")?;
            Ok((name, value))
        })
        .collect::<Result<_, _>>()?;
    Ok(CallGrant {
        call_id: random_hex()[..16].to_owned(),
        subject,
        agent: AgentGrant {
            authorization,
            conversation_id: agent.conversation_id,
            body: agent.body,
            headers,
        },
    })
}

fn refuse(status: StatusCode, code: &'static str) -> Response {
    (status, Json(json!({ "error": code }))).into_response()
}

async fn join_call(
    State(state): State<Arc<Shared>>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let allowed = headers
        .get(ORIGIN)
        .and_then(|origin| origin.to_str().ok())
        .is_some_and(|origin| state.config.allowed_origins.iter().any(|one| one == origin));
    if !allowed {
        return refuse(StatusCode::FORBIDDEN, "origin_not_allowed");
    }
    upgrade
        .max_message_size(MAX_AUDIO_MESSAGE_BYTES)
        .max_frame_size(MAX_AUDIO_MESSAGE_BYTES)
        .on_upgrade(move |socket| async move {
            // Tracked, so that a stopping server waits for the call to let go of everything.
            let tracked = state.calls.track_future(answer(socket, Arc::clone(&state)));
            tracked.await;
        })
}

async fn answer(mut socket: WebSocket, state: Arc<Shared>) {
    let start = {
        let evicted = state.waiting.enter();
        let _leaves = evicted.clone().drop_guard();
        tokio::select! {
            biased;
            _ = state.stopping.cancelled() => Err(EndReason::ServerStopping),
            _ = evicted.cancelled() => Err(EndReason::Busy),
            start = tokio::time::timeout(START_TIMEOUT, read_start(&mut socket)) => {
                start.unwrap_or(Err(EndReason::Protocol))
            }
        }
    };
    let admitted = start.and_then(|ticket| {
        let grant = state.tickets.redeem(&ticket).ok_or(EndReason::Ticket)?;
        let slot = state.slots.take(&grant.subject).ok_or(EndReason::Busy)?;
        Ok((grant, slot))
    });
    let (grant, slot) = match admitted {
        Ok(admitted) => admitted,
        Err(reason) => return end(socket, reason).await,
    };
    let call_id = grant.call_id.clone();
    let started = std::time::Instant::now();
    eprintln!("call {call_id} started");
    let summary = run_call(
        socket,
        grant,
        &state.config,
        state.agent_client.clone(),
        state.stopping.child_token(),
    )
    .await;
    drop(slot);
    eprintln!(
        "call {call_id} ended reason={:?} turns={} seconds={}",
        summary.reason,
        summary.turns,
        started.elapsed().as_secs()
    );
}

async fn read_start(socket: &mut WebSocket) -> Result<String, EndReason> {
    loop {
        match socket.recv().await {
            Some(Ok(Message::Text(text))) => {
                return match serde_json::from_str(&text) {
                    Ok(ClientMessage::Start { version, .. }) if version != PROTOCOL_VERSION => {
                        Err(EndReason::Version)
                    }
                    Ok(ClientMessage::Start { ticket, .. }) => Ok(ticket),
                    _ => Err(EndReason::Protocol),
                }
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            Some(Ok(_)) => return Err(EndReason::Protocol),
            Some(Err(_)) | None => return Err(EndReason::Network),
        }
    }
}

async fn end(mut socket: WebSocket, reason: EndReason) {
    let send = async {
        if let Ok(text) = serde_json::to_string(&ServerMessage::Ended { reason }) {
            let _ = socket.send(Message::Text(text.into())).await;
        }
        let _ = socket.send(Message::Close(None)).await;
    };
    let _ = tokio::time::timeout(START_TIMEOUT, send).await;
}
