//! Protocol-level regression coverage for the external response gate. The runtime's ten-segment
//! no-provider-work invariant is exercised in `conversation-runtime` where the voice loop owns
//! the pending registry; this gateway test fixes the public command/version boundary.

#![cfg(unix)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use conversation_memory::SqliteMemoryStore;
use conversation_model_adapters::{
    AdapterError, AdapterFuture, MockContinuousAudioOutput, MockGenerationLanguageModel,
    MockVoiceCaptureControl, RecognitionEvent, RecognitionHypothesis, VoiceInput, VoiceInputEvent,
    VoiceIoFactory, VoiceIoSession,
};
use conversation_protocol::{
    decode_client_command, encode_gateway_message_for_version, ClientCommand,
    ClientVoiceSessionEvent, GatewayMessage, SessionId, TurnId, VoiceActivity, VoiceResponseMode,
    MAX_CLIENT_FRAME_BYTES,
};
use conversation_runtime::TextTurnRuntime;
use conversation_runtime_gateway::{FrameReader, GatewayConfig, GatewaySession};
use serde_json::{json, Value};
use tokio::io::{duplex, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

type VoiceInputReceiver = mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>;

/// Voice I/O whose input is whatever the test sends.
struct SentInput(Mutex<Option<VoiceInputReceiver>>);

impl VoiceInput for SentInput {
    fn start<'a>(
        &'a self,
        _session_id: SessionId,
        _cancellation: CancellationToken,
    ) -> AdapterFuture<'a, VoiceInputReceiver> {
        Box::pin(async move { Ok(self.0.lock().unwrap().take().unwrap()) })
    }
}

struct SentInputFactory(Arc<SentInput>);

impl VoiceIoFactory for SentInputFactory {
    fn start<'a>(
        &'a self,
        _session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, VoiceIoSession> {
        Box::pin(async move {
            Ok(VoiceIoSession {
                input: self.0.clone(),
                capture: Arc::new(MockVoiceCaptureControl::new()),
                output: Arc::new(MockContinuousAudioOutput::new()),
                completion: tokio::spawn(async move {
                    cancellation.cancelled().await;
                    Ok(())
                }),
            })
        })
    }
}

/// Whether one final transcript starts a turn, in a gateway whose file sets `configured` and
/// whose client asks for `requested`.
async fn a_final_starts_a_turn(configured: Option<&str>, requested: Option<&str>) -> bool {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("memory.sqlite3");
    SqliteMemoryStore::initialize(&database).unwrap();
    let model = directory.path().join("asr-model");
    std::fs::create_dir(&model).unwrap();
    let config = directory.path().join("gateway.toml");
    let response_mode = configured.map_or_else(String::new, |mode| {
        format!("\n[voice]\nresponse_mode = \"{mode}\"\n")
    });
    std::fs::write(
        &config,
        support::schema_v3_offline_config_contents("http://127.0.0.1:9", &database)
            + &response_mode
            + &support::schema_v3_voice_lane_config_contents(&model, "http://127.0.0.1:9"),
    )
    .unwrap();
    let adapters = GatewayConfig::load(&config).unwrap();
    let (input, receiver) = mpsc::channel(8);
    let mut voice = adapters.voice.unwrap();
    voice.io = Arc::new(SentInputFactory(Arc::new(SentInput(Mutex::new(Some(
        receiver,
    ))))));
    let language = Arc::new(MockGenerationLanguageModel::new(Vec::<String>::new()));
    let session = GatewaySession::new(
        TextTurnRuntime::new(adapters.context, language.clone()),
        adapters.status,
    )
    .with_voice(voice, language.clone());
    let (mut client, reader) = duplex(MAX_CLIENT_FRAME_BYTES * 2);
    let (writer, output) = duplex(MAX_CLIENT_FRAME_BYTES * 2);
    let session = tokio::spawn(async move { session.run(reader, writer).await.is_ok() });
    let mut messages = FrameReader::new(output);

    let mut start =
        json!({"protocol_version": 3, "type": "start_voice_session", "request_id": "start"});
    if let Some(requested) = requested {
        start["response_mode"] = json!(requested);
    }
    let start = start.to_string();
    client
        .write_all(&u32::try_from(start.len()).unwrap().to_be_bytes())
        .await
        .unwrap();
    client.write_all(start.as_bytes()).await.unwrap();
    for event in [
        VoiceInputEvent::Activity(VoiceActivity::SpeechStarted { at_ms: 0 }),
        VoiceInputEvent::Recognition(RecognitionEvent::Hypothesis(
            RecognitionHypothesis::engine_final(1, "agenda item"),
        )),
        VoiceInputEvent::Activity(VoiceActivity::SpeechEnded { at_ms: 0 }),
    ] {
        input.send(Ok(event)).await.unwrap();
    }
    loop {
        let frame = timeout(Duration::from_secs(10), messages.read_frame())
            .await
            .expect("the final transcript was reported")
            .unwrap()
            .unwrap();
        let message: Value = serde_json::from_slice(&frame).unwrap();
        if message["event"]["type"] == "voice_transcript_final" {
            break;
        }
    }
    // The turn, when there is one, follows the final by at most the 600 ms final silence.
    let started = timeout(Duration::from_secs(2), async {
        while language.requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .is_ok();
    session.abort();
    started
}

#[tokio::test]
async fn the_configured_response_mode_applies_when_the_client_names_none() {
    assert!(!a_final_starts_a_turn(Some("external_gate"), None).await);
    assert!(a_final_starts_a_turn(Some("automatic"), None).await);
    assert!(a_final_starts_a_turn(None, None).await);
}

#[tokio::test]
async fn a_client_that_names_a_response_mode_gets_it() {
    assert!(a_final_starts_a_turn(Some("external_gate"), Some("automatic")).await);
    assert!(!a_final_starts_a_turn(Some("automatic"), Some("external_gate")).await);
}

#[test]
fn external_gate_commands_are_v3_only_and_preserve_session_segment_identity() {
    let start = decode_client_command(
        br#"{"protocol_version":3,"type":"start_voice_session","request_id":"start","profile":"offline","response_mode":"external_gate"}"#,
    )
    .unwrap();
    assert!(matches!(
        start,
        ClientCommand::StartVoiceSession {
            response_mode: Some(VoiceResponseMode::ExternalGate),
            ..
        }
    ));

    let authorization = decode_client_command(
        br#"{"protocol_version":3,"type":"authorize_voice_response","request_id":"allow","session_id":"7","segment_id":"9","context_exchanges":[{"user":"earlier","assistant":"context"}]}"#,
    )
    .unwrap();
    assert!(matches!(
        authorization,
        ClientCommand::AuthorizeVoiceResponse { session_id, segment_id: 9, .. }
            if session_id.get() == 7
    ));

    assert!(decode_client_command(
        br#"{"protocol_version":1,"type":"start_voice_session","request_id":"legacy","response_mode":"external_gate"}"#,
    )
    .is_err());
}

#[test]
fn legacy_transcript_final_payload_stays_exactly_version_one_compatible() {
    let encoded = encode_gateway_message_for_version(
        &GatewayMessage::VoiceEvent {
            event: ClientVoiceSessionEvent::VoiceTranscriptFinal {
                session_id: SessionId::new(7),
                segment_id: 9,
                turn_id: Some(TurnId::new(11)),
                text: "agenda item".to_owned(),
                capture_evidence: None,
            },
        },
        1,
    )
    .unwrap();

    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&encoded).unwrap(),
        serde_json::json!({
            "protocol_version": 1,
            "type": "voice_event",
            "event": {
                "type": "voice_transcript_final",
                "session_id": "7",
                "turn_id": "11",
                "text": "agenda item"
            }
        })
    );
}
