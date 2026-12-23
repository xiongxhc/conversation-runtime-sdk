use std::path::{Path, PathBuf};
use std::time::Duration;

use conversation_model_adapters::synthetic_voice;
use conversation_speaker_embedding::{
    speaker_model_digest, SpeakerEmbeddingEngine, SpeakerEmbeddingError, SpeakerEmbeddingKind,
    SpeakerEmbeddingLoadError, MAX_SPEAKER_MODEL_BYTES,
};
use sha2::{Digest, Sha256};

const TOY_SPEAKER_SHA256: &str = "8c41b80a7813ff0e4d8366eab36b4e8f4e322f6a29ee8e6cbaad680ab0f7c4be";
const TOY_SPEAKER_B_SHA256: &str =
    "a72bfe0df56a530b8466b8e7bcaf9419fedc9183db8e3e9967198074af677799";
const TOY_NO_VECTOR_SHA256: &str =
    "aeb4d41441e26575bf00cdad57b38749b3da43c4080bbb2fbfd226e10959f3a8";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/speaker-embedding")
        .join(name)
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn load(kind: SpeakerEmbeddingKind, name: &str) -> SpeakerEmbeddingEngine {
    let path = fixture(name);
    let bytes = std::fs::read(&path).unwrap();
    SpeakerEmbeddingEngine::load(kind, &path, &sha256(&bytes)).unwrap()
}

fn load_error(path: &Path, digest: &[u8; 32]) -> SpeakerEmbeddingLoadError {
    match SpeakerEmbeddingEngine::load(SpeakerEmbeddingKind::WeSpeaker, path, digest) {
        Ok(_) => panic!("the model loaded"),
        Err(error) => error,
    }
}

fn voice(hz: f32, n: usize, seed: u32) -> Vec<f32> {
    synthetic_voice(hz, 16_000, n, seed)
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
    dot / (norm(a) * norm(b))
}

#[test]
fn the_toy_model_loads_and_reports_its_kind_digest_and_size() {
    let bytes = std::fs::read(fixture("toy-speaker.onnx")).unwrap();
    let engine = load(SpeakerEmbeddingKind::WeSpeaker, "toy-speaker.onnx");
    assert_eq!(engine.kind(), SpeakerEmbeddingKind::WeSpeaker);
    assert_eq!(engine.dimension(), 16);
    assert_eq!(engine.sha256_hex(), speaker_model_digest(&bytes));

    let other = load(SpeakerEmbeddingKind::ThreeDSpeaker, "toy-speaker-b.onnx");
    assert_eq!(other.kind(), SpeakerEmbeddingKind::ThreeDSpeaker);
    assert_eq!(other.dimension(), 20);
}

#[test]
fn the_toy_fixtures_are_the_committed_bytes() {
    for (name, digest) in [
        ("toy-speaker.onnx", TOY_SPEAKER_SHA256),
        ("toy-speaker-b.onnx", TOY_SPEAKER_B_SHA256),
        ("toy-no-vector.onnx", TOY_NO_VECTOR_SHA256),
    ] {
        let bytes = std::fs::read(fixture(name)).unwrap();
        assert!(bytes.len() < 8 * 1024, "{name} is {} bytes", bytes.len());
        assert_eq!(speaker_model_digest(&bytes), digest, "{name}");
    }
}

#[test]
fn one_loaded_model_embeds_inputs_of_any_length() {
    let engine = load(SpeakerEmbeddingKind::WeSpeaker, "toy-speaker.onnx");
    for n in [8_000, 16_000, 80_000, 160_000] {
        let vector = engine.embed(&voice(300.0, n, 1)).unwrap();
        assert_eq!(vector.len(), 16, "{n} samples");
        assert!(vector.iter().all(|v| v.is_finite()), "{n} samples");
        assert!(vector.iter().any(|&v| v != 0.0), "{n} samples");
    }
}

#[test]
fn the_same_generated_voice_scores_high_and_another_scores_low() {
    for kind in SpeakerEmbeddingKind::ALL {
        let engine = load(kind, "toy-speaker.onnx");
        let a1 = engine.embed(&voice(300.0, 32_000, 1)).unwrap();
        let a2 = engine.embed(&voice(300.0, 80_000, 2)).unwrap();
        let b = engine.embed(&voice(3000.0, 32_000, 3)).unwrap();
        let same = cosine(&a1, &a2);
        let other = cosine(&a1, &b);
        assert!(same >= 0.90, "{kind:?}: same voice {same}");
        assert!(other <= 0.50, "{kind:?}: another voice {other}");
    }
}

#[test]
fn inputs_outside_the_bounds_are_refused() {
    let engine = load(SpeakerEmbeddingKind::WeSpeaker, "toy-speaker.onnx");
    assert_eq!(
        engine.embed(&voice(300.0, 7_999, 1)),
        Err(SpeakerEmbeddingError::TooShort)
    );
    assert_eq!(
        engine.embed(&voice(300.0, 160_001, 1)),
        Err(SpeakerEmbeddingError::TooLong)
    );
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut samples = voice(300.0, 16_000, 1);
        samples[8_000] = bad;
        assert_eq!(
            engine.embed(&samples),
            Err(SpeakerEmbeddingError::NotFinite),
            "{bad}"
        );
    }
    assert_eq!(
        engine.embed(&[0.0; 16_000]),
        Err(SpeakerEmbeddingError::NoSignal)
    );
    assert_eq!(
        engine.embed(&[0.25; 16_000]),
        Err(SpeakerEmbeddingError::NoSignal)
    );
}

#[test]
fn a_missing_file_is_unreadable() {
    let directory = tempfile::tempdir().unwrap();
    assert_eq!(
        load_error(&directory.path().join("absent.onnx"), &[0; 32]),
        SpeakerEmbeddingLoadError::Unreadable
    );
}

#[cfg(unix)]
#[test]
fn a_directory_or_a_named_pipe_is_unreadable_without_waiting() {
    let directory = tempfile::tempdir().unwrap();
    let pipe = directory.path().join("pipe.onnx");
    let status = std::process::Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .unwrap();
    assert!(status.success());
    for path in [directory.path().to_path_buf(), pipe] {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(load_error(&path, &[0; 32]));
        });
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(2)),
            Ok(SpeakerEmbeddingLoadError::Unreadable)
        );
    }
}

#[test]
fn a_file_over_the_size_bound_is_unreadable() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("large.onnx");
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(MAX_SPEAKER_MODEL_BYTES + 1).unwrap();
    drop(file);
    assert_eq!(
        load_error(&path, &[0; 32]),
        SpeakerEmbeddingLoadError::Unreadable
    );
}

#[test]
fn another_digest_is_a_mismatch() {
    assert_eq!(
        load_error(&fixture("toy-speaker.onnx"), &[0; 32]),
        SpeakerEmbeddingLoadError::DigestMismatch
    );
}

#[test]
fn bytes_that_are_not_a_model_do_not_load() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("noise.onnx");
    let bytes = [0x5A; 1_024];
    std::fs::write(&path, bytes).unwrap();
    assert_eq!(
        load_error(&path, &sha256(&bytes)),
        SpeakerEmbeddingLoadError::NotLoadable
    );
}

#[test]
fn a_model_that_gives_no_vector_is_refused() {
    let path = fixture("toy-no-vector.onnx");
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        load_error(&path, &sha256(&bytes)),
        SpeakerEmbeddingLoadError::NoVector
    );
}

#[test]
fn the_engine_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SpeakerEmbeddingEngine>();
}

#[test]
fn kind_names_parse_back_and_nothing_else_does() {
    assert_eq!(SpeakerEmbeddingKind::WeSpeaker.name(), "wespeaker-fbank-v1");
    assert_eq!(
        SpeakerEmbeddingKind::ThreeDSpeaker.name(),
        "3dspeaker-fbank-v1"
    );
    for kind in SpeakerEmbeddingKind::ALL {
        assert_eq!(SpeakerEmbeddingKind::parse(kind.name()), Some(kind));
    }
    for name in ["", "wespeaker", "WESPEAKER-FBANK-V1"] {
        assert_eq!(SpeakerEmbeddingKind::parse(name), None, "{name:?}");
    }
}
