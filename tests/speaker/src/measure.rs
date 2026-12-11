//! The measurements, each run through the code that ships: the runtime's speech cutter,
//! its window embedding and its enrolment rule, over the loaded engine.

use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::Instant;

use conversation_model_adapters::{synthetic_voice, wav_pcm16_mono};
use conversation_runtime::{
    decide_file_enrolment, embed_speech_windows, speech_windows, EnrolmentRoom, IdentityPolicy,
    ModelVoiceEmbedder, TargetVoice, VoiceDirectory, VoiceEmbedder,
};
use tokio_util::sync::CancellationToken;

use crate::manifest::Manifest;
use crate::Failure;

const TIMING_SAMPLES: usize = 160_000;
const WINDOWS_RATE_HZ: u32 = 16_000;
const SAMPLES_PER_MS: usize = 16;

/// `runs` embeddings of one 10 s generated signal, timed one by one.
pub async fn timing(embedder: &ModelVoiceEmbedder, runs: u32) -> Result<String, Failure> {
    let signal = synthetic_voice(300.0, 16_000, TIMING_SAMPLES, 1);
    let mut elapsed_us = Vec::with_capacity(runs as usize);
    for _ in 0..runs {
        let samples = signal.clone();
        let started = Instant::now();
        embedder
            .embed(samples, CancellationToken::new())
            .await
            .map_err(|_| Failure::Measurement)?;
        elapsed_us.push(started.elapsed().as_micros());
    }
    elapsed_us.sort_unstable();
    Ok(format!(
        "timing samples={TIMING_SAMPLES} runs={runs} median_us={} p95_us={}\n",
        nearest_rank(&elapsed_us, 50),
        nearest_rank(&elapsed_us, 95)
    ))
}

/// The nearest-rank percentile of a sorted, non-empty list.
fn nearest_rank(sorted: &[u128], percent: usize) -> u128 {
    let rank = (percent * sorted.len()).div_ceil(100).max(1);
    sorted[rank - 1]
}

/// Per clip, what the cutter makes of it, then what the enrolment rule keeps at each anchor
/// score against an empty directory.
pub async fn windows(
    embedder: &ModelVoiceEmbedder,
    manifest: &Manifest,
    min_sample_ms: u32,
    anchor_scores: &[f32],
) -> Result<String, Failure> {
    let directory = VoiceDirectory::new(&[]).map_err(|_| Failure::Measurement)?;
    let mut decoded: HashMap<u64, Vec<i16>> = HashMap::new();
    let mut output = String::new();
    for (index, clip) in manifest.clips.iter().enumerate() {
        let audio = &manifest.audio[&clip.audio];
        // The file is checked against its declared rate before the rate is judged.
        let file = match decoded.entry(audio.id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let bytes = std::fs::read(&audio.path).map_err(|_| Failure::AudioUnreadable)?;
                entry.insert(
                    wav_pcm16_mono(&bytes, audio.rate_hz).map_err(|_| Failure::AudioFormat)?,
                )
            }
        };
        if audio.rate_hz != WINDOWS_RATE_HZ {
            return Err(Failure::Not16k);
        }
        let pcm = file.get(clip.start..clip.end).ok_or(Failure::Range)?;
        let samples: Vec<f32> = pcm
            .iter()
            .map(|&sample| f32::from(sample) / 32_768.0)
            .collect();

        let cut = speech_windows(&samples, min_sample_ms);
        let speech_ms: u64 = cut
            .windows
            .iter()
            .map(|window| u64::from(window.speech_ms))
            .sum();
        let _ = writeln!(
            output,
            "clip index={index} tag={} clip_ms={} windows={} speech_ms={speech_ms} dropped_ms={}",
            clip.tag,
            samples.len() / SAMPLES_PER_MS,
            cut.windows.len(),
            cut.dropped_ms
        );
        let voices = embed_speech_windows(embedder, cut.windows, None, &CancellationToken::new())
            .await
            .map_err(|_| Failure::Measurement)?;
        for &anchor_score in anchor_scores {
            let decision = decide_file_enrolment(
                TargetVoice::None,
                &voices,
                &directory,
                &anchor_policy(anchor_score, min_sample_ms),
                f32::MIN_POSITIVE,
                EnrolmentRoom {
                    enrolment: usize::MAX,
                    refinement: 0,
                },
            );
            let _ = writeln!(
                output,
                "clip-kept index={index} anchor_score={anchor_score:.4} kept={} not_matching={}",
                decision.kept.len(),
                decision.not_matching
            );
        }
    }
    Ok(output)
}

/// Only `anchor_score` acts in an enrolment with no target voice against an empty directory;
/// the other fields are filled from it and have no effect.
fn anchor_policy(anchor_score: f32, min_sample_ms: u32) -> IdentityPolicy {
    IdentityPolicy {
        confident_score: anchor_score,
        possible_score: anchor_score,
        margin: 0.0,
        anchor_score,
        min_sample_ms,
        maturity_speech_ms: min_sample_ms,
        refinement_cap: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::nearest_rank;

    #[test]
    fn percentiles_are_nearest_rank() {
        assert_eq!(nearest_rank(&[7], 50), 7);
        assert_eq!(nearest_rank(&[1, 2, 3], 50), 2);
        assert_eq!(nearest_rank(&[1, 2, 3], 95), 3);
        assert_eq!(nearest_rank(&[1, 2, 3, 4], 50), 2);
        let twenty: Vec<u128> = (1..=20).collect();
        assert_eq!(nearest_rank(&twenty, 50), 10);
        assert_eq!(nearest_rank(&twenty, 95), 19);
    }
}
