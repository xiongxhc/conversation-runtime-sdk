//! Tests against a real voice embedding model file. Each returns at once unless
//! `CONVERSATION_SPEAKER_MODEL_PATH` and `CONVERSATION_SPEAKER_MODEL_KIND` are both set;
//! the gates run without a model file.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use conversation_model_adapters::synthetic_voice;
use conversation_speaker_embedding::{
    SpeakerEmbeddingEngine, SpeakerEmbeddingKind, MAX_EMBEDDING_SAMPLES, MIN_EMBEDDING_SAMPLES,
};
use sha2::{Digest, Sha256};

fn model() -> Option<(SpeakerEmbeddingKind, PathBuf)> {
    let path = std::env::var_os("CONVERSATION_SPEAKER_MODEL_PATH")?;
    let kind = std::env::var("CONVERSATION_SPEAKER_MODEL_KIND").ok()?;
    let kind = SpeakerEmbeddingKind::parse(&kind).expect("an unknown model kind");
    Some((kind, PathBuf::from(path)))
}

fn load(kind: SpeakerEmbeddingKind, path: &Path) -> SpeakerEmbeddingEngine {
    let digest: [u8; 32] = Sha256::digest(std::fs::read(path).unwrap()).into();
    SpeakerEmbeddingEngine::load(kind, path, &digest).unwrap()
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/speaker-embedding")
        .join(name)
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
    dot / (norm(a) * norm(b))
}

fn usable(vector: &[f32], dimension: usize) -> bool {
    vector.len() == dimension
        && vector.iter().all(|v| v.is_finite())
        && vector.iter().any(|&v| v != 0.0)
}

#[test]
fn the_engine_matches_the_publishers_reference() {
    let Some((kind, path)) = model() else { return };
    let engine = load(kind, &path);
    for signal in ["sweep", "gated"] {
        let samples: Vec<f32> = std::fs::read(fixture(&format!("signal-{signal}.s16le")))
            .unwrap()
            .chunks_exact(2)
            .map(|pair| f32::from(i16::from_le_bytes([pair[0], pair[1]])) / 32_768.0)
            .collect();
        let ours = engine.embed(&samples).unwrap();
        let name = format!("reference-{}-{signal}.f32le", &engine.sha256_hex()[..16]);
        let reference: Vec<f32> = std::fs::read(fixture(&name))
            .unwrap_or_else(|_| panic!("no reference file {name}"))
            .chunks_exact(4)
            .map(|bytes| f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
            .collect();
        assert_eq!(ours.len(), reference.len(), "{signal}");
        let similarity = cosine(&ours, &reference);
        assert!(similarity >= 0.999, "{signal}: {similarity}");
    }
}

#[test]
fn the_model_gives_a_usable_vector_at_the_shortest_and_longest_input() {
    let Some((kind, path)) = model() else { return };
    let engine = load(kind, &path);
    for n in [MIN_EMBEDDING_SAMPLES, MAX_EMBEDDING_SAMPLES] {
        let vector = engine.embed(&synthetic_voice(300.0, 16_000, n, 1)).unwrap();
        assert!(usable(&vector, engine.dimension()), "{n} samples");
    }
}

#[test]
fn ten_seconds_embed_time_is_printed() {
    let Some((kind, path)) = model() else { return };
    let digest: [u8; 32] = Sha256::digest(std::fs::read(&path).unwrap()).into();
    let started = Instant::now();
    let engine = SpeakerEmbeddingEngine::load(kind, &path, &digest).unwrap();
    let load_time = started.elapsed();
    let samples = synthetic_voice(300.0, 16_000, MAX_EMBEDDING_SAMPLES, 1);
    let mut times: Vec<Duration> = (0..20)
        .map(|_| {
            let started = Instant::now();
            engine.embed(&samples).unwrap();
            started.elapsed()
        })
        .collect();
    times.sort();
    let median = (times[9] + times[10]) / 2;
    // Nearest rank: the 19th of 20.
    let p95 = times[18];
    println!(
        "median_us={} p95_us={} load_us={} dimension={}",
        median.as_micros(),
        p95.as_micros(),
        load_time.as_micros(),
        engine.dimension()
    );
}
