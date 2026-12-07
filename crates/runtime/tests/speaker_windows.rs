use conversation_runtime::speech_windows;

const MIN_SAMPLE_MS: u32 = 1500;

fn s(value: f32, seconds: usize) -> Vec<f32> {
    vec![value; seconds * 16_000]
}

fn lengths(samples: &[f32]) -> (Vec<usize>, Vec<u32>, u32) {
    let result = speech_windows(samples, MIN_SAMPLE_MS);
    (
        result.windows.iter().map(|w| w.samples.len()).collect(),
        result.windows.iter().map(|w| w.speech_ms).collect(),
        result.dropped_ms,
    )
}

#[test]
fn twelve_seconds_of_speech_become_three_windows() {
    let (lens, ms, dropped) = lengths(&s(0.5, 12));
    assert_eq!(lens, [80_000, 80_000, 32_000]);
    assert_eq!(ms, [5000, 5000, 2000]);
    assert_eq!(dropped, 0);
}

#[test]
fn a_last_window_under_the_minimum_is_dropped_and_counted() {
    let (lens, _, dropped) = lengths(&s(0.5, 6));
    assert_eq!(lens, [80_000]);
    assert_eq!(dropped, 1000);
}

#[test]
fn a_long_silence_is_removed() {
    let mut clip = s(0.5, 2);
    clip.extend(s(0.0, 1));
    clip.extend(s(0.5, 2));
    assert_eq!(lengths(&clip).0, [64_000]);
}

#[test]
fn a_short_pause_stays_in_the_speech() {
    let mut clip = s(0.5, 2);
    clip.extend(vec![0.0; 3_200]);
    clip.extend(s(0.5, 2));
    assert_eq!(lengths(&clip).0, [67_200]);
}

#[test]
fn silence_alone_gives_no_window() {
    let result = speech_windows(&s(0.0, 10), MIN_SAMPLE_MS);
    assert!(result.windows.is_empty());
    assert_eq!(result.dropped_ms, 0);
    let result = speech_windows(&[], MIN_SAMPLE_MS);
    assert!(result.windows.is_empty());
    assert_eq!(result.dropped_ms, 0);
}

#[test]
fn quiet_noise_beside_speech_is_not_speech() {
    let mut clip = s(0.01, 5);
    clip.extend(s(0.5, 5));
    let result = speech_windows(&clip, MIN_SAMPLE_MS);
    assert_eq!(result.windows.len(), 1);
    assert_eq!(result.windows[0].samples.len(), 80_000);
    assert_eq!(result.windows[0].samples[0], 0.5);
}

#[test]
fn a_uniformly_quiet_clip_is_still_speech() {
    assert_eq!(lengths(&s(0.002, 5)).0, [80_000]);
}

#[test]
fn a_trailing_partial_frame_is_discarded() {
    let mut clip = s(0.5, 2);
    clip.extend(vec![0.5; 160]);
    assert_eq!(lengths(&clip).0, [32_000]);
}

#[test]
fn two_stretches_of_five_seconds_become_two_windows_in_order() {
    let mut clip = s(1.0, 5);
    clip.extend(s(2.0, 5));
    let result = speech_windows(&clip, MIN_SAMPLE_MS);
    let firsts: Vec<f32> = result.windows.iter().map(|w| w.samples[0]).collect();
    assert_eq!(firsts, [1.0, 2.0]);
}

#[test]
fn a_non_finite_sample_silences_only_its_frame() {
    // The frame holding the NaN is quiet and leads the clip, so it alone is dropped.
    let mut clip = s(0.5, 2);
    clip[10] = f32::NAN;
    let (lens, _, _) = lengths(&clip);
    assert_eq!(lens, [32_000 - 320]);
}
