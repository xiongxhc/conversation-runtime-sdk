//! Proves that a voice session identifies its speakers from real inputs: an in-process gateway
//! session at protocol 4 runs the real macOS sidecar adapter against the fake sidecar binary,
//! which sends each finished turn's audio at sidecar protocol version 2. The memory store holds
//! one mature person with one voice signature, and a stand-in embedder returns that signature's
//! vector for any audio, so a turn whose audio arrives is that person's and a turn without
//! audio is late.
//!
//! `ConfiguredGateway` instead builds the session from one schema 3 configuration file as `main`
//! does, with a toy voice model file and a person enrolled from a generated clip by
//! `people enrol`; its fake sidecar sends a generated voice as the turn's audio.
//!
//! The fake sidecar takes its scenario from a process environment variable it inherits at
//! spawn, so every sidecar start in this file sets it under one lock, as
//! `tests/voice/tests/sidecar_process.rs` does.
#![cfg(unix)]

mod support;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use conversation_memory::{
    NewPerson, PeopleStore, PersonName, SignatureKey, SignatureModel, SignatureRole,
    SignatureSource, SqliteMemoryStore, VoiceSignatureDraft,
};
use conversation_model_adapters::{
    synthetic_voice, AdapterError, AdapterFuture, AudioFrame, GenerationLanguageModel,
    GenerationLanguageRequest, GenerationTextDelta, MacOsVoiceSidecar, MacOsVoiceSidecarConfig,
    PcmFormat, PcmSampleFormat, SidecarTurnAudio, StreamingSpeechRequest,
    StreamingSpeechSynthesizer, SystemDevice, VoiceIoFactory, VoiceIoSession,
};
use conversation_protocol::{PersonId, SessionId, UnixTimestampMillis, MAX_CLIENT_FRAME_BYTES};
use conversation_runtime::{
    FileEnrolmentTarget, IdentityPolicy, SpeakerFuture, TextTurnRuntime, VoiceEmbedder,
};
use conversation_runtime_gateway::{
    attach_speaker_identity, run_people_command, FrameReader, GatewayAdapters, GatewayConfig,
    GatewaySession, GatewaySpeakerIdentity, PeopleCommand, SpeakerIdentitySettings,
    TurnAudioRecord, VoiceModelSettings,
};
use conversation_speaker_embedding::{speaker_model_digest, SpeakerEmbeddingKind};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{duplex, AsyncWriteExt, DuplexStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// A deliberately fake signature key.
const FAKE_KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const JACK_VOICE: [f32; 4] = [0.0, 1.0, 0.0, 0.0];

#[tokio::test]
async fn a_sidecar_voice_turn_reports_its_speaker() {
    let mut gateway = Gateway::start("turn-audio", Duration::from_secs(5)).await;
    gateway.start_voice().await;

    let events = gateway.voice_events_through_turn_terminal(1).await;
    let speaker = position(&events, "voice_speaker").expect("the turn's speaker was reported");
    assert_eq!(events[speaker]["person_id"], gateway.jack.get().to_string());
    assert_eq!(events[speaker]["confirmed"], true);
    assert_eq!(events[speaker]["turn_id"], "1");
    assert!(position(&events, "voice_identity_late").is_none());
    let terminal = turn_terminal(&events).expect("the turn ended");
    assert!(speaker < terminal, "the speaker comes before the turn ends");

    gateway.stop().await;
}

#[tokio::test]
async fn a_voice_session_writes_the_turn_audio_record() {
    let records = tempfile::tempdir().unwrap();
    let path = records.path().join("turn-audio.tsv");
    let turn_audio = SidecarTurnAudio::observed(Arc::new(TurnAudioRecord::new(path.clone())));
    let mut gateway =
        Gateway::start_with_turn_audio("turn-audio", Duration::from_secs(5), turn_audio).await;
    gateway.start_voice().await;
    gateway.voice_events_through_turn_terminal(1).await;
    gateway.stop().await;

    let record = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<Vec<&str>> = record
        .lines()
        .map(|line| line.split('\t').collect())
        .collect();
    let kinds: Vec<(&str, &str)> = lines.iter().map(|line| (line[2], line[3])).collect();
    assert_eq!(
        kinds,
        [("hypothesis", "4"), ("final", "4"), ("turn-audio", "4")],
        "{record}"
    );
    assert!(record.ends_with("\t1\t16000\t600\t0\n"), "{record}");
    assert!(lines.iter().all(|line| line[0] == lines[0][0]), "{record}");
}

#[tokio::test]
async fn a_turn_whose_audio_never_arrives_is_reported_late_and_still_answers() {
    let mut gateway = Gateway::start("partial-final", Duration::from_millis(300)).await;
    gateway.start_voice().await;

    let events = gateway.voice_events_through_turn_terminal(1).await;
    let late = position(&events, "voice_identity_late").expect("the turn was reported late");
    assert_eq!(events[late]["turn_id"], "1");
    assert!(position(&events, "voice_speaker").is_none());
    let terminal = turn_terminal(&events).expect("the turn ended");
    assert!(late < terminal);
    assert_eq!(
        events[terminal]["event"]["type"], "turn_completed",
        "the late turn is still answered: {:?}",
        events[terminal]
    );

    gateway.stop().await;
}

#[tokio::test]
async fn a_second_turn_never_reuses_the_first_turns_audio() {
    let mut gateway =
        Gateway::start("two-turns-one-audio-after-playback", Duration::from_secs(2)).await;
    gateway.start_voice().await;

    // The sidecar ends its first turn with that turn's audio (session segment 1). Its second
    // turn (segment 2) has no audio, and must not be identified from the first turn's. The
    // second turn starts while the first answer is playing, so it interrupts that answer.
    let events = gateway.voice_events_through_turn_terminal(2).await;
    let finals: Vec<(&str, &str, &str)> = events
        .iter()
        .filter(|event| event["type"] == "voice_transcript_final")
        .map(|event| {
            (
                event["turn_id"].as_str().unwrap_or_default(),
                event["segment_id"].as_str().unwrap_or_default(),
                event["text"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        finals,
        [("1", "1", "first"), ("2", "2", "second")],
        "{events:?}"
    );
    let identities: Vec<(&str, &str)> = events
        .iter()
        .filter_map(|event| {
            let kind = event["type"].as_str()?;
            matches!(kind, "voice_speaker" | "voice_identity_late")
                .then(|| (kind, event["turn_id"].as_str().unwrap_or_default()))
        })
        .collect();
    assert_eq!(
        identities,
        [("voice_speaker", "1"), ("voice_identity_late", "2")],
        "{events:?}"
    );
    let speaker = position(&events, "voice_speaker").unwrap();
    assert_eq!(events[speaker]["person_id"], gateway.jack.get().to_string());
    assert_eq!(events[speaker]["confirmed"], true);

    // The first turn is identified, then interrupted by the second, which is late; each
    // turn's identity comes before that turn ends.
    let terminals: Vec<(usize, &str, &str)> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| is_turn_terminal(event))
        .map(|(index, event)| {
            (
                index,
                event["event"]["turn_id"].as_str().unwrap_or_default(),
                event["event"]["type"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        terminals
            .iter()
            .map(|(_, turn, kind)| (*turn, *kind))
            .collect::<Vec<_>>(),
        [("1", "turn_cancelled"), ("2", "turn_completed")],
        "{events:?}"
    );
    let barge_in = position(&events, "voice_barge_in").expect("the second turn interrupted");
    let late = position(&events, "voice_identity_late").unwrap();
    assert!(speaker < barge_in && barge_in < terminals[0].0);
    assert!(terminals[0].0 < late && late < terminals[1].0);

    gateway.stop().await;
}

/// `(type, turn_id, person_id, confirmed)` of every identity event, in order.
fn identities(events: &[Value]) -> Vec<(String, String, Value, Value)> {
    events
        .iter()
        .filter(|event| {
            matches!(
                event["type"].as_str(),
                Some("voice_speaker" | "voice_identity_late")
            )
        })
        .map(|event| {
            (
                event["type"].as_str().unwrap_or_default().to_owned(),
                event["turn_id"].as_str().unwrap_or_default().to_owned(),
                event["person_id"].clone(),
                event["confirmed"].clone(),
            )
        })
        .collect()
}

fn finals(events: &[Value]) -> Vec<(String, String, String)> {
    events
        .iter()
        .filter(|event| event["type"] == "voice_transcript_final")
        .map(|event| {
            (
                event["turn_id"].as_str().unwrap_or_default().to_owned(),
                event["segment_id"].as_str().unwrap_or_default().to_owned(),
                event["text"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_turn_joining_two_sidecar_turns_is_never_identified_from_one_of_them() {
    // Each sidecar turn ends with its own one-segment audio, but the runtime joins both into
    // one turn of two segments: the second sidecar turn's audio covers only its last segment.
    let mut gateway = Gateway::start("two-turns-two-audio", Duration::from_secs(2)).await;
    gateway.start_voice().await;

    let events = gateway.voice_events_through_turn_terminal(1).await;
    assert_eq!(
        finals(&events),
        [("1".to_owned(), "2".to_owned(), "firstsecond".to_owned())],
        "{events:?}"
    );
    // Decided at once, without the voice: someone new and unsure, not Jack.
    assert_eq!(
        identities(&events),
        [(
            "voice_speaker".to_owned(),
            "1".to_owned(),
            Value::Null,
            Value::Bool(false)
        )],
        "{events:?}"
    );

    gateway.stop().await;
}

#[tokio::test]
async fn a_joined_turn_whose_last_sidecar_turn_has_no_audio_is_late() {
    let mut gateway = Gateway::start("two-turns-one-audio", Duration::from_millis(300)).await;
    gateway.start_voice().await;

    let events = gateway.voice_events_through_turn_terminal(1).await;
    assert_eq!(
        finals(&events),
        [("1".to_owned(), "2".to_owned(), "firstsecond".to_owned())],
        "{events:?}"
    );
    assert_eq!(
        identities(&events),
        [(
            "voice_identity_late".to_owned(),
            "1".to_owned(),
            Value::Null,
            Value::Null
        )],
        "{events:?}"
    );

    gateway.stop().await;
}

#[tokio::test]
async fn a_turn_covering_part_of_a_sidecar_turn_is_never_identified_from_all_of_it() {
    // One sidecar turn holds two finals, but the runtime ended a turn after the first: the
    // sidecar's audio covers both segments while the second runtime turn has only one.
    let mut gateway = Gateway::start(
        "one-sidecar-turn-two-runtime-turns",
        Duration::from_millis(300),
    )
    .await;
    gateway.start_voice().await;

    let events = gateway.voice_events_through_turn_terminal(2).await;
    assert_eq!(
        finals(&events),
        [
            ("1".to_owned(), "1".to_owned(), "first".to_owned()),
            ("2".to_owned(), "2".to_owned(), "second".to_owned())
        ],
        "{events:?}"
    );
    // The first turn's segment has no audio of its own while its wait runs; the second turn
    // is decided without the voice that also holds the first.
    assert_eq!(
        identities(&events),
        [
            (
                "voice_identity_late".to_owned(),
                "1".to_owned(),
                Value::Null,
                Value::Null
            ),
            (
                "voice_speaker".to_owned(),
                "2".to_owned(),
                Value::Null,
                Value::Bool(false)
            )
        ],
        "{events:?}"
    );

    gateway.stop().await;
}

#[tokio::test]
async fn a_person_enrolled_from_a_clip_is_reported_as_the_speaker_of_a_sidecar_turn() {
    let fixture = ConfiguredGateway::new("ENROLLED").await;
    let report = fixture.enrol(jack_by_name()).await;
    let lines: Vec<&str> = report.lines().collect();
    assert!(lines.contains(&"outcome\tstored"), "{report}");
    assert!(lines.contains(&"maturity\tmature"), "{report}");
    let list = fixture.list().await;
    assert!(
        list.lines()
            .any(|line| line == "2\tperson\tmature\t-\tconversation=0\tfile=2\tJack"),
        "{list}"
    );

    // Without the voice configuration's turn-audio handle the sidecar session runs at
    // version 1, no turn audio arrives, and the turn is reported late instead.
    let mut gateway = fixture.start("turn-audio-generated").await;
    gateway.start_voice().await;
    let events = gateway.voice_events_through_turn_terminal(1).await;
    let speaker = position(&events, "voice_speaker").expect("the turn's speaker was reported");
    assert_eq!(
        events[speaker]["person_id"],
        jack().get().to_string(),
        "{events:?}"
    );
    assert_eq!(events[speaker]["confirmed"], true, "{events:?}");
    assert!(
        position(&events, "voice_identity_late").is_none(),
        "{events:?}"
    );
    let terminal = turn_terminal(&events).expect("the turn ended");
    assert!(speaker < terminal, "the speaker comes before the turn ends");

    gateway.stop().await;
}

#[tokio::test]
async fn another_generated_voice_is_not_named() {
    let fixture = ConfiguredGateway::new("OTHER_VOICE").await;
    fixture.enrol(jack_by_name()).await;

    let mut gateway = fixture.start("turn-audio-generated-other").await;
    gateway.start_voice().await;
    let events = gateway.voice_events_through_turn_terminal(1).await;
    let speaker = position(&events, "voice_speaker").expect("the turn's speaker was reported");
    assert_ne!(
        events[speaker]["person_id"],
        jack().get().to_string(),
        "{events:?}"
    );
    assert_ne!(events[speaker]["confirmed"], true, "{events:?}");

    gateway.stop().await;
}

#[tokio::test]
async fn a_person_enrolled_with_another_model_file_is_someone_new_until_enrolled_again() {
    let fixture = ConfiguredGateway::new("OTHER_MODEL").await;
    fixture.enrol(jack_by_name()).await;

    // Jack's samples are from toy-speaker.onnx: under another model file he has no voice.
    fixture.use_model("toy-speaker-b.onnx");
    let mut gateway = fixture.start("turn-audio-generated").await;
    gateway.start_voice().await;
    let events = gateway.voice_events_through_turn_terminal(1).await;
    let speaker = position(&events, "voice_speaker").expect("the turn's speaker was reported");
    assert_eq!(events[speaker]["person_id"], Value::Null, "{events:?}");
    assert_eq!(events[speaker]["confirmed"], false, "{events:?}");
    gateway.stop().await;

    let report = fixture.enrol(FileEnrolmentTarget::Person(jack())).await;
    assert!(
        report.lines().any(|line| line == "outcome\tstored"),
        "{report}"
    );

    let mut gateway = fixture.start("turn-audio-generated").await;
    gateway.start_voice().await;
    let events = gateway.voice_events_through_turn_terminal(1).await;
    let speaker = position(&events, "voice_speaker").expect("the turn's speaker was reported");
    assert_eq!(
        events[speaker]["person_id"],
        jack().get().to_string(),
        "{events:?}"
    );
    assert_eq!(events[speaker]["confirmed"], true, "{events:?}");
    gateway.stop().await;
}

/// The index of the first voice event of `kind`.
fn position(events: &[Value], kind: &str) -> Option<usize> {
    events.iter().position(|event| event["type"] == kind)
}

fn is_turn_terminal(event: &Value) -> bool {
    event["type"] == "voice_turn_event"
        && matches!(
            event["event"]["type"].as_str(),
            Some("turn_completed" | "turn_failed" | "turn_cancelled")
        )
}

fn turn_terminal(events: &[Value]) -> Option<usize> {
    events.iter().position(is_turn_terminal)
}

struct Gateway {
    input: DuplexStream,
    output: FrameReader<DuplexStream>,
    session: JoinHandle<()>,
    jack: PersonId,
    _directory: Option<TempDir>,
}

impl Gateway {
    /// A protocol-4 gateway session whose voice lane runs the fake sidecar in `scenario`, with
    /// speaker identity bounded by `wait`.
    async fn start(scenario: &'static str, wait: Duration) -> Self {
        Self::start_with_turn_audio(scenario, wait, SidecarTurnAudio::new()).await
    }

    /// The same, with the sidecar speaking into `turn_audio`.
    async fn start_with_turn_audio(
        scenario: &'static str,
        wait: Duration,
        turn_audio: SidecarTurnAudio,
    ) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let model_path = directory.path().join("asr-model");
        std::fs::create_dir(&model_path).unwrap();
        let config = directory.path().join("gateway.toml");
        std::fs::write(
            &config,
            support::config_contents("http://127.0.0.1:9", None)
                + &support::voice_lane_config_contents(&model_path, "http://127.0.0.1:9"),
        )
        .unwrap();
        let adapters = GatewayConfig::load(&config).unwrap();
        let mut voice = adapters.voice.expect("the voice lane is configured");

        // The configuration's sidecar and speech provider are replaced by the fake sidecar,
        // speaking version 2 into one turn audio handle, and an in-process speech fake.
        voice.io = Arc::new(ScenarioSidecar {
            sidecar: Arc::new(MacOsVoiceSidecar::new(
                MacOsVoiceSidecarConfig::new(
                    support::fake_sidecar_binary(),
                    &model_path,
                    SystemDevice::SystemDefault,
                    false,
                    200,
                    600,
                )
                .unwrap()
                .with_turn_audio(turn_audio.clone()),
            )),
            scenario,
        });
        voice.speech = Arc::new(OneFrameSpeech);
        voice.sidecar_turn_audio = Some(turn_audio);
        let sidecar_turn_audio = voice.sidecar_turn_audio.clone();

        let database = directory.path().join("runtime.sqlite3");
        let store = SqliteMemoryStore::initialize(&database).unwrap();
        let key = Arc::new(SignatureKey::from_hex(FAKE_KEY).unwrap());
        let jack = mature_person(&store, &key, "Jack", &JACK_VOICE);

        let language: Arc<dyn GenerationLanguageModel> = Arc::new(AnsweringLanguage);
        let runtime = TextTurnRuntime::new(
            adapters.context.with_speaker_identity(),
            Arc::clone(&language),
        );
        let session = GatewaySession::new(runtime, adapters.status)
            .with_v4_control()
            .with_voice(voice, Arc::clone(&language));
        let session = attach_speaker_identity(
            session,
            GatewaySpeakerIdentity {
                settings: SpeakerIdentitySettings {
                    key,
                    policy: policy(),
                    wait,
                    file_min_kept_share: None,
                    file_min_mature_windows: None,
                    // Never loaded: the stand-in below is the embedder.
                    model: VoiceModelSettings {
                        kind: SpeakerEmbeddingKind::WeSpeaker,
                        path: PathBuf::from("/nonexistent/speaker-identity-test/voice-model.onnx"),
                        sha256: [0; 32],
                    },
                    turn_audio_record: None,
                },
                embedder: Arc::new(StandInEmbedder {
                    model: model(),
                    voice: JACK_VOICE.to_vec(),
                }),
            },
            store,
            language,
            sidecar_turn_audio,
        );

        Self::serve(session, jack, Some(directory)).await
    }

    /// Runs `session` over in-memory pipes and reads its `ready`.
    async fn serve(session: GatewaySession, jack: PersonId, directory: Option<TempDir>) -> Self {
        let (input, reader) = duplex(MAX_CLIENT_FRAME_BYTES * 2);
        let (writer, output) = duplex(MAX_CLIENT_FRAME_BYTES * 2);
        let session = tokio::spawn(async move {
            let _ = session.run(reader, writer).await;
        });
        let mut gateway = Self {
            input,
            output: FrameReader::new(output),
            session,
            jack,
            _directory: directory,
        };
        let ready = gateway.read_message().await;
        assert_eq!(ready["type"], "ready", "{ready}");
        gateway
    }

    async fn start_voice(&mut self) {
        self.write(r#"{"protocol_version":4,"type":"start_voice_session","request_id":"v-1"}"#)
            .await;
        self.read_until(|message| message["request_id"] == "v-1")
            .await
            .into_iter()
            .last()
            .filter(|message| message["type"] == "command_accepted")
            .expect("the voice session was accepted");
    }

    /// Voice events up to and including the `turns`-th turn's terminal event.
    async fn voice_events_through_turn_terminal(&mut self, turns: usize) -> Vec<Value> {
        let mut ended = 0;
        let mut events = Vec::new();
        while ended < turns {
            let message = self.read_message().await;
            if message["type"] != "voice_event" {
                continue;
            }
            let event = message["event"].clone();
            assert!(
                !matches!(
                    event["type"].as_str(),
                    Some("voice_session_ended" | "voice_session_failed")
                ),
                "the voice session ended early: {events:?} then {event}"
            );
            ended += usize::from(is_turn_terminal(&event));
            events.push(event);
        }
        events
    }

    async fn stop(mut self) {
        self.write(r#"{"protocol_version":4,"type":"stop_voice_session","request_id":"v-stop"}"#)
            .await;
        let stopped = self
            .read_until(|message| message["request_id"] == "v-stop")
            .await;
        assert_eq!(stopped.last().unwrap()["type"], "command_accepted");
        drop(self.input);
        timeout(READ_TIMEOUT, self.session)
            .await
            .expect("the gateway session ends at input EOF")
            .unwrap();
    }

    async fn write(&mut self, payload: &str) {
        self.input
            .write_all(&u32::try_from(payload.len()).unwrap().to_be_bytes())
            .await
            .unwrap();
        self.input.write_all(payload.as_bytes()).await.unwrap();
        self.input.flush().await.unwrap();
    }

    /// Messages up to and including the first that satisfies `predicate`.
    async fn read_until(&mut self, predicate: impl Fn(&Value) -> bool) -> Vec<Value> {
        let mut messages = Vec::new();
        loop {
            let message = self.read_message().await;
            let done = predicate(&message);
            messages.push(message);
            if done {
                return messages;
            }
        }
    }

    async fn read_message(&mut self) -> Value {
        let frame = timeout(READ_TIMEOUT, self.output.read_frame())
            .await
            .expect("the gateway produced no frame before the test timeout")
            .expect("the gateway frame reader failed")
            .expect("the gateway closed before answering");
        serde_json::from_slice(&frame).expect("gateway frames are JSON")
    }
}

/// One schema 3 offline configuration file with a voice lane on the fake sidecar and a
/// `[speaker_identity]` naming a toy model file, a memory store, and Jack's clip. Each session is
/// built from what `GatewayConfig::load` returns, as `main` builds it; only the speech
/// synthesizer and the language model are replaced.
struct ConfiguredGateway {
    directory: TempDir,
    config: PathBuf,
    key_env: String,
}

impl ConfiguredGateway {
    /// `name` makes the key's environment variable this test's own: tests in one process share
    /// the environment.
    async fn new(name: &str) -> Self {
        let key_env = format!("CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_{name}");
        {
            let _lock = environment_lock().lock().await;
            std::env::set_var(&key_env, FAKE_KEY);
        }
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join("asr-model")).unwrap();
        SqliteMemoryStore::initialize(directory.path().join("memory.sqlite3")).unwrap();
        let samples: Vec<i16> = synthetic_voice(300.0, 16_000, 177_600, 2)
            .iter()
            .map(|&sample| (sample * 32_767.0).round() as i16)
            .collect();
        std::fs::write(directory.path().join("jack.wav"), wav(&samples)).unwrap();
        let fixture = Self {
            config: directory.path().join("gateway.toml"),
            directory,
            key_env,
        };
        fixture.use_model("toy-speaker.onnx");
        fixture
    }

    /// Writes the configuration file, its `[speaker_identity]` naming the toy model `file`.
    fn use_model(&self, file: &str) {
        let model = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../crates/speaker-embedding/tests/fixtures/speaker-embedding")
            .join(file)
            .canonicalize()
            .unwrap();
        let digest = speaker_model_digest(&std::fs::read(&model).unwrap());
        let contents = support::schema_v3_offline_config_contents(
            "http://127.0.0.1:9",
            &self.directory.path().join("memory.sqlite3"),
        ) + &support::schema_v3_voice_lane_config_contents(
            &self.directory.path().join("asr-model"),
            "http://127.0.0.1:9",
        ) + &format!(
            "\n[speaker_identity]\nkey_env = \"{}\"\nwait_ms = 2000\nconfident_score = 0.80\npossible_score = 0.60\nmargin = 0.10\nanchor_score = 0.85\nmin_sample_ms = 1500\nmaturity_speech_ms = 5000\nrefinement_cap = 3\nfile_min_kept_share = 0.75\nfile_min_mature_windows = 2\nmodel = \"wespeaker-fbank-v1\"\nmodel_path = \"{}\"\nmodel_sha256 = \"{digest}\"\n",
            self.key_env,
            model.display()
        );
        std::fs::write(&self.config, contents).unwrap();
    }

    /// `people enrol` of Jack's clip for `target`, with the configured model; its report.
    async fn enrol(&self, target: FileEnrolmentTarget) -> String {
        let (report, result) = self
            .people(PeopleCommand::Enrol {
                target,
                audio: self.directory.path().join("jack.wav"),
                check: false,
            })
            .await;
        result.unwrap_or_else(|error| panic!("{error}: {report}"));
        report
    }

    async fn list(&self) -> String {
        let (output, result) = self.people(PeopleCommand::List).await;
        result.unwrap();
        output
    }

    async fn people(&self, command: PeopleCommand) -> (String, Result<(), String>) {
        let mut output = Vec::new();
        let result = run_people_command(&self.config, command, None, &mut output)
            .await
            .map_err(|error| error.to_string());
        (String::from_utf8(output).unwrap(), result)
    }

    /// A protocol-4 session built from the loaded configuration, its sidecar in `scenario`.
    async fn start(&self, scenario: &'static str) -> Gateway {
        let GatewayAdapters {
            context,
            voice,
            memory_store,
            speaker_identity,
            status,
            ..
        } = GatewayConfig::load(&self.config).unwrap();
        let mut voice = voice.expect("the voice lane is configured");
        let sidecar_turn_audio = voice.sidecar_turn_audio.clone();
        voice.io = Arc::new(ScenarioSidecar {
            sidecar: Arc::clone(&voice.io),
            scenario,
        });
        voice.speech = Arc::new(OneFrameSpeech);

        let language: Arc<dyn GenerationLanguageModel> = Arc::new(AnsweringLanguage);
        let runtime = TextTurnRuntime::new(context, Arc::clone(&language));
        let session = GatewaySession::new(runtime, status)
            .with_v4_control()
            .with_voice(voice, Arc::clone(&language));
        let session = attach_speaker_identity(
            session,
            speaker_identity.expect("speaker identity is configured"),
            memory_store.expect("the memory store is configured"),
            language,
            sidecar_turn_audio,
        );
        Gateway::serve(session, jack(), None).await
    }
}

/// Jack is the first person after the owner.
fn jack() -> PersonId {
    PersonId::new(2).unwrap()
}

fn jack_by_name() -> FileEnrolmentTarget {
    FileEnrolmentTarget::NewPerson {
        display: "Jack".to_owned(),
    }
}

/// A 16 kHz mono 16-bit WAV file of `samples`.
fn wav(samples: &[i16]) -> Vec<u8> {
    let data_bytes = u32::try_from(samples.len() * 2).unwrap();
    let mut bytes = Vec::with_capacity(44 + samples.len() * 2);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&16_000_u32.to_le_bytes());
    bytes.extend_from_slice(&32_000_u32.to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_bytes.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

fn model() -> SignatureModel {
    SignatureModel::new("ecapa", "1").unwrap()
}

fn policy() -> IdentityPolicy {
    IdentityPolicy {
        confident_score: 0.80,
        possible_score: 0.60,
        margin: 0.10,
        anchor_score: 0.85,
        min_sample_ms: 1_500,
        maturity_speech_ms: 5_000,
        refinement_cap: 3,
        owner_memory_score: None,
    }
}

/// A mature person with one stored voice signature.
fn mature_person(
    store: &SqliteMemoryStore,
    key: &SignatureKey,
    name: &str,
    voice: &[f32],
) -> PersonId {
    let at = UnixTimestampMillis::new(10_000).unwrap();
    let person = store
        .create_person(NewPerson::new(
            PersonName::new(name, name.to_lowercase()).unwrap(),
            false,
            at,
        ))
        .unwrap()
        .id();
    store
        .add_signature(
            key,
            person,
            VoiceSignatureDraft::new(
                model(),
                SignatureRole::Enrolment,
                voice.to_vec(),
                5_000,
                at,
                SignatureSource::Conversation(SessionId::new(1)),
            )
            .unwrap(),
        )
        .unwrap();
    store.mark_mature(person).unwrap();
    person
}

/// A sidecar adapter, started with the fake sidecar's scenario in its environment.
struct ScenarioSidecar {
    sidecar: Arc<dyn VoiceIoFactory>,
    scenario: &'static str,
}

impl VoiceIoFactory for ScenarioSidecar {
    fn start<'a>(
        &'a self,
        session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, VoiceIoSession> {
        Box::pin(async move {
            let _lock = environment_lock().lock().await;
            let _scenario = ScopedScenario::set(self.scenario);
            self.sidecar.start(session_id, cancellation).await
        })
    }
}

fn environment_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

struct ScopedScenario {
    previous: Option<OsString>,
}

impl ScopedScenario {
    fn set(scenario: &str) -> Self {
        let previous = std::env::var_os(support::SCENARIO_ENV);
        std::env::set_var(support::SCENARIO_ENV, scenario);
        Self { previous }
    }
}

impl Drop for ScopedScenario {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(previous) => std::env::set_var(support::SCENARIO_ENV, previous),
            None => std::env::remove_var(support::SCENARIO_ENV),
        }
    }
}

/// Stands in for the configured voice embedding model: every voice is the one it was given.
struct StandInEmbedder {
    model: SignatureModel,
    voice: Vec<f32>,
}

impl VoiceEmbedder for StandInEmbedder {
    fn model(&self) -> &SignatureModel {
        &self.model
    }

    fn embed(
        &self,
        _samples: Vec<f32>,
        _cancellation: CancellationToken,
    ) -> SpeakerFuture<'_, Result<Vec<f32>, conversation_protocol::RuntimeError>> {
        let voice = self.voice.clone();
        Box::pin(async move { Ok(voice) })
    }
}

/// Answers every turn at once.
struct AnsweringLanguage;

impl GenerationLanguageModel for AnsweringLanguage {
    fn stream(
        &self,
        request: GenerationLanguageRequest,
        _cancellation: CancellationToken,
    ) -> mpsc::Receiver<Result<GenerationTextDelta, AdapterError>> {
        let (sender, receiver) = mpsc::channel(1);
        sender
            .try_send(Ok(GenerationTextDelta::new(
                request.turn_id(),
                request.generation_id(),
                "fixture answer",
            )))
            .expect("the answer fits the channel");
        receiver
    }
}

/// Speaks every answer as one short frame.
struct OneFrameSpeech;

impl StreamingSpeechSynthesizer for OneFrameSpeech {
    fn stream(
        &self,
        request: StreamingSpeechRequest,
        _cancellation: CancellationToken,
    ) -> mpsc::Receiver<Result<AudioFrame, AdapterError>> {
        let frame = AudioFrame::new(
            request.turn_id(),
            request.generation_id(),
            request.utterance_id(),
            0,
            PcmFormat::new(24_000, 1, PcmSampleFormat::Signed16LittleEndian).unwrap(),
            vec![0; 960],
        )
        .unwrap();
        let (sender, receiver) = mpsc::channel(1);
        sender
            .try_send(Ok(frame))
            .expect("the frame fits the channel");
        receiver
    }
}
