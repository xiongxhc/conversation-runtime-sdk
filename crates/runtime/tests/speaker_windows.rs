use conversation_runtime::{speech_windows, SPEECH_GATE_FLOOR};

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
fn a_removed_pause_separates_windows() {
    let mut clip = s(0.5, 2);
    clip.extend(s(0.0, 1));
    clip.extend(s(0.5, 2));
    assert_eq!(lengths(&clip).0, [32_000, 32_000]);
}

#[test]
fn a_stretch_too_short_on_each_side_of_a_pause_is_dropped_and_counted() {
    let mut clip = s(0.5, 1);
    clip.extend(s(0.0, 1));
    clip.extend(s(0.5, 1));
    let (lens, _, dropped) = lengths(&clip);
    assert!(lens.is_empty());
    assert_eq!(dropped, 2000);
}

#[test]
fn kept_and_dropped_speech_add_up_to_the_speech_of_every_stretch() {
    // 6 s, a removed pause, 7 s: each stretch keeps one full window; the 1 s
    // and 2 s tails are cut apart, the first dropped and the second kept.
    let mut clip = s(0.5, 6);
    clip.extend(s(0.0, 1));
    clip.extend(s(0.5, 7));
    let (lens, ms, dropped) = lengths(&clip);
    assert_eq!(lens, [80_000, 80_000, 32_000]);
    assert_eq!(ms.iter().sum::<u32>() + dropped, 13_000);
    assert_eq!(dropped, 1000);
}

#[test]
fn a_short_pause_stays_in_the_speech() {
    let mut clip = s(0.5, 2);
    clip.extend(vec![0.0; 3_200]);
    clip.extend(s(0.5, 2));
    assert_eq!(lengths(&clip).0, [67_200]);
}

#[test]
fn a_bridged_pause_does_not_separate_windows() {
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
fn a_non_finite_frame_inside_speech_is_left_out() {
    let mut clip = s(0.5, 2);
    clip[50 * 320 + 7] = f32::NAN;
    let result = speech_windows(&clip, MIN_SAMPLE_MS);
    assert_eq!(result.windows.len(), 1);
    assert_eq!(result.windows[0].samples.len(), 32_000 - 320);
    assert!(result.windows[0].samples.iter().all(|v| v.is_finite()));
}

#[test]
fn many_non_finite_frames_do_not_silence_the_clip() {
    let mut clip = s(0.5, 2);
    for frame in 0..10 {
        clip[frame * 320] = f32::INFINITY;
    }
    let result = speech_windows(&clip, MIN_SAMPLE_MS);
    assert_eq!(result.windows.len(), 1);
    assert_eq!(result.windows[0].samples.len(), 28_800);
    assert!(result.windows[0].samples.iter().all(|v| v.is_finite()));
}

fn with_pause(zeros: usize) -> Vec<f32> {
    let mut clip = s(0.5, 2);
    clip.extend(vec![0.0; zeros]);
    clip.extend(s(0.5, 2));
    clip
}

#[test]
fn a_pause_of_fourteen_frames_is_bridged() {
    assert_eq!(lengths(&with_pause(14 * 320)).0, [68_480]);
}

#[test]
fn a_pause_of_fifteen_frames_is_removed() {
    assert_eq!(lengths(&with_pause(15 * 320)).0, [32_000, 32_000]);
}

#[test]
fn a_clip_at_the_gate_floor_is_speech_and_just_below_it_is_not() {
    // p95 * 0.1 is below the floor, so the gate is exactly SPEECH_GATE_FLOOR.
    assert_eq!(lengths(&s(SPEECH_GATE_FLOOR, 5)).0, [80_000]);
    assert!(speech_windows(&s(0.00099, 5), MIN_SAMPLE_MS)
        .windows
        .is_empty());
}

#[test]
fn the_gate_follows_the_95th_percentile_not_the_loudest_frame() {
    // 100 frames: 3 of level 0.0, 96 of 0.1, 1 of 2.0 (last), so sorted index
    // ceil(0.95 * 100) - 1 = 94 holds a 0.1 frame. Gate = max(0.001, 0.1 * 0.1) = 0.01,
    // so the 96 frames of 0.1 and the 2.0 frame are loud: 97 frames = 31_040 samples.
    // Using the maximum (2.0) would give gate 0.2 and leave only the 2.0 frame
    // (320 samples, 20 ms), which is dropped.
    let mut clip = vec![0.0; 3 * 320];
    clip.extend(vec![0.1; 96 * 320]);
    clip.extend(vec![2.0; 320]);
    assert_eq!(lengths(&clip), (vec![31_040], vec![1940], 0));
}

#[test]
fn a_last_window_exactly_at_the_minimum_is_kept() {
    // 6.5 s: 80_000 + 24_000 samples, the last is exactly 1500 ms.
    let (lens, _, dropped) = lengths(&vec![0.5; 104_000]);
    assert_eq!(lens, [80_000, 24_000]);
    assert_eq!(dropped, 0);
}

#[test]
fn a_last_window_just_under_the_minimum_is_dropped() {
    // 6.48 s: the last window would hold 23_680 samples, 1480 ms.
    let (lens, _, dropped) = lengths(&vec![0.5; 103_680]);
    assert_eq!(lens, [80_000]);
    assert_eq!(dropped, 1480);
}
