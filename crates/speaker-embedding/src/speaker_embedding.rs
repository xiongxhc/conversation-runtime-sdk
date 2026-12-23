//! Voice embedding engine: one ONNX model file, checked and loaded with `tract`, that turns
//! 16 kHz mono samples into a vector.
//!
//! The engine knows the two publishers' audio preparations and nothing of people, the
//! store or the runtime's traits. It never logs, and its errors carry no path, sample or
//! file content.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use conversation_model_adapters::synthetic_voice;
use sha2::{Digest, Sha256};
use tract_onnx::prelude::*;
use tract_onnx::tract_core::dims;

use crate::speaker_fbank::{Fbank, FbankOptions, FbankWindow, FBANK_BINS};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpeakerEmbeddingKind {
    WeSpeaker,
    ThreeDSpeaker,
}

impl SpeakerEmbeddingKind {
    pub const ALL: [Self; 2] = [Self::WeSpeaker, Self::ThreeDSpeaker];

    /// "wespeaker-fbank-v1" and "3dspeaker-fbank-v1". The name changes whenever the kind's
    /// audio preparation changes.
    pub const fn name(self) -> &'static str {
        match self {
            Self::WeSpeaker => "wespeaker-fbank-v1",
            Self::ThreeDSpeaker => "3dspeaker-fbank-v1",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    /// WeSpeaker: Hamming, 32768.0. ThreeDSpeaker: Povey, 1.0.
    pub const fn fbank(self) -> FbankOptions {
        match self {
            Self::WeSpeaker => FbankOptions {
                window: FbankWindow::Hamming,
                sample_scale: 32_768.0,
            },
            Self::ThreeDSpeaker => FbankOptions {
                window: FbankWindow::Povey,
                sample_scale: 1.0,
            },
        }
    }
}

pub const MAX_SPEAKER_MODEL_BYTES: u64 = 512 * 1024 * 1024;
/// 0.5 s at 16 kHz.
pub const MIN_EMBEDDING_SAMPLES: usize = 8_000;
/// 10 s at 16 kHz.
pub const MAX_EMBEDDING_SAMPLES: usize = 160_000;
const MAX_EMBEDDING_DIMENSION: usize = 4_096;

/// Lower-case SHA-256 of a model file's bytes, as `load` compares it.
pub fn speaker_model_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpeakerEmbeddingLoadError {
    Unreadable,
    DigestMismatch,
    NotLoadable,
    NoVector,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpeakerEmbeddingError {
    TooShort,
    TooLong,
    NotFinite,
    NoSignal,
    Inference,
}

type Plan = Arc<TypedRunnableModel>;

pub struct SpeakerEmbeddingEngine {
    plan: Plan,
    fbank: Fbank,
    kind: SpeakerEmbeddingKind,
    sha256_hex: String,
    dimension: usize,
}

impl SpeakerEmbeddingEngine {
    pub fn load(
        kind: SpeakerEmbeddingKind,
        path: &Path,
        sha256: &[u8; 32],
    ) -> Result<Self, SpeakerEmbeddingLoadError> {
        let bytes = read_model(path).ok_or(SpeakerEmbeddingLoadError::Unreadable)?;
        if Sha256::digest(&bytes).as_slice() != sha256 {
            return Err(SpeakerEmbeddingLoadError::DigestMismatch);
        }
        let plan = plan(&bytes).map_err(|_| SpeakerEmbeddingLoadError::NotLoadable)?;
        let fbank = Fbank::new(kind.fbank());
        let check = synthetic_voice(440.0, 16_000, 16_000, 1);
        let vector = run(&plan, &fbank, &check).map_err(|_| SpeakerEmbeddingLoadError::NoVector)?;
        if vector.is_empty()
            || vector.len() > MAX_EMBEDDING_DIMENSION
            || vector.iter().all(|&value| value == 0.0)
        {
            return Err(SpeakerEmbeddingLoadError::NoVector);
        }
        Ok(Self {
            plan,
            fbank,
            kind,
            sha256_hex: speaker_model_digest(&bytes),
            dimension: vector.len(),
        })
    }

    pub const fn kind(&self) -> SpeakerEmbeddingKind {
        self.kind
    }

    pub fn sha256_hex(&self) -> &str {
        &self.sha256_hex
    }

    pub const fn dimension(&self) -> usize {
        self.dimension
    }

    /// Blocking. `samples` is 16 kHz mono within -1..1.
    pub fn embed(&self, samples: &[f32]) -> Result<Vec<f32>, SpeakerEmbeddingError> {
        if samples.len() < MIN_EMBEDDING_SAMPLES {
            return Err(SpeakerEmbeddingError::TooShort);
        }
        if samples.len() > MAX_EMBEDDING_SAMPLES {
            return Err(SpeakerEmbeddingError::TooLong);
        }
        if !samples.iter().all(|sample| sample.is_finite()) {
            return Err(SpeakerEmbeddingError::NotFinite);
        }
        if samples.iter().all(|&sample| sample == samples[0]) {
            return Err(SpeakerEmbeddingError::NoSignal);
        }
        match run(&self.plan, &self.fbank, samples) {
            Ok(vector) if vector.len() == self.dimension => Ok(vector),
            _ => Err(SpeakerEmbeddingError::Inference),
        }
    }
}

/// The whole file, when `path` is a regular file within the size bound both before and
/// after it is opened. A directory or a named pipe is refused before any open, so the
/// check never waits on a writer.
fn read_model(path: &Path) -> Option<Vec<u8>> {
    let within_bound = |metadata: std::fs::Metadata| {
        metadata.is_file() && metadata.len() <= MAX_SPEAKER_MODEL_BYTES
    };
    if !within_bound(std::fs::metadata(path).ok()?) {
        return None;
    }
    let file = File::open(path).ok()?;
    if !within_bound(file.metadata().ok()?) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_SPEAKER_MODEL_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_SPEAKER_MODEL_BYTES).then_some(bytes)
}

/// Input 0 set to `float32 [1, T, 80]` with `T` symbolic, then one optimised plan.
fn plan(bytes: &[u8]) -> TractResult<Plan> {
    let model = tract_onnx::onnx().model_for_read(&mut &bytes[..])?;
    let time = model.sym("T");
    model
        .with_input_fact(0, f32::fact(dims!(1, time, FBANK_BINS)).into())?
        .into_optimized()?
        .into_runnable()
}

/// Features, one run of the plan, and output 0 when it is one vector of finite values.
fn run(plan: &Plan, fbank: &Fbank, samples: &[f32]) -> Result<Vec<f32>, ()> {
    let features = fbank.features(samples);
    let frames = features.len() / FBANK_BINS;
    let input = Tensor::from_shape(&[1, frames, FBANK_BINS], &features).map_err(|_| ())?;
    let outputs = plan.run(tvec!(input.into())).map_err(|_| ())?;
    let output = outputs.first().ok_or(())?;
    let view = output.to_plain_array_view::<f32>().map_err(|_| ())?;
    let one_vector = matches!(view.shape(), [_] | [1, _]);
    let vector: Vec<f32> = view.iter().copied().collect();
    if !one_vector || !vector.iter().all(|value| value.is_finite()) {
        return Err(());
    }
    Ok(vector)
}
