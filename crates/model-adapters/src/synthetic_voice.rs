//! A generated test signal for the voice embedding engine. Never a voice.

/// Steady noise with a tone present in every other 100 ms: a generated signal that varies
/// over time. Never a voice.
pub fn synthetic_voice(tone_hz: f32, sample_rate_hz: u32, samples: usize, seed: u32) -> Vec<f32> {
    let mut state = seed;
    (0..samples)
        .map(|n| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = ((state >> 8) as f32 / 8_388_608.0 - 1.0) * 0.02;
            let tone_on = (n as u64 * 10 / u64::from(sample_rate_hz)).is_multiple_of(2);
            let tone = if tone_on {
                0.25 * (2.0 * std::f64::consts::PI * f64::from(tone_hz) * n as f64
                    / f64::from(sample_rate_hz))
                .sin()
            } else {
                0.0
            };
            noise + tone as f32
        })
        .collect()
}
