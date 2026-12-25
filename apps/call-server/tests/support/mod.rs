use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use conversation_call_server::{CallServer, CallServerConfig};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::{timeout, Instant};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

const ORIGIN: &str = "https://portal.example";
const SERVICE_KEY: &str = "0123456789abcdef0123456789abcdef";
const KEY_ENV: &str = "CALL_SERVER_TEST_KEY";
const PATIENCE: Duration = Duration::from_secs(20);

#[derive(Clone)]
pub struct AgentRequest {
    pub authorization: String,
    pub language: Option<String>,
    pub body: Value,
}

#[derive(Default)]
struct Script {
    spoken: Mutex<Vec<String>>,
    words: Mutex<VecDeque<Option<String>>>,
    agent: Mutex<Vec<AgentRequest>>,
    aborts: Mutex<Vec<String>>,
}

#[derive(Clone)]
pub struct Upstream {
    address: SocketAddr,
    script: Arc<Script>,
}

impl Upstream {
    pub async fn start() -> Self {
        let script = Arc::new(Script::default());
        let router = Router::new()
            .route("/stt/audio/transcriptions", post(transcribe))
            .route("/tts/audio/speech", post(speak))
            .route("/agent/chat", post(chat))
            .route("/agent/chat/{conversation}/abort", post(abort))
            .with_state(Arc::clone(&script));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { address, script }
    }

    /// What the next recognised sentence will be.
    pub fn hear(&self, words: &str) {
        self.script
            .words
            .lock()
            .unwrap()
            .push_back(Some(words.to_owned()));
    }

    pub fn fail_recognition(&self) {
        self.script.words.lock().unwrap().push_back(None);
    }

    pub fn agent_requests(&self) -> Vec<AgentRequest> {
        self.script.agent.lock().unwrap().clone()
    }

    /// The text of each speech request so far.
    pub fn spoken(&self) -> Vec<String> {
        self.script.spoken.lock().unwrap().clone()
    }

    pub fn aborts(&self) -> Vec<String> {
        self.script.aborts.lock().unwrap().clone()
    }

    pub async fn wait_for_abort(&self) {
        timeout(PATIENCE, async {
            while self.aborts().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the agent run was never aborted");
    }
}

async fn transcribe(State(script): State<Arc<Script>>, _clip: Bytes) -> Response {
    match script.words.lock().unwrap().pop_front() {
        Some(Some(text)) => Json(json!({ "text": text })).into_response(),
        Some(None) => (StatusCode::INTERNAL_SERVER_ERROR, "private words").into_response(),
        None => panic!("nothing was expected to be said"),
    }
}

/// 200 ms of 24 kHz sound for any text. A text with "slowly" gets its headers at once and its sound
/// 6 seconds later, as servers do that make a whole sentence before sending any of it.
async fn speak(State(script): State<Arc<Script>>, Json(request): Json<Value>) -> Response {
    assert_eq!(request["response_format"], "wav");
    let input = request["input"].as_str().unwrap().to_owned();
    script.spoken.lock().unwrap().push(input);
    let pcm = [0x10u8, 0x10].repeat(4_800);
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend_from_slice(&24_000u32.to_le_bytes());
    wav.extend_from_slice(&48_000u32.to_le_bytes());
    wav.extend_from_slice(b"\x02\0\x10\0data");
    wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    wav.extend_from_slice(&pcm);
    if !request["input"].as_str().unwrap().contains("slowly") {
        return wav.into_response();
    }
    Body::from_stream(futures_util::stream::once(async move {
        tokio::time::sleep(Duration::from_secs(6)).await;
        Ok::<_, std::convert::Infallible>(wav)
    }))
    .into_response()
}

async fn chat(
    State(script): State<Arc<Script>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let authorization = headers["authorization"].to_str().unwrap().to_owned();
    let conversation = format!(
        "conversation-{}",
        authorization.strip_prefix("Bearer ").unwrap()
    );
    let query = body["query"].as_str().unwrap().to_owned();
    script.agent.lock().unwrap().push(AgentRequest {
        authorization,
        language: headers
            .get("language")
            .map(|value| value.to_str().unwrap().to_owned()),
        body,
    });
    let event = |event: Value| format!("data: {event}\n\n");
    let message = |text: &str| event(json!({ "event": "message", "answer": text }));
    let mut events = vec![
        ": keep-alive\n\n".to_owned(),
        event(json!({ "event": "conversation_bound", "conversation_id": conversation })),
        event(json!({ "event": "node_started", "title": "private" })),
    ];
    let mut endless = false;
    match query.as_str() {
        "tell me a long story" => {
            events.push(message("Once upon a time there was a very long story. "));
            endless = true;
        }
        "think silently" => {}
        "stay unnamed" => {
            events = vec![message("Nobody knows which conversation this is. ")];
            endless = true;
        }
        "send too much" => {
            events.push(event(json!({
                "event": "confirmation_required",
                "proposal_id": "x".repeat(70_000),
            })));
            events.push(event(json!({ "event": "message_end" })));
        }
        "answer in two sentences" => {
            events.push(message("The first sentence is long enough. "));
            events.push(message("The second one follows it."));
            events.push(event(json!({ "event": "message_end" })));
        }
        "cut the stream" => events.push(message("This is ")),
        "report an error" => {
            events.push(event(
                json!({ "event": "error", "message": "private reason" }),
            ));
        }
        "book it" => {
            events.push(event(
                json!({ "event": "confirmation_required", "proposal_id": "p-1" }),
            ));
            events.push(event(json!({ "event": "message_end" })));
        }
        _ => {
            events.push(message("You said "));
            events.push(message(&format!("{query}.")));
            events.push(event(json!({ "event": "message_end" })));
        }
    }
    let head = futures_util::stream::iter(events);
    if query == "think silently" {
        let heartbeats = futures_util::stream::unfold((), |()| async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Some((": keep-alive\n\n".to_owned(), ()))
        });
        let stream = head
            .chain(heartbeats)
            .map(Ok::<_, std::convert::Infallible>);
        return (
            [("content-type", "text/event-stream")],
            Body::from_stream(stream),
        )
            .into_response();
    }
    let more = futures_util::stream::unfold(endless, |endless| async move {
        if !endless {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let text = json!({ "event": "message", "answer": "And then more happened to everyone. " });
        Some((format!("data: {text}\n\n"), true))
    });
    let stream = head.chain(more).map(Ok::<_, std::convert::Infallible>);
    (
        [("content-type", "text/event-stream")],
        Body::from_stream(stream),
    )
        .into_response()
}

async fn abort(State(script): State<Arc<Script>>, Path(conversation): Path<String>) -> StatusCode {
    script.aborts.lock().unwrap().push(conversation);
    StatusCode::OK
}

pub struct World {
    pub upstream: Upstream,
    address: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    server: Option<tokio::task::JoinHandle<()>>,
}

impl World {
    pub async fn start() -> Self {
        Self::start_with("", Upstream::start().await).await
    }

    pub async fn start_with(limits: &str, upstream: Upstream) -> Self {
        std::env::set_var(KEY_ENV, SERVICE_KEY);
        let upstream_address = upstream.address;
        let config = CallServerConfig::parse(&format!(
            r#"
            schema_version = 1
            [server]
            bind = "127.0.0.1:0"
            service_key_env = "{KEY_ENV}"
            allowed_origins = ["{ORIGIN}"]
            [limits]
            {limits}
            [recognition]
            endpoint = "http://{upstream_address}/stt"
            draft_interval_ms = 10000
            [agent]
            url = "http://{upstream_address}/agent/chat"
            abort_url = "http://{upstream_address}/agent/chat/{{conversation_id}}/abort"
            allowed_headers = ["Language"]
            forward_events = ["confirmation_required"]
            [speech]
            endpoint = "http://{upstream_address}/tts"
            model = "test-voice"
            "#
        ))
        .unwrap();
        let server = CallServer::bind(config).await.unwrap();
        let address = server.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel();
        let server = tokio::spawn(async move {
            server
                .serve(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
        Self {
            upstream,
            address,
            stop: Some(stop),
            server: Some(server),
        }
    }

    pub fn stop(&mut self) {
        let _ = self.stop.take().unwrap().send(());
    }

    /// Calls again as soon as the last call of this person has let go of everything.
    pub async fn call_again(&self, subject: &str, within: Duration) -> Browser {
        timeout(within, async {
            loop {
                let ticket = self.ticket(subject).await;
                let mut browser = self.connect(&ticket).await;
                if browser.next().await["type"] == "ready" {
                    return browser;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the slot was never freed")
    }

    pub async fn stopped(&mut self) {
        timeout(PATIENCE, self.server.take().unwrap())
            .await
            .expect("the server did not stop")
            .unwrap();
    }

    pub async fn create(&self, key: Option<&str>, request: &Value) -> (u16, String) {
        let mut post = reqwest::Client::new()
            .post(format!("http://{}/v1/calls", self.address))
            .json(request);
        if let Some(key) = key {
            post = post.bearer_auth(key);
        }
        let response = post.send().await.unwrap();
        (response.status().as_u16(), response.text().await.unwrap())
    }

    pub async fn create_authorized(&self, request: &Value) -> (u16, String) {
        self.create(Some(SERVICE_KEY), request).await
    }

    pub async fn ticket(&self, subject: &str) -> String {
        let (status, body) = self
            .create_authorized(&json!({
                "subject": subject,
                "agent": {
                    "bearer_token": format!("token-{subject}"),
                    "body": { "agentId": 7 },
                    "headers": { "Language": "en" },
                },
            }))
            .await;
        assert_eq!(status, 201, "{body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        body["ticket"].as_str().unwrap().to_owned()
    }

    fn request(&self, origin: &str) -> tokio_tungstenite::tungstenite::http::Request<()> {
        let mut request = format!("ws://{}/v1/call", self.address)
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
        request
    }

    /// The HTTP status a page from another origin gets.
    pub async fn connect_from(&self, _ticket: &str, origin: &str) -> u16 {
        match tokio_tungstenite::connect_async(self.request(origin)).await {
            Err(SocketError::Http(response)) => response.status().as_u16(),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    pub async fn connect_raw(&self) -> Browser {
        let (socket, _) = tokio_tungstenite::connect_async(self.request(ORIGIN))
            .await
            .unwrap();
        Browser {
            socket,
            play: true,
            upstream: self.upstream.clone(),
            sent: Duration::ZERO,
            started: Instant::now(),
            audio: VecDeque::new(),
        }
    }

    pub async fn connect(&self, ticket: &str) -> Browser {
        let mut browser = self.connect_raw().await;
        browser
            .send(json!({ "type": "start", "version": 1, "ticket": ticket }))
            .await;
        browser
    }

    pub async fn call(&self, subject: &str) -> Browser {
        let ticket = self.ticket(subject).await;
        let mut browser = self.connect(&ticket).await;
        let ready = browser.next().await;
        assert_eq!(ready["type"], "ready");
        assert_eq!(ready["capture_rate"], 16_000);
        browser.started = Instant::now();
        browser
    }
}

pub struct Browser {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    /// Whether sound is played, and so reported as played, as soon as it arrives.
    pub play: bool,
    upstream: Upstream,
    sent: Duration,
    started: Instant,
    audio: VecDeque<Audio>,
}

#[derive(Clone, Copy)]
pub struct Audio {
    pub generation: u32,
    bytes: usize,
}

#[derive(Default)]
pub struct Answer {
    pub transcript: String,
    pub answer: String,
    pub outcome: String,
    pub turn: u64,
    pub audio_bytes: usize,
    pub generations: Vec<u32>,
}

impl Browser {
    pub const SPEECH: i16 = 6_000;

    pub async fn send_text(&mut self, text: String) {
        self.socket.send(Message::Text(text.into())).await.unwrap();
    }

    pub async fn send(&mut self, message: Value) {
        self.send_text(message.to_string()).await;
    }

    /// Sends tenths of a second of sound, never far ahead of the clock.
    pub async fn sound(&mut self, tenths: u32, level: i16) {
        for _ in 0..tenths * 5 {
            let lead = self.sent.saturating_sub(self.started.elapsed());
            if lead > Duration::from_millis(1_500) {
                tokio::time::sleep(lead - Duration::from_millis(1_500)).await;
            }
            self.sent += Duration::from_millis(20);
            let pcm: Vec<u8> = (0..320)
                .flat_map(|index| if index % 2 == 0 { level } else { -level }.to_le_bytes())
                .collect();
            if self.socket.send(Message::Binary(pcm.into())).await.is_err() {
                return;
            }
        }
    }

    /// One short sentence and the silence after it.
    pub async fn speak(&mut self) {
        self.sound(5, Self::SPEECH).await;
        self.sound(6, 0).await;
    }

    /// Five seconds of sound at once.
    pub async fn flood(&mut self) {
        for _ in 0..250 {
            if self
                .socket
                .send(Message::Binary(vec![0; 640].into()))
                .await
                .is_err()
            {
                return;
            }
        }
    }

    /// The next text message. Sound is kept for `next_audio`, and flushes are confirmed.
    pub async fn next(&mut self) -> Value {
        timeout(PATIENCE, async {
            loop {
                match self.socket.next().await.expect("the call closed").unwrap() {
                    Message::Text(text) => {
                        let message: Value = serde_json::from_str(&text).unwrap();
                        if message["type"] == "flush" {
                            self.send(
                                json!({ "type": "flushed", "generation": message["generation"] }),
                            )
                            .await;
                        }
                        return message;
                    }
                    Message::Binary(sound) => {
                        let field =
                            |at: usize| u32::from_be_bytes(sound[at..at + 4].try_into().unwrap());
                        assert_eq!((field(8), field(12)), (24_000, 0));
                        self.audio.push_back(Audio {
                            generation: field(4),
                            bytes: sound.len() - 16,
                        });
                        if self.play {
                            let sequence = field(0);
                            self.send(json!({ "type": "played", "sequence": sequence }))
                                .await;
                        }
                        if !self.play && self.audio.len() == 1 {
                            return json!({ "type": "audio" });
                        }
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("nothing arrived")
    }

    pub async fn until(&mut self, kind: &str) -> Value {
        loop {
            let message = self.next().await;
            if message["type"] == kind {
                return message;
            }
            assert_ne!(message["type"], "ended", "the call ended: {message}");
        }
    }

    pub async fn next_audio(&mut self) -> Audio {
        while self.audio.is_empty() {
            self.next().await;
        }
        self.audio[0]
    }

    /// Reads one whole answer, including its sound.
    pub async fn answer(&mut self) -> Answer {
        self.audio.clear();
        let mut answer = Answer::default();
        loop {
            let message = self.next().await;
            match message["type"].as_str().unwrap() {
                "transcript" if message["final"] == true => {
                    answer.transcript = message["text"].as_str().unwrap().to_owned();
                }
                "answer" => {
                    answer.turn = message["turn"].as_u64().unwrap();
                    answer.answer += message["delta"].as_str().unwrap();
                }
                "answer_end" => {
                    let turn = message["turn"].as_u64().unwrap();
                    assert!(answer.answer.is_empty() || turn == answer.turn);
                    answer.turn = turn;
                    answer.outcome = message["outcome"].as_str().unwrap().to_owned();
                    break;
                }
                "ended" => panic!("the call ended: {message}"),
                _ => {}
            }
        }
        answer.audio_bytes = self.audio.iter().map(|audio| audio.bytes).sum();
        answer.generations = self.audio.iter().map(|audio| audio.generation).collect();
        answer
    }

    pub async fn ask(&mut self, words: &str) -> Answer {
        self.upstream.hear(words);
        self.speak().await;
        self.answer().await
    }

    pub async fn ended(&mut self) -> String {
        loop {
            let message = self.next().await;
            if message["type"] == "ended" {
                return message["reason"].as_str().unwrap().to_owned();
            }
        }
    }

    pub async fn closed(&mut self) {
        let _ = timeout(PATIENCE, async {
            while let Some(Ok(_)) = self.socket.next().await {}
        })
        .await;
    }
}
