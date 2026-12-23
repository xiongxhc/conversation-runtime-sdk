//! Drives the clip recogniser against a scripted upload server.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use conversation_model_adapters::{
    AdapterError, AdapterFuture, AudioCapture, AudioFrame, CaptureEvent,
    ClipSpeechRecognitionConfig, ClipSpeechRecognizer, PcmFormat, PcmSampleFormat,
    RecognitionEvent, RecognitionStream, SpeechRecognizer,
};
use conversation_protocol::{GenerationId, RuntimeStage, SessionId, TurnId, UtteranceId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const SESSION: SessionId = SessionId::new(1);

enum Answer {
    Text(&'static str),
    Status(u16),
    /// Closes the connection without answering.
    Drop,
    /// Answers after this long.
    Slow(u64, &'static str),
}

/// Answers each upload in order and records how many tenths of a second each clip held.
struct Server {
    endpoint: String,
    clips: Arc<Mutex<Vec<usize>>>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Server {
    async fn start(answers: Vec<Answer>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let clips = Arc::new(Mutex::new(Vec::new()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (seen, heads) = (Arc::clone(&clips), Arc::clone(&requests));
        let answers = Arc::new(Mutex::new(answers.into_iter()));
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (seen, heads, answers) = (seen.clone(), heads.clone(), answers.clone());
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let (head_end, length) = loop {
                        let mut chunk = [0u8; 65_536];
                        let read = socket.read(&mut chunk).await.unwrap();
                        if read == 0 {
                            return;
                        }
                        request.extend_from_slice(&chunk[..read]);
                        if let Some(end) = find(&request, b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&request[..end]).to_lowercase();
                            let length: usize = head
                                .lines()
                                .find_map(|line| line.strip_prefix("content-length: "))
                                .unwrap()
                                .parse()
                                .unwrap();
                            break (end + 4, length);
                        }
                    };
                    while request.len() < head_end + length {
                        let mut chunk = [0u8; 65_536];
                        let read = socket.read(&mut chunk).await.unwrap();
                        request.extend_from_slice(&chunk[..read]);
                    }
                    let data = find(&request, b"WAVEfmt ").unwrap() + 28;
                    assert_eq!(&request[data..data + 4], b"data");
                    let bytes = u32::from_le_bytes(request[data + 4..data + 8].try_into().unwrap());
                    seen.lock().unwrap().push(bytes as usize / 3_200);
                    heads.lock().unwrap().push(
                        String::from_utf8_lossy(&request[..head_end]).to_string()
                            + &String::from_utf8_lossy(&request[head_end..]),
                    );
                    let answer = answers.lock().unwrap().next().expect("unexpected request");
                    let (status, text) = match answer {
                        Answer::Text(text) => (200, text),
                        Answer::Status(status) => (status, "private upstream words"),
                        Answer::Drop => return,
                        Answer::Slow(milliseconds, text) => {
                            tokio::time::sleep(Duration::from_millis(milliseconds)).await;
                            (200, text)
                        }
                    };
                    let body = serde_json::json!({ "text": text }).to_string();
                    let _ = socket
                        .write_all(
                            format!(
                                "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                                body.len()
                            )
                            .as_bytes(),
                        )
                        .await;
                });
            }
        });
        Self {
            endpoint,
            clips,
            requests,
        }
    }

    fn clips(&self) -> Vec<usize> {
        self.clips.lock().unwrap().clone()
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

struct Microphone(Mutex<Option<mpsc::Receiver<Result<CaptureEvent, AdapterError>>>>);

impl AudioCapture for Microphone {
    fn start<'a>(
        &'a self,
        _: SessionId,
        _: CancellationToken,
    ) -> AdapterFuture<'a, mpsc::Receiver<Result<CaptureEvent, AdapterError>>> {
        Box::pin(async move { Ok(self.0.lock().unwrap().take().unwrap()) })
    }
}

struct Listener {
    audio: mpsc::Sender<Result<CaptureEvent, AdapterError>>,
    stream: RecognitionStream,
    cancellation: CancellationToken,
}

impl Listener {
    async fn start(config: ClipSpeechRecognitionConfig) -> Self {
        let (audio, receiver) = mpsc::channel(4_096);
        let cancellation = CancellationToken::new();
        let recognizer =
            ClipSpeechRecognizer::new(config, Arc::new(Microphone(Mutex::new(Some(receiver)))));
        let stream = recognizer
            .start(SESSION, cancellation.clone())
            .await
            .unwrap();
        Self {
            audio,
            stream,
            cancellation,
        }
    }

    /// Sends this many tenths of a second as 20 ms frames.
    async fn hear(&self, tenths: usize, level: i16) {
        for _ in 0..tenths * 5 {
            self.audio
                .send(Ok(CaptureEvent::Frame(frame(level, 16_000))))
                .await
                .unwrap();
        }
    }

    async fn next(&mut self) -> Result<RecognitionEvent, AdapterError> {
        timeout(Duration::from_secs(10), self.stream.recv())
            .await
            .expect("no recognition event")
            .expect("recognition ended")
    }

    async fn expect_final(&mut self, segment: u64, text: &str) {
        match self.next().await {
            Ok(RecognitionEvent::FinalizedUtterance(utterance)) => {
                assert_eq!((utterance.segment_id(), utterance.text()), (segment, text));
            }
            other => panic!("expected a final, got {other:?}"),
        }
    }

    async fn expect_silence(&mut self) {
        assert!(
            timeout(Duration::from_millis(150), self.stream.recv())
                .await
                .is_err(),
            "unexpected recognition event"
        );
    }
}

fn frame(level: i16, rate: u32) -> AudioFrame {
    let bytes = (0..rate / 50)
        .flat_map(|index| if index % 2 == 0 { level } else { -level }.to_le_bytes())
        .collect();
    AudioFrame::new(
        TurnId::new(1),
        GenerationId::new(1),
        UtteranceId::new(1),
        1,
        PcmFormat::new(rate, 1, PcmSampleFormat::Signed16LittleEndian).unwrap(),
        bytes,
    )
    .unwrap()
}

fn config(server: &Server) -> ClipSpeechRecognitionConfig {
    ClipSpeechRecognitionConfig::new(&server.endpoint)
        .unwrap()
        .with_draft_interval(Duration::from_secs(10))
        .unwrap()
}

const SPEECH: i16 = 6_000;

#[tokio::test]
async fn a_turn_is_opened_closed_and_recognised_with_its_onset() {
    let server = Server::start(vec![Answer::Text(" what time is it ")]).await;
    let mut listener = Listener::start(config(&server).with_model("m").with_language("en")).await;

    listener.hear(10, 0).await;
    listener.hear(8, SPEECH).await;
    listener.hear(6, 0).await;

    assert_eq!(listener.next().await, Ok(RecognitionEvent::SpeechStarted));
    assert_eq!(listener.next().await, Ok(RecognitionEvent::SpeechEnded));
    listener.expect_final(1, "what time is it").await;
    // Three tenths before the speech, the speech, and the closing silence.
    assert_eq!(server.clips(), [3 + 8 + 6]);
    let request = server.requests.lock().unwrap()[0].clone();
    assert!(request.starts_with("POST /v1/audio/transcriptions "));
    assert!(request.contains("name=\"language\"\r\n\r\nen\r\n"));
}

#[tokio::test]
async fn a_short_noise_opens_no_turn_and_a_wordless_turn_ends_quietly() {
    let server = Server::start(vec![Answer::Text("  "), Answer::Text("hello")]).await;
    let mut listener = Listener::start(config(&server)).await;

    listener.hear(2, SPEECH).await;
    listener.hear(10, 0).await;
    listener.expect_silence().await;
    assert!(server.clips().is_empty());

    for expected in [None, Some("hello")] {
        listener.hear(5, SPEECH).await;
        listener.hear(6, 0).await;
        assert_eq!(listener.next().await, Ok(RecognitionEvent::SpeechStarted));
        assert_eq!(listener.next().await, Ok(RecognitionEvent::SpeechEnded));
        match expected {
            Some(text) => listener.expect_final(1, text).await,
            None => listener.expect_silence().await,
        }
    }
}

#[tokio::test]
async fn drafts_replace_each_other_while_the_person_speaks() {
    let server = Server::start(vec![
        Answer::Text("what"),
        Answer::Status(503),
        Answer::Text("what time is it"),
    ])
    .await;
    let mut listener = Listener::start(
        config(&server)
            .with_draft_interval(Duration::from_millis(200))
            .unwrap(),
    )
    .await;

    listener.hear(5, SPEECH).await;
    assert_eq!(listener.next().await, Ok(RecognitionEvent::SpeechStarted));
    tokio::time::sleep(Duration::from_millis(250)).await;
    listener.hear(1, SPEECH).await;
    match listener.next().await {
        Ok(RecognitionEvent::Hypothesis(draft)) => {
            assert_eq!((draft.segment_id(), draft.text()), (1, "what"));
            assert!(!draft.is_engine_final());
        }
        other => panic!("expected a draft, got {other:?}"),
    }
    // A failed draft says nothing.
    tokio::time::sleep(Duration::from_millis(250)).await;
    listener.hear(1, SPEECH).await;
    listener.expect_silence().await;

    listener.hear(6, 0).await;
    assert_eq!(listener.next().await, Ok(RecognitionEvent::SpeechEnded));
    listener.expect_final(1, "what time is it").await;
}

#[tokio::test]
async fn a_person_who_goes_on_before_the_answer_gets_one_turn() {
    let server = Server::start(vec![
        Answer::Slow(5_000, "book a room"),
        Answer::Text("book a room for ten people"),
    ])
    .await;
    let mut listener = Listener::start(config(&server)).await;

    listener.hear(6, SPEECH).await;
    listener.hear(6, 0).await;
    assert_eq!(listener.next().await, Ok(RecognitionEvent::SpeechStarted));
    assert_eq!(listener.next().await, Ok(RecognitionEvent::SpeechEnded));
    while server.clips().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    listener.hear(6, SPEECH).await;
    listener.hear(6, 0).await;
    assert_eq!(listener.next().await, Ok(RecognitionEvent::SpeechStarted));
    assert_eq!(listener.next().await, Ok(RecognitionEvent::SpeechEnded));
    listener.expect_final(1, "book a room for ten people").await;
    assert_eq!(server.clips(), [6 + 6, 6 + 6 + 6 + 6]);
}

#[tokio::test]
async fn a_long_turn_is_cut_and_joined() {
    let server = Server::start(vec![
        Answer::Text("the first part"),
        Answer::Text("and the rest"),
    ])
    .await;
    let mut listener = Listener::start(
        config(&server)
            .with_max_clip(Duration::from_secs(6))
            .unwrap(),
    )
    .await;

    listener.hear(20, SPEECH).await;
    listener.hear(1, 0).await;
    listener.hear(10, SPEECH).await;
    listener.hear(6, 0).await;

    assert_eq!(listener.next().await, Ok(RecognitionEvent::SpeechStarted));
    assert_eq!(listener.next().await, Ok(RecognitionEvent::SpeechEnded));
    listener
        .expect_final(1, "the first part and the rest")
        .await;
    assert_eq!(server.clips(), [21, 16]);
}

#[tokio::test]
async fn silence_after_a_long_turn_is_not_sent_to_be_recognised() {
    let server = Server::start(vec![Answer::Text("the question")]).await;
    let mut listener = Listener::start(
        config(&server)
            .with_max_clip(Duration::from_secs(6))
            .unwrap(),
    )
    .await;
    listener.hear(20, SPEECH).await;
    listener.hear(6, 0).await;
    listener.next().await.unwrap();
    listener.next().await.unwrap();
    listener.expect_final(1, "the question").await;
    assert_eq!(server.clips(), [21]);
}

#[tokio::test]
async fn sound_that_never_pauses_ends_the_turn_at_its_limit() {
    let server = Server::start((0..11).map(|_| Answer::Text("la")).collect()).await;
    let mut listener = Listener::start(
        config(&server)
            .with_max_clip(Duration::from_secs(6))
            .unwrap(),
    )
    .await;
    assert_eq!(
        {
            listener.hear(3, SPEECH).await;
            listener.next().await
        },
        Ok(RecognitionEvent::SpeechStarted)
    );
    // Slowly enough for each part to be answered before the next one is due.
    for _ in 0..61 {
        listener.hear(10, 20_000).await;
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(listener.next().await, Ok(RecognitionEvent::SpeechEnded));
    listener.expect_final(1, &["la"; 10].join(" ")).await;
    assert!(
        server.clips().iter().all(|clip| *clip <= 60),
        "{:?}",
        server.clips()
    );
}

#[tokio::test]
async fn audio_that_stops_coming_ends_the_turn() {
    let server = Server::start(vec![Answer::Text("hello")]).await;
    let mut listener = Listener::start(config(&server)).await;
    listener.hear(5, SPEECH).await;
    listener.next().await.unwrap();
    assert_eq!(listener.next().await, Ok(RecognitionEvent::SpeechEnded));
    listener.expect_final(1, "hello").await;
}

#[tokio::test]
async fn a_dropped_connection_is_tried_once_more() {
    let server = Server::start(vec![Answer::Drop, Answer::Text("hello")]).await;
    let mut listener = Listener::start(config(&server)).await;

    listener.hear(5, SPEECH).await;
    listener.hear(6, 0).await;
    listener.next().await.unwrap();
    listener.next().await.unwrap();
    listener.expect_final(1, "hello").await;
    assert_eq!(server.clips().len(), 2);
}

#[tokio::test]
async fn a_failed_final_is_reported_without_upstream_words_and_the_next_turn_works() {
    let server = Server::start(vec![Answer::Status(500), Answer::Text("again")]).await;
    let mut listener = Listener::start(config(&server)).await;

    listener.hear(5, SPEECH).await;
    listener.hear(6, 0).await;
    listener.next().await.unwrap();
    listener.next().await.unwrap();
    let error = listener.next().await.unwrap_err();
    assert_eq!(error.stage(), Some(RuntimeStage::SpeechRecognizer));
    assert_eq!(
        error.message(),
        "speech recognition returned HTTP status 500"
    );

    listener.hear(5, SPEECH).await;
    listener.hear(6, 0).await;
    listener.next().await.unwrap();
    listener.next().await.unwrap();
    listener.expect_final(1, "again").await;
}

#[tokio::test]
async fn muting_answers_what_was_already_said() {
    let server = Server::start(vec![Answer::Text("hello")]).await;
    let mut listener = Listener::start(config(&server)).await;

    listener.hear(5, SPEECH).await;
    listener
        .audio
        .send(Ok(CaptureEvent::Discontinuity { at_ms: 0 }))
        .await
        .unwrap();
    assert_eq!(listener.next().await, Ok(RecognitionEvent::SpeechStarted));
    assert_eq!(listener.next().await, Ok(RecognitionEvent::SpeechEnded));
    listener.expect_final(1, "hello").await;
}

#[tokio::test]
async fn cancellation_ends_the_stream_and_its_worker() {
    let server = Server::start(vec![Answer::Slow(30_000, "late")]).await;
    let mut listener = Listener::start(config(&server)).await;
    listener.hear(5, SPEECH).await;
    listener.hear(6, 0).await;
    listener.next().await.unwrap();
    listener.next().await.unwrap();
    listener.cancellation.cancel();
    assert!(timeout(Duration::from_secs(1), listener.stream.recv())
        .await
        .unwrap()
        .is_none());
    timeout(Duration::from_secs(1), listener.stream.completion)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn audio_at_another_rate_is_refused() {
    let server = Server::start(Vec::new()).await;
    let mut listener = Listener::start(config(&server)).await;
    listener
        .audio
        .send(Ok(CaptureEvent::Frame(frame(SPEECH, 24_000))))
        .await
        .unwrap();
    assert!(listener.next().await.is_err());
    assert!(listener.stream.recv().await.is_none());
}

#[test]
fn configuration_is_checked() {
    for endpoint in [
        "ftp://host/v1",
        "http://user:secret@host/v1",
        "http://host/v1?key=secret",
        "nonsense",
    ] {
        let error = ClipSpeechRecognitionConfig::new(endpoint).unwrap_err();
        assert!(!error.message().contains("secret"));
    }
    let config = || ClipSpeechRecognitionConfig::new("https://host/v1").unwrap();
    assert!(config().with_turn_timing(0, 600).is_err());
    assert!(config().with_turn_timing(300, 5_000).is_err());
    assert!(config().with_draft_interval(Duration::ZERO).is_err());
    assert!(config().with_max_clip(Duration::from_secs(1)).is_err());
    assert!(config().with_credential_env("not a name").is_err());
}
