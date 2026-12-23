//! Cuts 16 kHz mono samples into windows of speech for voice embedding.

/// 20 ms at 16 kHz.
pub const SPEECH_FRAME_SAMPLES: usize = 320;
/// 5 s at 16 kHz.
pub const SPEECH_WINDOW_SAMPLES: usize = 80_000;
/// Share of the 95th-percentile frame level below which a frame is quiet.
pub const SPEECH_GATE_RELATIVE: f32 = 0.1;
/// The lowest gate: a frame quieter than this is never loud, however quiet the
/// rest of the clip is.
pub const SPEECH_GATE_FLOOR: f32 = 0.001;
/// A pause shorter than this many frames (300 ms) stays in the speech.
pub const SPEECH_BRIDGE_FRAMES: usize = 15;

const SAMPLES_PER_MS: usize = 16;

/// Consecutive speech frames from one stretch of speech, at most
/// `SPEECH_WINDOW_SAMPLES` long.
#[derive(Clone, Debug, PartialEq)]
pub struct SpeechWindow {
    pub samples: Vec<f32>,
    /// Length of `samples` in whole milliseconds.
    pub speech_ms: u32,
}

/// The windows cut from a clip and the speech that was too short to keep.
#[derive(Clone, Debug, PartialEq)]
pub struct SpeechWindows {
    pub windows: Vec<SpeechWindow>,
    /// Milliseconds of the last window of each stretch that was shorter than
    /// `min_sample_ms`, summed. Silence removed from the clip is not counted.
    pub dropped_ms: u32,
}

fn millis(samples: usize) -> u32 {
    (samples / SAMPLES_PER_MS) as u32
}

fn frame_level(frame: &[f32]) -> f32 {
    let energy: f64 = frame.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    (energy / frame.len() as f64).sqrt() as f32
}

fn is_finite_frame(frame: &[f32]) -> bool {
    frame.iter().all(|sample| sample.is_finite())
}

/// Cuts `samples` (16 kHz mono) into windows of speech.
///
/// A pause of at least `SPEECH_BRIDGE_FRAMES` quiet frames is removed and ends a
/// stretch of speech; each stretch is cut into windows on its own, so no window
/// spans a removed pause. Only a stretch's last window can be shorter than
/// `SPEECH_WINDOW_SAMPLES`; it is kept when it holds at least `min_sample_ms`
/// milliseconds and otherwise dropped, its length added to `dropped_ms`. A frame
/// holding a non-finite sample has level 0 and is never part of a window, even
/// inside a bridged pause. Samples are not clamped or otherwise validated.
pub fn speech_windows(samples: &[f32], min_sample_ms: u32) -> SpeechWindows {
    let frames: Vec<&[f32]> = samples.chunks_exact(SPEECH_FRAME_SAMPLES).collect();
    let finite: Vec<bool> = frames.iter().map(|frame| is_finite_frame(frame)).collect();
    let levels: Vec<f32> = frames
        .iter()
        .zip(&finite)
        .map(|(frame, &ok)| if ok { frame_level(frame) } else { 0.0 })
        .collect();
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

    // A stretch is a run of speech frames between two removed pauses; a bridged
    // pause and a left-out non-finite frame inside it do not end it.
    let mut stretch: Vec<f32> = Vec::new();
    for (index, frame) in frames.iter().enumerate() {
        if speech[index] && finite[index] {
            stretch.extend_from_slice(frame);
        }
        if !speech[index] || index + 1 == frames.len() {
            cut_stretch(&stretch, min_sample_ms, &mut result);
            stretch.clear();
        }
    }
    result
}

fn cut_stretch(stretch: &[f32], min_sample_ms: u32, result: &mut SpeechWindows) {
    for chunk in stretch.chunks(SPEECH_WINDOW_SAMPLES) {
        let speech_ms = millis(chunk.len());
        if chunk.len() == SPEECH_WINDOW_SAMPLES || speech_ms >= min_sample_ms {
            result.windows.push(SpeechWindow {
                samples: chunk.to_vec(),
                speech_ms,
            });
        } else {
            result.dropped_ms += speech_ms;
        }
    }
}
