use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use conversation_memory::{
    MemoryStore, PeopleStore, SignatureKey, SignatureModel, SignatureRole, SignatureSource,
    SqliteMemoryStore, VoiceSignatureDraft,
};
use conversation_protocol::{
    MemoryConfidence, MemoryDraft, MemoryKind, MemoryProvenance, MemoryProvenanceKind,
    MemoryRetention, PersonId, RuntimeError, SessionId, UnixTimestampMillis,
};
use conversation_runtime::{IdentityPolicy, SpeakerFuture, TextTurnRuntime, VoiceEmbedder};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use super::{load_toml, GatewayConfig, ProviderEndpointOverrides, SpeakerIdentityConfig};

/// Deliberately fake signature keys: 64 hexadecimal characters, nothing more.
const SPEAKER_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER_SPEAKER_KEY: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

/// An absolute model path that names no file, so only a test embedder lets the section load.
const MISSING_MODEL_PATH: &str = "/nonexistent/speaker-identity-test/voice-model.onnx";

/// Values from the runtime's own test policy, and a model file that does not exist.
fn section(key_env: &str) -> String {
    format!(
        "key_env = \"{key_env}\"\nwait_ms = 1000\nconfident_score = 0.80\npossible_score = 0.60\nmargin = 0.10\nanchor_score = 0.85\nmin_sample_ms = 1500\nmaturity_speech_ms = 5000\nrefinement_cap = 3\nmodel = \"wespeaker-fbank-v1\"\nmodel_path = \"{MISSING_MODEL_PATH}\"\nmodel_sha256 = \"{}\"\n",
        "0".repeat(64)
    )
}

fn initialized_store(directory: &Path) -> (PathBuf, SqliteMemoryStore) {
    let database = directory.join("runtime.sqlite3");
    SqliteMemoryStore::initialize(&database).unwrap();
    let store = SqliteMemoryStore::open(&database).unwrap();
    (database, store)
}

/// Stores one voice signature for the owner under `key_hex`, which binds the store to it.
fn store_a_signature(database: &Path, key_hex: &str) {
    let store = SqliteMemoryStore::open(database).unwrap();
    let draft = VoiceSignatureDraft::new(
        SignatureModel::new("ecapa", "1").unwrap(),
        SignatureRole::Enrolment,
        vec![1.0, 0.5],
        1_800,
        UnixTimestampMillis::new(1_000).unwrap(),
        SignatureSource::Conversation(SessionId::new(7)),
    )
    .unwrap();
    store
        .add_signature(
            &SignatureKey::from_hex(key_hex).unwrap(),
            PersonId::OWNER,
            draft,
        )
        .unwrap();
}

/// Schema 3, offline, with `[memory]` on `database` and a complete `[speaker_identity]`.
fn config(database: &Path, key_env: &str) -> String {
    format!(
        r#"schema_version = 3
privacy_mode = "local-only"

[language]
backend = "ollama-compatible"
execution = "local"
provider = "local-language"
provider_host = "language-host"
endpoint = "http://127.0.0.1:11434"
model = "local-model-id"
thinking = false
temperature = 0.7
seed = 42
num_predict = 1024
num_ctx = 8192
max_assistant_content_bytes = 65536

[persona]
mode = "direct-answer"
warmth = 80
humor = 60
teasing = 40
initiative = 35
directness = 80
intimacy = 30
verbosity = 20
follow_up_frequency = 25

[[provider_hosts]]
id = "language-host"
ownership = "external"
readiness_url = "http://127.0.0.1:11434/api/tags"
startup_timeout_ms = 5000
environment = "inherit"

[memory]
database = "{}"
maximum_items = 4
maximum_bytes = 4096

[speaker_identity]
{}"#,
        database.to_string_lossy().replace('\\', "\\\\"),
        section(key_env)
    )
}

/// Stands in for the configured voice embedding model, whose file these tests do not supply.
struct StandInEmbedder {
    model: SignatureModel,
}

impl VoiceEmbedder for StandInEmbedder {
    fn model(&self) -> &SignatureModel {
        &self.model
    }

    fn embed(
        &self,
        _samples: Vec<f32>,
        _cancellation: CancellationToken,
    ) -> SpeakerFuture<'_, Result<Vec<f32>, RuntimeError>> {
        Box::pin(async { Ok(vec![1.0, 0.0, 0.0, 0.0]) })
    }
}

fn stand_in_embedder() -> Arc<dyn VoiceEmbedder> {
    Arc::new(StandInEmbedder {
        model: SignatureModel::new("ecapa", "1").unwrap(),
    })
}

#[test]
fn settings_carry_the_key_the_policy_and_the_wait() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_SETTINGS";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let (_, store) = initialized_store(fixture.path());
    let section: SpeakerIdentityConfig = toml::from_str(&section(key_env)).unwrap();

    let settings = section.settings(&store).unwrap();

    assert_eq!(
        settings.policy,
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
    );
    assert_eq!(settings.wait, Duration::from_millis(1_000));
    // The carried key is the configured one, and the store is now bound to it.
    store.verify_signature_key(&settings.key).unwrap();
    store
        .verify_signature_key(&SignatureKey::from_hex(SPEAKER_KEY).unwrap())
        .unwrap();
    // Another key is accepted while the store holds no signature.
    store
        .verify_signature_key(&SignatureKey::from_hex(OTHER_SPEAKER_KEY).unwrap())
        .unwrap();
}

#[test]
fn the_owner_memory_score_is_optional_and_reaches_the_policy() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_OWNER_MEMORY";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let (_, store) = initialized_store(fixture.path());
    let settings = |value: &str| {
        let text = format!("{}\nowner_memory_score = {value}\n", section(key_env));
        toml::from_str::<SpeakerIdentityConfig>(&text)
            .unwrap()
            .settings(&store)
    };

    assert_eq!(
        settings("0.7").unwrap().policy.owner_memory_score,
        Some(0.7)
    );
    assert!(settings("0.2").is_err(), "below possible_score");
}

#[test]
fn a_test_voice_embedder_stands_in_for_the_model_file() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_EMBEDDER";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let (database, _) = initialized_store(fixture.path());
    let path = fixture.path().join("gateway.toml");
    std::fs::write(&path, config(&database, key_env)).unwrap();

    // Without an embedder the configured model file is read, and it does not exist.
    let expected = "speaker identity model file could not be read";
    assert_eq!(
        GatewayConfig::load(&path).unwrap_err().to_string(),
        expected
    );

    let adapters =
        GatewayConfig::load_with_test_voice_embedder(&path, stand_in_embedder()).unwrap();
    assert!(adapters.memory_store.is_some());

    // The stand-in replaces only the model load; every earlier check still applies, to both
    // loaders. A store
    // that holds a signature keeps its key.
    store_a_signature(&database, SPEAKER_KEY);
    let other = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_EMBEDDER_OTHER";
    std::env::set_var(other, OTHER_SPEAKER_KEY);
    std::fs::write(&path, config(&database, other)).unwrap();
    assert_eq!(
        GatewayConfig::load_with_test_voice_embedder(&path, stand_in_embedder())
            .unwrap_err()
            .to_string(),
        "speaker identity key does not match the key this memory store's voice signatures were stored with"
    );
    assert_eq!(
        GatewayConfig::load(&path).unwrap_err().to_string(),
        "speaker identity key does not match the key this memory store's voice signatures were stored with"
    );
    std::fs::write(
        &path,
        config(&database, key_env).replacen("wait_ms = 1000", "wait_ms = 5001", 1),
    )
    .unwrap();
    assert_eq!(
        GatewayConfig::load_with_test_voice_embedder(&path, stand_in_embedder())
            .unwrap_err()
            .to_string(),
        "speaker identity wait_ms must be within 100..=5000"
    );
    assert_eq!(
        GatewayConfig::load(&path).unwrap_err().to_string(),
        "speaker identity wait_ms must be within 100..=5000"
    );
}

/// An offline voice lane whose recognition runs in the voice sidecar, with its model directory
/// and a never-started sidecar executable under `directory`.
fn sidecar_voice(directory: &Path) -> String {
    let model_path = directory.join("asr-model");
    std::fs::create_dir(&model_path).unwrap();
    let sidecar = directory.join("voice-sidecar");
    std::fs::write(&sidecar, "#!/bin/sh\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = |path: &Path| path.to_string_lossy().replace('\\', "\\\\");
    format!(
        r#"
[[provider_hosts]]
id = "speech-host"
ownership = "external"
readiness_url = "http://127.0.0.1:8000/health"
startup_timeout_ms = 5000
environment = "inherit"

[voice.capture]
device = "system-default"

[voice.turn]
speech_start_ms = 200
final_silence_ms = 600

[voice.asr]
backend = "whisperkit"
execution = "local"
provider = "local-speech-recognition"
model_path = "{}"
download = false

[voice.speech]
backend = "openai-compatible"
execution = "local"
provider = "local-speech-synthesis"
provider_host = "speech-host"
mode = "streaming"
streaming_interval = 0.2
endpoint = "http://127.0.0.1:8000/v1"
model = "local-speech-model"
voice = "local-voice"
speed = 1.0
language = "auto"
instructions = "Speak clearly."
max_tokens = 128
repetition_penalty = 1.0
max_text_bytes = 4096
max_audio_bytes = 8388608

[voice.audio]
backend = "managed-sidecar"
execution = "local"
provider = "local-audio"
sidecar_executable = "{}"
max_error_bytes = 65536
"#,
        path(&model_path),
        path(&sidecar)
    )
}

#[test]
fn a_configured_section_builds_the_identity_adapters() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_ADAPTERS";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let (database, _) = initialized_store(fixture.path());
    let path = fixture.path().join("gateway.toml");
    let voice = sidecar_voice(fixture.path());
    std::fs::write(&path, config(&database, key_env) + &voice).unwrap();

    let adapters =
        GatewayConfig::load_with_test_voice_embedder(&path, stand_in_embedder()).unwrap();

    let identity = adapters
        .speaker_identity
        .as_ref()
        .expect("the section builds speaker identity");
    assert_eq!(identity.settings.wait, Duration::from_millis(1_000));
    assert_eq!(
        identity.embedder.model(),
        &SignatureModel::new("ecapa", "1").unwrap()
    );
    assert!(adapters.context.speaker_identity_enabled());
    assert!(
        adapters
            .voice
            .as_ref()
            .expect("the voice lane is configured")
            .sidecar_turn_audio
            .is_some(),
        "recognition in the sidecar collects each turn's audio"
    );
}

#[test]
fn without_the_section_nothing_is_built() {
    let fixture = tempfile::tempdir().unwrap();
    let (database, _) = initialized_store(fixture.path());
    let path = fixture.path().join("gateway.toml");
    let without_section = config(&database, "UNUSED")
        .split("\n[speaker_identity]")
        .next()
        .unwrap()
        .to_owned();
    let voice = sidecar_voice(fixture.path());
    std::fs::write(&path, without_section + &voice).unwrap();

    for adapters in [
        GatewayConfig::load(&path).unwrap(),
        GatewayConfig::load_with_test_voice_embedder(&path, stand_in_embedder()).unwrap(),
    ] {
        assert!(adapters.speaker_identity.is_none());
        assert!(!adapters.context.speaker_identity_enabled());
        assert!(adapters
            .voice
            .as_ref()
            .expect("the voice lane is configured")
            .sidecar_turn_audio
            .is_none());
    }
}

#[test]
fn file_min_kept_share_is_optional_and_checked_when_present() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_KEPT_SHARE";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let (_, store) = initialized_store(fixture.path());
    let with_share = |value: &str| format!("{}file_min_kept_share = {value}\n", section(key_env));

    let absent: SpeakerIdentityConfig = toml::from_str(&section(key_env)).unwrap();
    assert_eq!(absent.settings(&store).unwrap().file_min_kept_share, None);

    for (value, expected) in [("1.0", 1.0), ("0.5", 0.5)] {
        let present: SpeakerIdentityConfig = toml::from_str(&with_share(value)).unwrap();
        assert_eq!(
            present.settings(&store).unwrap().file_min_kept_share,
            Some(expected)
        );
    }

    for value in ["0", "0.0", "-0.5", "1.01", "nan", "inf"] {
        let refused: SpeakerIdentityConfig = toml::from_str(&with_share(value)).unwrap();
        assert_eq!(
            refused
                .settings(&store)
                .err()
                .map(|error| error.to_string()),
            Some("speaker identity file_min_kept_share must be above 0 and at most 1".to_owned()),
            "{value}"
        );
    }

    for value in ["\"half\"", "true"] {
        assert!(
            toml::from_str::<SpeakerIdentityConfig>(&with_share(value)).is_err(),
            "{value}"
        );
    }

    // The gateway's own loader applies the same check.
    let database = fixture.path().join("runtime.sqlite3");
    let path = fixture.path().join("gateway.toml");
    std::fs::write(
        &path,
        config(&database, key_env) + "file_min_kept_share = 1.01\n",
    )
    .unwrap();
    assert_eq!(
        GatewayConfig::people_access(&path)
            .err()
            .map(|error| error.to_string()),
        Some("speaker identity file_min_kept_share must be above 0 and at most 1".to_owned())
    );
}

#[test]
fn file_min_mature_windows_is_optional_and_checked_when_present() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_MATURE_WINDOWS";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let (_, store) = initialized_store(fixture.path());
    let with_windows =
        |value: &str| format!("{}file_min_mature_windows = {value}\n", section(key_env));

    let absent: SpeakerIdentityConfig = toml::from_str(&section(key_env)).unwrap();
    assert_eq!(
        absent.settings(&store).unwrap().file_min_mature_windows,
        None
    );

    for (value, expected) in [("1", 1), ("4", 4)] {
        let present: SpeakerIdentityConfig = toml::from_str(&with_windows(value)).unwrap();
        assert_eq!(
            present.settings(&store).unwrap().file_min_mature_windows,
            Some(expected)
        );
    }

    let zero: SpeakerIdentityConfig = toml::from_str(&with_windows("0")).unwrap();
    assert_eq!(
        zero.settings(&store).err().map(|error| error.to_string()),
        Some("speaker identity file_min_mature_windows must be at least 1".to_owned())
    );

    // With `refinement_cap = 3`, a file run can store at most 64 - 3 = 61 samples.
    let most: SpeakerIdentityConfig = toml::from_str(&with_windows("61")).unwrap();
    assert_eq!(
        most.settings(&store).unwrap().file_min_mature_windows,
        Some(61)
    );
    let beyond: SpeakerIdentityConfig = toml::from_str(&with_windows("62")).unwrap();
    assert_eq!(
        beyond.settings(&store).err().map(|error| error.to_string()),
        Some(
            "speaker identity file_min_mature_windows must leave room within a person's sample limit"
                .to_owned()
        )
    );

    for value in ["-1", "1.5", "\"two\"", "true"] {
        assert!(
            toml::from_str::<SpeakerIdentityConfig>(&with_windows(value)).is_err(),
            "{value}"
        );
    }

    // The gateway starts without it, and its own loaders refuse 0 the same way.
    let database = fixture.path().join("runtime.sqlite3");
    let path = fixture.path().join("gateway.toml");
    std::fs::write(&path, config(&database, key_env)).unwrap();
    assert!(GatewayConfig::load_with_test_voice_embedder(&path, stand_in_embedder()).is_ok());
    std::fs::write(
        &path,
        config(&database, key_env) + "file_min_mature_windows = 0\n",
    )
    .unwrap();
    assert_eq!(
        GatewayConfig::load_with_test_voice_embedder(&path, stand_in_embedder())
            .err()
            .map(|error| error.to_string()),
        Some("speaker identity file_min_mature_windows must be at least 1".to_owned())
    );
    assert_eq!(
        GatewayConfig::people_access(&path)
            .err()
            .map(|error| error.to_string()),
        Some("speaker identity file_min_mature_windows must be at least 1".to_owned())
    );
    std::fs::write(
        &path,
        config(&database, key_env) + "file_min_mature_windows = 62\n",
    )
    .unwrap();
    assert_eq!(
        GatewayConfig::people_access(&path)
            .err()
            .map(|error| error.to_string()),
        Some(
            "speaker identity file_min_mature_windows must leave room within a person's sample limit"
                .to_owned()
        )
    );
}

/// A language endpoint that answers one request with an empty completion and returns its body.
async fn one_language_request(listener: TcpListener) -> String {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    let body_start = loop {
        let mut buffer = [0_u8; 4_096];
        let read = stream.read(&mut buffer).await.unwrap();
        assert_ne!(read, 0, "the request ended early");
        request.extend_from_slice(&buffer[..read]);
        if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
    };
    let length: usize = String::from_utf8_lossy(&request[..body_start])
        .to_lowercase()
        .lines()
        .find_map(|line| line.strip_prefix("content-length:")?.trim().parse().ok())
        .unwrap();
    while request.len() < body_start + length {
        let mut buffer = [0_u8; 4_096];
        let read = stream.read(&mut buffer).await.unwrap();
        assert_ne!(read, 0, "the request ended early");
        request.extend_from_slice(&buffer[..read]);
    }
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: [DONE]\n\n")
        .await
        .unwrap();
    String::from_utf8_lossy(&request[body_start..]).into_owned()
}

#[tokio::test]
async fn a_remote_language_model_is_never_sent_a_stored_memory() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_REMOTE_LANGUAGE";
    let credential_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_LANGUAGE_CREDENTIAL";
    std::env::set_var(key_env, SPEAKER_KEY);
    std::env::set_var(credential_env, "fake-not-a-real-credential-0000");
    let fixture = tempfile::tempdir().unwrap();
    let (database, store) = initialized_store(fixture.path());
    let at = UnixTimestampMillis::new(1_000).unwrap();
    store
        .create(
            MemoryDraft::new(
                MemoryKind::Semantic,
                "the dentist appointment is on friday",
                MemoryProvenance::new(
                    MemoryProvenanceKind::UserProvided,
                    "config-test",
                    at,
                    "local-user",
                    None,
                )
                .unwrap(),
                MemoryConfidence::new(900).unwrap(),
                at,
                MemoryRetention::UntilDeleted,
            )
            .unwrap(),
        )
        .unwrap();
    let path = fixture.path().join("gateway.toml");
    let online = config(&database, key_env)
        .replacen(
            "privacy_mode = \"local-only\"",
            "profile = \"online\"\nprivacy_mode = \"cloud\"",
            1,
        )
        .replacen("\"ollama-compatible\"", "\"openai-compatible\"", 1)
        .replacen("execution = \"local\"", "execution = \"remote\"", 1)
        .replacen(
            "provider_host = \"language-host\"",
            &format!("credential_env = \"{credential_env}\""),
            1,
        )
        .replacen(
            "endpoint = \"http://127.0.0.1:11434\"",
            "endpoint = \"https://api.example.invalid/v1\"",
            1,
        );
    std::fs::write(&path, online).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let language = format!("http://{}/v1", listener.local_addr().unwrap());
    let adapters = load_toml(&path)
        .unwrap()
        .build_adapters_with_provider_endpoints(
            Some(ProviderEndpointOverrides {
                language: &language,
                recognition: "",
                speech: "",
            }),
            Some(stand_in_embedder()),
        )
        .unwrap();
    let request = tokio::spawn(one_language_request(listener));

    let _turn = TextTurnRuntime::new(adapters.context, adapters.language)
        .start_turn("when is the dentist appointment")
        .await
        .unwrap();
    let body = tokio::time::timeout(Duration::from_secs(10), request)
        .await
        .expect("the language model was asked")
        .unwrap();

    assert!(body.contains("when is the dentist appointment"), "{body}");
    assert!(!body.contains("on friday"), "{body}");
}
