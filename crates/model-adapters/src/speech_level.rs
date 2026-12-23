//! Speech detection that follows the microphone's own floor.
//!
//! The same rule and constants as `AdaptiveSpeechLevel` and `VoiceWindowSpeech` in the macOS voice
//! sidecar, which document how each number was chosen. Keep the two in step.

use std::collections::VecDeque;

const HIGHEST_SPEECH_LEVEL: f32 = 0.04;
const LOWEST_SPEECH_LEVEL: f32 = 0.01;
const FLOOR_FACTOR: f32 = 15.0;
const HISTORY_WINDOWS: usize = 300;
const WARM_UP_WINDOWS: usize = 20;
/// An unbroken run of sound longer than this is treated as the room, so its later windows are
/// recorded and the level rises above it.
const LONG_RUN_WINDOWS: usize = 50;

/// Decides whether each 100 ms window of microphone audio is speech.
#[derive(Debug, Default)]
pub(crate) struct SpeechLevel {
    floor: VecDeque<f32>,
    run: usize,
}

impl SpeechLevel {
    pub(crate) fn threshold(&self) -> f32 {
        if self.floor.len() < WARM_UP_WINDOWS {
            return HIGHEST_SPEECH_LEVEL;
        }
        let mut levels: Vec<f32> = self.floor.iter().copied().collect();
        levels.sort_by(f32::total_cmp);
        (LOWEST_SPEECH_LEVEL + FLOOR_FACTOR * levels[levels.len() / 2])
            .clamp(LOWEST_SPEECH_LEVEL, HIGHEST_SPEECH_LEVEL)
    }

    /// Decides one window. `turn_open` says whether a turn is being recorded: only then does a run
    /// of sound count as speech that must not raise the floor.
    pub(crate) fn observe(&mut self, window: &[i16], turn_open: bool) -> bool {
        let level = rms(window);
        let speech = level > self.threshold();
        self.run = if speech && turn_open { self.run + 1 } else { 0 };
        if self.run == 0 || self.run > LONG_RUN_WINDOWS {
            if self.floor.len() == HISTORY_WINDOWS {
                self.floor.pop_front();
            }
            self.floor.push_back(level);
        }
        speech
    }

    pub(crate) fn reset(&mut self) {
        self.floor.clear();
        self.run = 0;
    }
}

fn rms(window: &[i16]) -> f32 {
    if window.is_empty() {
        return 0.0;
    }
    let sum: f64 = window
        .iter()
        .map(|sample| {
            let sample = f64::from(*sample) / 32_768.0;
            sample * sample
        })
        .sum();
    (sum / window.len() as f64).sqrt() as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(level: f32) -> Vec<i16> {
        let sample = (level * 32_768.0) as i16;
        (0..1_600)
            .map(|index| if index % 2 == 0 { sample } else { -sample })
            .collect()
    }

    #[test]
    fn a_silent_microphone_lowers_the_level_after_warm_up() {
        let mut level = SpeechLevel::default();
        assert!(!level.observe(&window(0.02), false));
        level.reset();
        for _ in 0..WARM_UP_WINDOWS {
            assert!(!level.observe(&window(0.0), false));
        }
        assert_eq!(level.threshold(), LOWEST_SPEECH_LEVEL);
        assert!(level.observe(&window(0.02), false));
    }

    #[test]
    fn a_noisy_microphone_keeps_the_highest_level() {
        let mut level = SpeechLevel::default();
        for _ in 0..WARM_UP_WINDOWS {
            level.observe(&window(0.01), false);
        }
        assert_eq!(level.threshold(), HIGHEST_SPEECH_LEVEL);
        assert!(!level.observe(&window(0.035), false));
        assert!(level.observe(&window(0.05), false));
    }

    #[test]
    fn steady_sound_stops_counting_as_speech_and_a_normal_turn_does_not_raise_the_floor() {
        let mut level = SpeechLevel::default();
        for _ in 0..WARM_UP_WINDOWS {
            level.observe(&window(0.0), false);
        }
        for _ in 0..LONG_RUN_WINDOWS {
            assert!(level.observe(&window(0.03), true));
        }
        assert_eq!(level.threshold(), LOWEST_SPEECH_LEVEL);
        let ended = (0..HISTORY_WINDOWS).any(|_| !level.observe(&window(0.03), true));
        assert!(ended, "steady sound must not hold a turn open");
    }
}
