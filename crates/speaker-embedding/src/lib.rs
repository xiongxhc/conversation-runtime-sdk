//! The voice embedding engine: the filterbank, one ONNX model loaded with `tract`, and the
//! engine as the runtime's `VoiceEmbedder`.

mod speaker_embedder;
mod speaker_embedding;
mod speaker_fbank;

pub use speaker_embedder::ModelVoiceEmbedder;
pub use speaker_embedding::{
    speaker_model_digest, SpeakerEmbeddingEngine, SpeakerEmbeddingError, SpeakerEmbeddingKind,
    SpeakerEmbeddingLoadError, MAX_EMBEDDING_SAMPLES, MAX_SPEAKER_MODEL_BYTES,
    MIN_EMBEDDING_SAMPLES,
};
pub use speaker_fbank::{
    Fbank, FbankOptions, FbankWindow, FBANK_BINS, FBANK_FRAME_SAMPLES, FBANK_SHIFT_SAMPLES,
};
