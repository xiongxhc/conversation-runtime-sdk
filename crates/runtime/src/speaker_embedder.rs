//! A loaded voice embedding model as the runtime's `VoiceEmbedder`. The engine runs off the
//! async threads, honours the turn's cancellation, and every failure is a fixed sentence, so
//! the stage gives a turn the model cannot embed no voice rather than failing it.

use std::sync::Arc;

use conversation_memory::SignatureModel;
use conversation_model_adapters::{SpeakerEmbeddingEngine, SpeakerEmbeddingError};
use conversation_protocol::{RuntimeError, RuntimeErrorKind, RuntimeStage};
use tokio_util::sync::CancellationToken;

use crate::{SpeakerFuture, VoiceEmbedder};

const UNUSABLE_AUDIO: &str = "the turn's audio cannot give a voice embedding";
const MODEL_FAILED: &str = "the voice embedding model failed";
const CANCELLED: &str = "the voice embedding was cancelled";
const NO_SIGNATURE_MODEL: &str = "the voice embedding model cannot name its signatures";

/// A loaded voice embedding model as the runtime's `VoiceEmbedder`.
pub struct ModelVoiceEmbedder {
    engine: Arc<SpeakerEmbeddingEngine>,
    model: SignatureModel,
}

impl ModelVoiceEmbedder {
    /// The signature model is the engine's kind name with the file's digest as its version.
    pub fn new(engine: SpeakerEmbeddingEngine) -> Result<Self, RuntimeError> {
        let model = SignatureModel::new(engine.kind().name(), engine.sha256_hex())
            .map_err(|_| failure(RuntimeErrorKind::Configuration, NO_SIGNATURE_MODEL))?;
        Ok(Self {
            engine: Arc::new(engine),
            model,
        })
    }

    pub fn dimension(&self) -> usize {
        self.engine.dimension()
    }
}

impl VoiceEmbedder for ModelVoiceEmbedder {
    fn model(&self) -> &SignatureModel {
        &self.model
    }

    fn embed(
        &self,
        samples: Vec<f32>,
        cancellation: CancellationToken,
    ) -> SpeakerFuture<'_, Result<Vec<f32>, RuntimeError>> {
        let engine = Arc::clone(&self.engine);
        Box::pin(off_thread(cancellation, move || engine.embed(&samples)))
    }
}

/// Runs `work` on a blocking thread unless `cancellation` has fired, and returns as soon as
/// it fires. A panicked or aborted task is the model failing, never a panic here.
async fn off_thread<F>(cancellation: CancellationToken, work: F) -> Result<Vec<f32>, RuntimeError>
where
    F: FnOnce() -> Result<Vec<f32>, SpeakerEmbeddingError> + Send + 'static,
{
    if cancellation.is_cancelled() {
        return Err(cancelled());
    }
    let token = cancellation.clone();
    let task = tokio::task::spawn_blocking(move || {
        // The engine computes the features and runs the model in one call, so this is the
        // last point before any work; a task that starts cancelled does none.
        if token.is_cancelled() {
            return None;
        }
        Some(work())
    });
    let joined = tokio::select! {
        biased;
        _ = cancellation.cancelled() => return Err(cancelled()),
        joined = task => joined,
    };
    match joined {
        Ok(Some(Ok(vector))) => Ok(vector),
        Ok(Some(Err(error))) => Err(embedding_failure(error)),
        Ok(None) => Err(cancelled()),
        Err(_) => Err(failure(RuntimeErrorKind::Adapter, MODEL_FAILED)),
    }
}

fn embedding_failure(error: SpeakerEmbeddingError) -> RuntimeError {
    let message = match error {
        SpeakerEmbeddingError::TooShort
        | SpeakerEmbeddingError::TooLong
        | SpeakerEmbeddingError::NotFinite
        | SpeakerEmbeddingError::NoSignal => UNUSABLE_AUDIO,
        SpeakerEmbeddingError::Inference => MODEL_FAILED,
    };
    failure(RuntimeErrorKind::Adapter, message)
}

fn cancelled() -> RuntimeError {
    failure(RuntimeErrorKind::Adapter, CANCELLED)
}

fn failure(kind: RuntimeErrorKind, message: &'static str) -> RuntimeError {
    RuntimeError::new(kind, RuntimeStage::Memory, message)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[tokio::test]
    async fn a_panicking_engine_is_a_model_failure_not_a_panic() {
        let result = off_thread(CancellationToken::new(), || panic!("engine panicked")).await;
        assert_eq!(
            result,
            Err(failure(RuntimeErrorKind::Adapter, MODEL_FAILED))
        );
    }

    #[tokio::test]
    async fn each_engine_refusal_is_its_fixed_sentence() {
        for (error, message) in [
            (SpeakerEmbeddingError::TooShort, UNUSABLE_AUDIO),
            (SpeakerEmbeddingError::TooLong, UNUSABLE_AUDIO),
            (SpeakerEmbeddingError::NotFinite, UNUSABLE_AUDIO),
            (SpeakerEmbeddingError::NoSignal, UNUSABLE_AUDIO),
            (SpeakerEmbeddingError::Inference, MODEL_FAILED),
        ] {
            let result = off_thread(CancellationToken::new(), move || Err(error)).await;
            assert_eq!(
                result,
                Err(RuntimeError::new(
                    RuntimeErrorKind::Adapter,
                    RuntimeStage::Memory,
                    message
                )),
                "{error:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_token_fired_during_the_work_returns_at_once() {
        let token = CancellationToken::new();
        let firing = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            firing.cancel();
        });
        let started = Instant::now();
        let result = off_thread(token, || {
            std::thread::sleep(Duration::from_millis(1_000));
            Ok(vec![1.0])
        })
        .await;
        assert_eq!(result, Err(cancelled()));
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[tokio::test]
    async fn a_cancelled_token_does_no_work() {
        let token = CancellationToken::new();
        token.cancel();
        let result = off_thread(token, || panic!("the work ran")).await;
        assert_eq!(result, Err(cancelled()));
    }
}
