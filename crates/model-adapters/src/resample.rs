//! Resampling of 24 kHz media-bridge capture to the 16 kHz the voice models take.

/// Windowed-sinc low-pass length at the 48 kHz intermediate rate (odd, so its delay is whole).
const FILTER_TAPS: usize = 145;
const FILTER_DELAY: usize = (FILTER_TAPS - 1) / 2;
const UPSAMPLED_RATE_HZ: f64 = 48_000.0;
/// Below the 8 kHz Nyquist rate of the output, with room for the filter's transition band.
const FILTER_CUTOFF_HZ: f64 = 7_000.0;

/// Resamples 24 kHz signed 16-bit samples to 16 kHz in [-1, 1]: upsample by 2, low-pass, keep
/// every third sample. The output has `samples.len() * 2 / 3` samples. Past either end the input
/// holds its edge sample, so a cut that starts or ends mid-signal neither fades towards silence
/// nor rings against a step to zero; the output is clamped to [-1, 1].
pub fn resample_24k_to_16k(samples: &[i16]) -> Vec<f32> {
    let Some(last) = samples.len().checked_sub(1) else {
        return Vec::new();
    };
    let last = isize::try_from(last).unwrap_or(isize::MAX);
    let phases = polyphase_filter();
    (0..samples.len() * 2 / 3)
        .map(|index| {
            // Output `index` sits at upsampled position `3 * index`. Tap `k` reads upsampled
            // position `3 * index + FILTER_DELAY - k`, which holds an input sample only when
            // even, so only one phase of the filter applies.
            let first = 3 * index + FILTER_DELAY;
            let phase = first % 2;
            let first = isize::try_from(first).unwrap_or(isize::MAX);
            let sum: f64 = phases[phase]
                .iter()
                .enumerate()
                .map(|(step, tap)| {
                    let position = first - isize::try_from(2 * step + phase).unwrap_or(0);
                    let input = (position / 2).clamp(0, last) as usize;
                    tap * f64::from(samples[input])
                })
                .sum();
            ((sum / 32_768.0) as f32).clamp(-1.0, 1.0)
        })
        .collect()
}

/// The Blackman-windowed sinc low-pass split into its even and odd taps, each scaled to sum to
/// one so that both output phases pass a constant exactly (this also restores the upsampling
/// gain of two).
fn polyphase_filter() -> [Vec<f64>; 2] {
    use std::f64::consts::PI;
    let span = (FILTER_TAPS - 1) as f64;
    let mut phases = [Vec::new(), Vec::new()];
    for tap in 0..FILTER_TAPS {
        let offset = tap as f64 - FILTER_DELAY as f64;
        let angle = 2.0 * PI * FILTER_CUTOFF_HZ / UPSAMPLED_RATE_HZ * offset;
        let sinc = if offset == 0.0 {
            1.0
        } else {
            angle.sin() / angle
        };
        let position = tap as f64 / span;
        let window = 0.42 - 0.5 * (2.0 * PI * position).cos() + 0.08 * (4.0 * PI * position).cos();
        phases[tap % 2].push(sinc * window);
    }
    for phase in &mut phases {
        let total: f64 = phase.iter().sum();
        for tap in phase.iter_mut() {
            *tap /= total;
        }
    }
    phases
}

#[cfg(test)]
mod tests {
    use super::resample_24k_to_16k;

    fn assert_all_near(samples: &[f32], value: i16) {
        let expected = f32::from(value) / 32_768.0;
        for (index, sample) in samples.iter().enumerate() {
            assert!(
                (sample - expected).abs() < 1e-4,
                "sample {index} was {sample}, expected {expected}"
            );
        }
    }

    fn sine(frequency_hz: f64, amplitude: f64, count: usize) -> Vec<i16> {
        (0..count)
            .map(|index| {
                let phase = 2.0 * std::f64::consts::PI * frequency_hz * index as f64 / 24_000.0;
                (amplitude * phase.sin()).round() as i16
            })
            .collect()
    }

    fn rms(samples: &[f32]) -> f64 {
        let energy: f64 = samples
            .iter()
            .map(|sample| f64::from(*sample).powi(2))
            .sum();
        (energy / samples.len() as f64).sqrt()
    }

    #[test]
    fn resampling_keeps_speech_band_tones_and_removes_aliases() {
        let amplitude = 16_000.0;
        let input_rms = amplitude / 32_768.0 / std::f64::consts::SQRT_2;
        // Measured away from the edges, where the filter sees only the tone.
        let middle = |samples: &[f32]| rms(&samples[200..samples.len() - 200]);

        let kept = resample_24k_to_16k(&sine(1_000.0, amplitude, 24_000));
        assert_eq!(kept.len(), 16_000);
        let kept_db = 20.0 * (middle(&kept) / input_rms).log10();
        assert!(kept_db.abs() <= 0.5, "1 kHz changed by {kept_db} dB");

        let removed = resample_24k_to_16k(&sine(11_000.0, amplitude, 24_000));
        assert_eq!(removed.len(), 16_000);
        let removed_db = 20.0 * (middle(&removed) / input_rms).log10();
        assert!(removed_db <= -40.0, "11 kHz was only {removed_db} dB down");
    }

    #[test]
    fn resampling_keeps_its_edges_quiet_and_in_range() {
        assert_eq!(resample_24k_to_16k(&[]), Vec::<f32>::new());
        assert_eq!(resample_24k_to_16k(&[1]), Vec::<f32>::new());
        assert_eq!(resample_24k_to_16k(&[1000; 7]).len(), 4);

        // A constant comes back constant, right to the first and last sample.
        for value in [i16::MIN, -1000, 0, 1000, i16::MAX] {
            assert_all_near(&resample_24k_to_16k(&vec![value; 2_400]), value);
        }
        // Full-scale square waves overshoot a low-pass filter; output still stays in range.
        for period in [2, 6, 48] {
            let square: Vec<i16> = (0..2_400)
                .map(|index| {
                    if (index / period) % 2 == 0 {
                        i16::MAX
                    } else {
                        i16::MIN
                    }
                })
                .collect();
            for sample in resample_24k_to_16k(&square) {
                assert!((-1.0..=1.0).contains(&sample), "{sample} is out of range");
            }
        }
    }
}
