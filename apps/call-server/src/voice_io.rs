//! Joins the recogniser and the browser's playback reports into the runtime's one input stream.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use conversation_model_adapters::{
    AdapterError, AdapterFuture, AudioCapture, CaptureEvent, PlaybackReceipt, RecognitionEvent,
    SpeechRecognizer, VoiceCaptureControl, VoiceInput, VoiceInputEvent, VoiceIoFactory,
    VoiceIoSession,
};
use conversation_protocol::{SessionId, VoiceActivity};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::link::BrowserLink;

const INPUT_CAPACITY: usize = 32;

type Slot<T> = Mutex<Option<mpsc::Receiver<T>>>;

/// The call's microphone audio, handed to the recogniser once.
pub(crate) struct BrowserMicrophone(Slot<Result<CaptureEvent, AdapterError>>);

impl BrowserMicrophone {
    pub(crate) fn new(audio: mpsc::Receiver<Result<CaptureEvent, AdapterError>>) -> Self {
        Self(Mutex::new(Some(audio)))
    }
}

impl AudioCapture for BrowserMicrophone {
    fn start<'a>(
        &'a self,
        _: SessionId,
        _: CancellationToken,
    ) -> AdapterFuture<'a, mpsc::Receiver<Result<CaptureEvent, AdapterError>>> {
        Box::pin(async move { take(&self.0) })
    }
}

pub(crate) struct BrowserVoiceIo {
    link: Arc<BrowserLink>,
    recognizer: Arc<dyn SpeechRecognizer>,
    receipts: Slot<PlaybackReceipt>,
}

impl BrowserVoiceIo {
    pub(crate) fn new(
        link: Arc<BrowserLink>,
        recognizer: Arc<dyn SpeechRecognizer>,
        receipts: mpsc::Receiver<PlaybackReceipt>,
    ) -> Self {
        Self {
            link,
            recognizer,
            receipts: Mutex::new(Some(receipts)),
        }
    }
}

impl VoiceIoFactory for BrowserVoiceIo {
    fn start<'a>(
        &'a self,
        _: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, VoiceIoSession> {
        Box::pin(async move {
            let tasks = TaskTracker::new();
            let input = Arc::new(BrowserInput {
                link: Arc::clone(&self.link),
                recognizer: Arc::clone(&self.recognizer),
                receipts: Mutex::new(Some(take(&self.receipts)?)),
                tasks: tasks.clone(),
            });
            Ok(VoiceIoSession {
                input,
                capture: Arc::new(BrowserCaptureControl),
                output: Arc::clone(&self.link) as _,
                completion: tokio::spawn(async move {
                    cancellation.cancelled().await;
                    tasks.close();
                    tasks.wait().await;
                    Ok(())
                }),
            })
        })
    }
}

struct BrowserInput {
    link: Arc<BrowserLink>,
    recognizer: Arc<dyn SpeechRecognizer>,
    receipts: Slot<PlaybackReceipt>,
    tasks: TaskTracker,
}

impl VoiceInput for BrowserInput {
    fn start<'a>(
        &'a self,
        session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>> {
        Box::pin(async move {
            let mut receipts = take(&self.receipts)?;
            let mut recognition = self
                .recognizer
                .start(session_id, cancellation.clone())
                .await?;
            let (sender, input) = mpsc::channel(INPUT_CAPACITY);
            let link = Arc::clone(&self.link);
            self.tasks.spawn(async move {
                let started = Instant::now();
                let relay = async {
                    loop {
                        let event = tokio::select! {
                            biased;
                            Some(receipt) = receipts.recv() => Ok(VoiceInputEvent::Playback(receipt)),
                            event = recognition.recv() => match event {
                                Some(Ok(RecognitionEvent::SpeechStarted)) => {
                                    link.silence().await;
                                    Ok(VoiceInputEvent::Activity(VoiceActivity::SpeechStarted {
                                        at_ms: elapsed_ms(started),
                                    }))
                                }
                                Some(Ok(RecognitionEvent::SpeechEnded)) => {
                                    Ok(VoiceInputEvent::Activity(VoiceActivity::SpeechEnded {
                                        at_ms: elapsed_ms(started),
                                    }))
                                }
                                Some(event) => event.map(VoiceInputEvent::Recognition),
                                None => return,
                            },
                        };
                        if sender.send(event).await.is_err() {
                            return;
                        }
                    }
                };
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => {}
                    _ = relay => cancellation.cancel(),
                }
                let _ = recognition.completion.await;
            });
            Ok(input)
        })
    }
}

/// The browser stops sending while it is muted, so there is nothing to control from here.
struct BrowserCaptureControl;

impl VoiceCaptureControl for BrowserCaptureControl {
    fn pause<'a>(&'a self, _: SessionId, _: CancellationToken) -> AdapterFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn resume<'a>(&'a self, _: SessionId, _: CancellationToken) -> AdapterFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

fn take<T>(slot: &Slot<T>) -> Result<mpsc::Receiver<T>, AdapterError> {
    slot.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .ok_or_else(|| AdapterError::new("browser voice input already started"))
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}
