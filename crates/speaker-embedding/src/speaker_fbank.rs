//! Kaldi-style log mel filterbank, the audio preparation the voice embedding models expect.
//!
//! It follows torchaudio's `compliance.kaldi.fbank` with 80 bins, 25 ms frames every
//! 10 ms, no dither and snipped edges. The two publishers differ only in the window and
//! in how samples are scaled, which `FbankOptions` carries.

use std::sync::Arc;

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

pub const FBANK_BINS: usize = 80;
/// 25 ms at 16 kHz.
pub const FBANK_FRAME_SAMPLES: usize = 400;
/// 10 ms at 16 kHz.
pub const FBANK_SHIFT_SAMPLES: usize = 160;

const SAMPLE_RATE_HZ: f64 = 16_000.0;
const FFT_SIZE: usize = 512;
/// FFT bins `0..256`; bin 256, at the Nyquist frequency, has weight 0 in every mel bin.
const WEIGHTED_FFT_BINS: usize = FFT_SIZE / 2;
const PREEMPHASIS: f64 = 0.97;
const LOW_HZ: f64 = 20.0;
const HIGH_HZ: f64 = 8_000.0;
const ENERGY_FLOOR: f64 = f32::EPSILON as f64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FbankWindow {
    Hamming,
    Povey,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FbankOptions {
    pub window: FbankWindow,
    pub sample_scale: f32,
}

pub struct Fbank {
    sample_scale: f64,
    window: Vec<f64>,
    /// Row-major, `FBANK_BINS` rows of `WEIGHTED_FFT_BINS` weights.
    mel_weights: Vec<f64>,
    fft: Arc<dyn Fft<f64>>,
}

impl Fbank {
    pub fn new(options: FbankOptions) -> Self {
        Self {
            sample_scale: f64::from(options.sample_scale),
            window: window(options.window),
            mel_weights: mel_weights(),
            fft: FftPlanner::new().plan_fft_forward(FFT_SIZE),
        }
    }

    /// Row-major, frames × 80, each bin's mean over the frames removed. `samples` is 16 kHz
    /// mono. Empty when `samples` holds no whole frame.
    pub fn features(&self, samples: &[f32]) -> Vec<f32> {
        if samples.len() < FBANK_FRAME_SAMPLES {
            return Vec::new();
        }
        let frames = 1 + (samples.len() - FBANK_FRAME_SAMPLES) / FBANK_SHIFT_SAMPLES;
        let mut log_energies = Vec::with_capacity(frames * FBANK_BINS);
        let mut frame = [0.0; FBANK_FRAME_SAMPLES];
        let mut spectrum = vec![Complex::default(); FFT_SIZE];
        let mut scratch = vec![Complex::default(); self.fft.get_inplace_scratch_len()];
        let mut power = [0.0; WEIGHTED_FFT_BINS];

        for start in (0..frames).map(|index| index * FBANK_SHIFT_SAMPLES) {
            // Scale the samples.
            let source = &samples[start..start + FBANK_FRAME_SAMPLES];
            for (value, &sample) in frame.iter_mut().zip(source) {
                *value = f64::from(sample) * self.sample_scale;
            }

            // Remove the frame's mean.
            let mean = frame.iter().sum::<f64>() / FBANK_FRAME_SAMPLES as f64;
            frame.iter_mut().for_each(|value| *value -= mean);

            // Pre-emphasis, last sample first so each step reads an unchanged predecessor;
            // the first sample is its own predecessor.
            for n in (1..FBANK_FRAME_SAMPLES).rev() {
                frame[n] -= PREEMPHASIS * frame[n - 1];
            }
            frame[0] -= PREEMPHASIS * frame[0];

            // Window, then pad with zeros to the FFT size.
            for (slot, (value, weight)) in spectrum.iter_mut().zip(frame.iter().zip(&self.window)) {
                *slot = Complex::new(value * weight, 0.0);
            }
            spectrum[FBANK_FRAME_SAMPLES..].fill(Complex::default());

            // Power spectrum.
            self.fft.process_with_scratch(&mut spectrum, &mut scratch);
            for (energy, value) in power.iter_mut().zip(&spectrum) {
                *energy = value.norm_sqr();
            }

            // Mel energies, floored, then their logarithm.
            for weights in self.mel_weights.chunks_exact(WEIGHTED_FFT_BINS) {
                let energy: f64 = weights.iter().zip(&power).map(|(w, p)| w * p).sum();
                log_energies.push(energy.max(ENERGY_FLOOR).ln());
            }
        }

        // Remove each bin's mean over the frames.
        let mut means = [0.0; FBANK_BINS];
        for row in log_energies.chunks_exact(FBANK_BINS) {
            for (mean, value) in means.iter_mut().zip(row) {
                *mean += value;
            }
        }
        means.iter_mut().for_each(|mean| *mean /= frames as f64);
        log_energies
            .chunks_exact(FBANK_BINS)
            .flat_map(|row| {
                row.iter()
                    .zip(&means)
                    .map(|(value, mean)| (value - mean) as f32)
            })
            .collect()
    }
}

fn window(kind: FbankWindow) -> Vec<f64> {
    let denominator = (FBANK_FRAME_SAMPLES - 1) as f64;
    (0..FBANK_FRAME_SAMPLES)
        .map(|n| {
            let cosine = (2.0 * std::f64::consts::PI * n as f64 / denominator).cos();
            match kind {
                FbankWindow::Hamming => 0.54 - 0.46 * cosine,
                FbankWindow::Povey => (0.5 - 0.5 * cosine).powf(0.85),
            }
        })
        .collect()
}

fn mel(hz: f64) -> f64 {
    1127.0 * (1.0 + hz / 700.0).ln()
}

fn mel_weights() -> Vec<f64> {
    let low = mel(LOW_HZ);
    let delta = (mel(HIGH_HZ) - low) / (FBANK_BINS + 1) as f64;
    let hz_per_fft_bin = SAMPLE_RATE_HZ / FFT_SIZE as f64;
    let mut weights = Vec::with_capacity(FBANK_BINS * WEIGHTED_FFT_BINS);
    for bin in 0..FBANK_BINS {
        let left = low + bin as f64 * delta;
        let centre = left + delta;
        let right = centre + delta;
        for fft_bin in 0..WEIGHTED_FFT_BINS {
            let m = mel(hz_per_fft_bin * fft_bin as f64);
            let rising = (m - left) / (centre - left);
            let falling = (right - m) / (right - centre);
            weights.push(rising.min(falling).max(0.0));
        }
    }
    weights
}
