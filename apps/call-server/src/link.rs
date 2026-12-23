//! Playback in the browser: what has been sent, what has been played, and how to stop it.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use conversation_model_adapters::{
    AdapterError, AdapterFuture, AudioFrame, ContinuousAudioOutput, PcmSampleFormat,
    PlaybackReceipt,
};
use conversation_protocol::{GenerationId, PlaybackState, RuntimeStage, SessionId};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::wire::{audio_message, Outbound, ServerMessage};

/// Speech is made faster than it plays. Holding this much in the browser rides out a slow
/// sentence without making much sound that an interruption then throws away.
const MAX_UNPLAYED: Duration = Duration::from_secs(8);
/// A browser that plays nothing for this long is not playing.
const PLAYBACK_STALL: Duration = Duration::from_secs(12);
const FLUSH_TIMEOUT: Duration = Duration::from_millis(1_500);

pub(crate) struct BrowserLink {
    outbound: mpsc::Sender<Outbound>,
    playback: Mutex<Playback>,
    changed: Notify,
}

#[derive(Default)]
struct Playback {
    last_sequence: u32,
    /// When sound last began to wait or was last played.
    progress: Option<Instant>,
    unplayed: VecDeque<Unplayed>,
    unplayed_time: Duration,
    /// Sound up to this generation is no longer wanted. The runtime learns that a moment later
    /// and cancels its side; until then its frames wait here instead of being heard.
    silenced: Option<GenerationId>,
    flushes: Vec<(GenerationId, oneshot::Sender<()>)>,
}

struct Unplayed {
    sequence: u32,
    generation: GenerationId,
    time: Duration,
}

impl BrowserLink {
    pub(crate) fn new(outbound: mpsc::Sender<Outbound>) -> Self {
        Self {
            outbound,
            playback: Mutex::default(),
            changed: Notify::new(),
        }
    }

    pub(crate) fn is_playing(&self) -> bool {
        !self.lock().unplayed.is_empty()
    }

    /// When the browser must have played something by, if it holds sound.
    pub(crate) fn stalls_at(&self) -> Option<Instant> {
        let playback = self.lock();
        playback
            .progress
            .filter(|_| !playback.unplayed.is_empty())
            .map(|progress| progress + PLAYBACK_STALL)
    }

    /// Stops counting on sound that the browser never played.
    pub(crate) fn forget_unplayed(&self) {
        self.lock().drop_unplayed();
        self.changed.notify_waiters();
    }

    /// The browser finished playing everything up to `sequence`. `Err` when it was never sent.
    pub(crate) fn played(&self, sequence: u32) -> Result<Option<PlaybackReceipt>, ()> {
        let mut playback = self.lock();
        if sequence > playback.last_sequence {
            return Err(());
        }
        let mut generation = None;
        while playback
            .unplayed
            .front()
            .is_some_and(|front| front.sequence <= sequence)
        {
            if let Some(front) = playback.unplayed.pop_front() {
                playback.unplayed_time = playback.unplayed_time.saturating_sub(front.time);
                generation = Some(front.generation);
            }
        }
        if generation.is_some() {
            playback.progress = Some(Instant::now());
        }
        drop(playback);
        self.changed.notify_waiters();
        Ok(generation.map(|generation| PlaybackReceipt::new(generation, PlaybackState::Rendered)))
    }

    pub(crate) fn flushed(&self, generation: u32) {
        self.lock().flushes.retain_mut(|(flushing, done)| {
            if flushing.get() > u64::from(generation) {
                return true;
            }
            let (closed, _) = oneshot::channel();
            let _ = std::mem::replace(done, closed).send(());
            false
        });
    }

    /// Stops the sound at once, before the runtime has decided anything. A person who starts
    /// speaking over the end of an answer is heard here even if the answer is already complete.
    pub(crate) async fn silence(&self) {
        let generation = {
            let mut playback = self.lock();
            let Some(last) = playback.unplayed.back().map(|last| last.generation) else {
                return;
            };
            playback.drop_unplayed();
            playback.silenced = Some(last);
            last
        };
        let _ = self.send_flush(generation).await;
    }

    async fn send_flush(&self, generation: GenerationId) -> Result<(), AdapterError> {
        let generation = wire_generation(generation)?;
        self.outbound
            .send(Outbound::Message(ServerMessage::Flush { generation }))
            .await
            .map_err(|_| output_error("the browser is gone"))
    }

    async fn enqueue_frame(
        &self,
        frame: AudioFrame,
        cancellation: CancellationToken,
    ) -> Result<PlaybackReceipt, AdapterError> {
        let generation = frame.generation_id();
        let wire_generation = wire_generation(generation)?;
        let format = frame.format();
        if format.channels() != 1 {
            return Err(output_error("speech audio must be mono"));
        }
        let samples = frame.bytes().len() / format.bytes_per_sample();
        let time = Duration::from_secs_f64(samples as f64 / f64::from(format.sample_rate_hz()));

        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let playback = self.lock();
                let silenced = playback
                    .silenced
                    .is_some_and(|silenced| generation.get() <= silenced.get());
                if !silenced && playback.unplayed_time < MAX_UNPLAYED {
                    break;
                }
            }
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => return Err(output_error("playback was cancelled")),
                _ = &mut changed => {}
                _ = tokio::time::sleep(PLAYBACK_STALL) => {
                    return Err(output_error("the browser stopped playing"));
                }
            }
        }

        let permit = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(output_error("playback was cancelled")),
            permit = self.outbound.reserve() => {
                permit.map_err(|_| output_error("the browser is gone"))?
            }
        };
        let mut playback = self.lock();
        // Silenced while waiting for room: the frame must not be heard, and the runtime is
        // about to cancel it.
        if playback
            .silenced
            .is_some_and(|silenced| generation.get() <= silenced.get())
        {
            return Err(output_error("playback was cancelled"));
        }
        let sequence = playback
            .last_sequence
            .checked_add(1)
            .ok_or_else(|| output_error("playback sequence overflowed"))?;
        playback.last_sequence = sequence;
        playback.unplayed_time += time;
        if playback.unplayed.is_empty() {
            playback.progress = Some(Instant::now());
        }
        playback.unplayed.push_back(Unplayed {
            sequence,
            generation,
            time,
        });
        let rate = format.sample_rate_hz();
        permit.send(Outbound::Audio(match format.sample_format() {
            PcmSampleFormat::Signed16LittleEndian => audio_message(
                sequence,
                wire_generation,
                rate,
                frame.bytes().iter().copied(),
            ),
            _ => audio_message(
                sequence,
                wire_generation,
                rate,
                float_to_pcm16(frame.bytes()).into_iter(),
            ),
        }));
        Ok(PlaybackReceipt::new(generation, PlaybackState::Accepted))
    }

    async fn flush_generation(
        &self,
        generation: GenerationId,
    ) -> Result<PlaybackReceipt, AdapterError> {
        let (done, flushed) = oneshot::channel();
        {
            let mut playback = self.lock();
            playback.drop_unplayed();
            playback.flushes.push((generation, done));
        }
        self.changed.notify_waiters();
        self.send_flush(generation).await?;
        match tokio::time::timeout(FLUSH_TIMEOUT, flushed).await {
            Ok(Ok(())) => Ok(PlaybackReceipt::new(generation, PlaybackState::Flushed)),
            _ => Err(output_error("the browser did not confirm a flush")),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Playback> {
        self.playback.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Playback {
    fn drop_unplayed(&mut self) {
        self.unplayed.clear();
        self.unplayed_time = Duration::ZERO;
    }
}

impl ContinuousAudioOutput for BrowserLink {
    fn enqueue<'a>(
        &'a self,
        frame: AudioFrame,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, PlaybackReceipt> {
        Box::pin(self.enqueue_frame(frame, cancellation))
    }

    fn flush<'a>(
        &'a self,
        _session_id: SessionId,
        generation_id: GenerationId,
    ) -> AdapterFuture<'a, PlaybackReceipt> {
        Box::pin(self.flush_generation(generation_id))
    }
}

fn float_to_pcm16(bytes: &[u8]) -> Vec<u8> {
    bytes
        .chunks_exact(4)
        .flat_map(|sample| {
            let sample = f32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]);
            ((sample.clamp(-1.0, 1.0) * 32_767.0) as i16).to_le_bytes()
        })
        .collect()
}

fn wire_generation(generation: GenerationId) -> Result<u32, AdapterError> {
    u32::try_from(generation.get()).map_err(|_| output_error("generation overflowed"))
}

fn output_error(message: &'static str) -> AdapterError {
    AdapterError::new(message).with_stage(RuntimeStage::ContinuousAudioOutput)
}
