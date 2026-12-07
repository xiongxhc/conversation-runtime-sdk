//! Cuts 16 kHz mono samples into windows of speech for voice embedding.

/// 20 ms at 16 kHz.
pub const SPEECH_FRAME_SAMPLES: usize = 320;
/// 5 s at 16 kHz.
pub const SPEECH_WINDOW_SAMPLES: usize = 80_000;
/// Share of the 95th-percentile frame level below which a frame is quiet.
pub const SPEECH_GATE_RELATIVE: f32 = 0.1;
pub const SPEECH_GATE_FLOOR: f32 = 0.001;
/// A pause shorter than this many frames (300 ms) stays in the speech.
pub const SPEECH_BRIDGE_FRAMES: usize = 15;

const SAMPLES_PER_MS: usize = 16;

#[derive(Clone, Debug, PartialEq)]
pub struct SpeechWindow {
    pub samples: Vec<f32>,
    pub speech_ms: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpeechWindows {
    pub windows: Vec<SpeechWindow>,
    pub dropped_ms: u32,
}

fn millis(samples: usize) -> u32 {
    (samples / SAMPLES_PER_MS) as u32
}

fn frame_level(frame: &[f32]) -> f32 {
    if frame.iter().any(|sample| !sample.is_finite()) {
        return 0.0;
    }
    let energy: f64 = frame.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    (energy / frame.len() as f64).sqrt() as f32
}

/// `samples` is 16 kHz mono. Samples are not clamped or validated beyond the
/// non-finite check on a frame's level.
pub fn speech_windows(samples: &[f32], min_sample_ms: u32) -> SpeechWindows {
    let frames: Vec<&[f32]> = samples.chunks_exact(SPEECH_FRAME_SAMPLES).collect();
    let levels: Vec<f32> = frames.iter().map(|frame| frame_level(frame)).collect();
    let mut result = SpeechWindows {
        windows: Vec::new(),
        dropped_ms: 0,
    };
    if levels.is_empty() {
        return result;
    }

    let mut sorted = levels.clone();
    sorted.sort_by(f32::total_cmp);
    let p95 = sorted[(sorted.len() * 95).div_ceil(100) - 1];
    let gate = SPEECH_GATE_FLOOR.max(SPEECH_GATE_RELATIVE * p95);
    let loud: Vec<bool> = levels.iter().map(|&level| level >= gate).collect();

    let mut speech = vec![false; loud.len()];
    let mut previous_loud: Option<usize> = None;
    for (index, &is_loud) in loud.iter().enumerate() {
        if !is_loud {
            continue;
        }
        speech[index] = true;
        if let Some(previous) = previous_loud {
            if index - previous - 1 < SPEECH_BRIDGE_FRAMES {
                speech[previous + 1..index].fill(true);
            }
        }
        previous_loud = Some(index);
    }

    let joined: Vec<f32> = frames
        .iter()
        .zip(&speech)
        .filter(|(_, &keep)| keep)
        .flat_map(|(frame, _)| frame.iter().copied())
        .collect();

    for chunk in joined.chunks(SPEECH_WINDOW_SAMPLES) {
        let speech_ms = millis(chunk.len());
        if chunk.len() == SPEECH_WINDOW_SAMPLES || speech_ms >= min_sample_ms {
            result.windows.push(SpeechWindow {
                samples: chunk.to_vec(),
                speech_ms,
            });
        } else {
            result.dropped_ms = speech_ms;
        }
    }
    result
}
