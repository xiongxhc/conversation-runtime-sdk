// The runtime's shared speaker fakes; this test moved here with the embedder it tests.
#[path = "../../runtime/tests/support/mod.rs"]
mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use conversation_memory::SignatureModel;
use conversation_memory::{PeopleStore, PersonMaturity, SignatureKey, SqliteMemoryStore};
use conversation_model_adapters::synthetic_voice;
use conversation_protocol::{PersonId, RuntimeErrorKind, RuntimeStage, SessionId};
use conversation_runtime::{
    FileEnrolment, FileEnrolmentOutcome, FileEnrolmentRequest, FileEnrolmentTarget, Speaker,
    SpeakerFuture, SpeakerIdentityStage, StageOutcome, TurnAudio, TurnAudioSource,
    TurnVoiceRequest, VoiceEmbedder,
};
use conversation_speaker_embedding::{
    speaker_model_digest, ModelVoiceEmbedder, SpeakerEmbeddingEngine, SpeakerEmbeddingKind,
};
use support::speaker_fakes::{at, policy, FakeClaims};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

const SHARE: f32 = 0.75;
/// The generated 11.1 s clip gives two kept windows.
const MATURE_WINDOWS: usize = 2;
const MODEL_A: &str = "toy-speaker.onnx";
const MODEL_B: &str = "toy-speaker-b.onnx";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/speaker-embedding")
        .join(name)
}

fn digest_hex(name: &str) -> String {
    speaker_model_digest(&std::fs::read(fixture(name)).unwrap())
}

fn digest_bytes(name: &str) -> [u8; 32] {
    let hex = digest_hex(name);
    let mut bytes = [0_u8; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).unwrap();
    }
    bytes
}

fn engine(name: &str) -> SpeakerEmbeddingEngine {
    SpeakerEmbeddingEngine::load(
        SpeakerEmbeddingKind::WeSpeaker,
        &fixture(name),
        &digest_bytes(name),
    )
    .unwrap()
}

fn embedder(name: &str) -> Arc<ModelVoiceEmbedder> {
    Arc::new(ModelVoiceEmbedder::new(engine(name)).unwrap())
}

/// Gives every turn the same samples, as the turn's own single final segment.
struct SignalAudio(Vec<f32>);

impl TurnAudioSource for SignalAudio {
    fn turn_audio(
        &self,
        _session: SessionId,
        _segment_id: u64,
        _cancellation: CancellationToken,
    ) -> SpeakerFuture<'_, Option<TurnAudio>> {
        let samples = self.0.clone();
        Box::pin(async move {
            Some(TurnAudio {
                samples,
                playback_overlap: false,
                final_segments: 1,
                speech_ms: 1_600,
            })
        })
    }
}

struct Fixture {
    _temporary: TempDir,
    store: Arc<SqliteMemoryStore>,
    key: Arc<SignatureKey>,
}

impl Fixture {
    fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let store = Arc::new(
            SqliteMemoryStore::initialize(temporary.path().join("runtime.sqlite3")).unwrap(),
        );
        Self {
            _temporary: temporary,
            store,
            key: Arc::new(SignatureKey::from_hex(&"11".repeat(32)).unwrap()),
        }
    }

    /// Enrols Jack from a generated clip and returns his identifier.
    async fn enrol_jack(&self, embedder: Arc<ModelVoiceEmbedder>) -> PersonId {
        let report = FileEnrolment {
            store: self.store.clone(),
            key: self.key.clone(),
            embedder,
            policy: policy(),
            min_kept_share: SHARE,
            min_mature_windows: MATURE_WINDOWS,
        }
        .run(
            FileEnrolmentRequest {
                target: FileEnrolmentTarget::NewPerson {
                    display: "Jack".to_owned(),
                },
                samples: synthetic_voice(300.0, 16_000, 177_600, 2),
                at: at(),
                check: false,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(report.outcome, FileEnrolmentOutcome::Stored);
        assert_eq!(report.maturity, Some(PersonMaturity::Mature));
        report.person.unwrap()
    }

    async fn hear(&self, embedder: Arc<ModelVoiceEmbedder>, samples: Vec<f32>) -> StageOutcome {
        let stage = SpeakerIdentityStage::new(
            self.store.clone(),
            self.key.clone(),
            policy(),
            Duration::from_secs(10),
            Arc::new(SignalAudio(samples)),
            embedder,
            Arc::new(FakeClaims::new()),
        );
        let session = stage.start_session(SessionId::new(7)).unwrap();
        session
            .identify(
                TurnVoiceRequest {
                    segment_id: 1,
                    transcript: "what a lovely morning".to_owned(),
                    final_segments: 1,
                    barge_in: false,
                    at: at(),
                },
                CancellationToken::new(),
            )
            .await
    }
}

fn someone_new(outcome: &StageOutcome) -> bool {
    matches!(outcome, StageOutcome::Identified(identity)
        if identity.label.speaker == Speaker::SomeoneNew && identity.memory_subject.is_none())
}

#[test]
fn the_signature_model_is_the_kinds_name_and_the_files_digest() {
    let embedder = ModelVoiceEmbedder::new(engine(MODEL_A)).unwrap();
    assert_eq!(
        embedder.model(),
        &SignatureModel::new("wespeaker-fbank-v1", digest_hex(MODEL_A)).unwrap()
    );
    assert_eq!(embedder.dimension(), 16);
}

#[test]
fn two_files_of_one_kind_are_two_signature_models() {
    let a = ModelVoiceEmbedder::new(engine(MODEL_A)).unwrap();
    let b = ModelVoiceEmbedder::new(engine(MODEL_B)).unwrap();
    assert_eq!(a.model().id(), b.model().id());
    assert_ne!(a.model(), b.model());
}

#[tokio::test]
async fn the_embedder_returns_the_engines_vector() {
    let samples = synthetic_voice(300.0, 16_000, 32_000, 1);
    let expected = engine(MODEL_A).embed(&samples).unwrap();
    let vector = embedder(MODEL_A)
        .embed(samples, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(vector, expected);
}

#[tokio::test]
async fn a_cancelled_embedding_gives_no_vector() {
    let embedder = embedder(MODEL_A);
    let token = CancellationToken::new();
    token.cancel();
    let started = Instant::now();
    let error = embedder
        .embed(synthetic_voice(300.0, 16_000, 160_000, 1), token)
        .await
        .unwrap_err();
    assert!(started.elapsed() < Duration::from_millis(100));
    assert_eq!(error.kind(), RuntimeErrorKind::Adapter);
    assert_eq!(error.stage(), RuntimeStage::Memory);
    assert_eq!(error.message(), "the voice embedding was cancelled");
}

#[tokio::test]
async fn a_generated_voice_enrolled_from_a_file_is_identified_in_a_session() {
    let fixture = Fixture::new();
    let embedder = embedder(MODEL_A);
    let jack = fixture.enrol_jack(embedder.clone()).await;

    let outcome = fixture
        .hear(embedder.clone(), synthetic_voice(300.0, 16_000, 32_000, 5))
        .await;
    let StageOutcome::Identified(identity) = outcome else {
        panic!("the turn was not identified: {outcome:?}");
    };
    assert_eq!(
        identity.label.speaker,
        Speaker::Person {
            person: jack,
            name: Some("Jack".to_owned()),
        }
    );
    assert!(identity.label.confirmed);
    assert_eq!(identity.memory_subject, Some(jack));

    let outcome = fixture
        .hear(embedder, synthetic_voice(3000.0, 16_000, 32_000, 5))
        .await;
    assert!(someone_new(&outcome), "{outcome:?}");
}

#[tokio::test]
async fn a_turn_too_short_for_the_model_proceeds_with_no_voice_and_is_not_late() {
    let fixture = Fixture::new();
    let embedder = embedder(MODEL_A);
    fixture.enrol_jack(embedder.clone()).await;

    let mut broken = synthetic_voice(300.0, 16_000, 32_000, 5);
    broken[16_000] = f32::NAN;
    for samples in [
        synthetic_voice(300.0, 16_000, 4_000, 5),
        vec![0.0; 16_000],
        broken,
    ] {
        let outcome = fixture.hear(embedder.clone(), samples).await;
        assert!(someone_new(&outcome), "{outcome:?}");
    }
}

#[tokio::test]
async fn a_person_enrolled_with_one_model_file_is_unknown_to_another() {
    let fixture = Fixture::new();
    let a = embedder(MODEL_A);
    let b = embedder(MODEL_B);
    let jack = fixture.enrol_jack(a.clone()).await;
    let before = fixture.store.signatures(&fixture.key, a.model()).unwrap();
    assert_eq!(before.len(), 2);
    assert!(before.iter().all(|signature| signature.person() == jack));

    let outcome = fixture
        .hear(b.clone(), synthetic_voice(300.0, 16_000, 32_000, 5))
        .await;
    assert!(someone_new(&outcome), "{outcome:?}");
    assert!(fixture
        .store
        .signatures(&fixture.key, b.model())
        .unwrap()
        .is_empty());
    assert_eq!(
        fixture.store.signatures(&fixture.key, a.model()).unwrap(),
        before
    );
}
