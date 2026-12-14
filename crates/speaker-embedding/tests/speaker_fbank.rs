use std::path::PathBuf;

use conversation_speaker_embedding::{Fbank, FbankOptions, FbankWindow, FBANK_BINS};

const REFERENCE_SAMPLES: usize = 4_000;
const REFERENCE_FRAMES: usize = 23;

const WESPEAKER: FbankOptions = FbankOptions {
    window: FbankWindow::Hamming,
    sample_scale: 32768.0,
};
const THREED_SPEAKER: FbankOptions = FbankOptions {
    window: FbankWindow::Povey,
    sample_scale: 1.0,
};

#[test]
fn the_wespeaker_preparation_matches_the_publishers_reference() {
    let fbank = Fbank::new(WESPEAKER);
    for signal in ["sweep", "gated"] {
        let difference = largest_difference_from_reference(&fbank, signal, "wespeaker");
        assert!(difference <= 1e-3, "largest difference {difference}");
    }
}

#[test]
fn the_3dspeaker_preparation_matches_the_publishers_reference() {
    let fbank = Fbank::new(THREED_SPEAKER);
    for signal in ["sweep", "gated"] {
        let difference = largest_difference_from_reference(&fbank, signal, "3dspeaker");
        assert!(difference <= 1e-3, "largest difference {difference}");
    }
}

#[test]
fn frame_count_follows_snip_edges() {
    let fbank = Fbank::new(THREED_SPEAKER);
    let signal = signal("sweep");
    for (length, values) in [
        (399, 0),
        (400, 80),
        (559, 80),
        (560, 160),
        (16_000, 98 * 80),
    ] {
        assert_eq!(fbank.features(&signal[..length]).len(), values, "{length}");
    }
}

#[test]
fn every_bins_mean_over_the_frames_is_zero() {
    let signal = signal("sweep");
    for options in [WESPEAKER, THREED_SPEAKER] {
        let features = Fbank::new(options).features(&signal);
        let frames = features.len() / FBANK_BINS;
        assert!(frames > 0);
        for bin in 0..FBANK_BINS {
            let sum: f64 = features
                .iter()
                .skip(bin)
                .step_by(FBANK_BINS)
                .map(|&value| f64::from(value))
                .sum();
            let mean = sum / frames as f64;
            assert!(mean.abs() <= 1e-4, "bin {bin} mean {mean}");
        }
    }
}

#[test]
fn sample_scale_cancels_once_the_mean_is_removed() {
    // The scale cancels only while no energy reaches the floor. At scale 1 one value in the
    // whole gated signal does (frame 151, bin 7, in torchaudio as here); the reference span
    // has none.
    let signal = &signal("gated")[..REFERENCE_SAMPLES];
    let scaled = Fbank::new(WESPEAKER).features(signal);
    let unscaled = Fbank::new(FbankOptions {
        window: FbankWindow::Hamming,
        sample_scale: 1.0,
    })
    .features(signal);
    assert_eq!(scaled.len(), unscaled.len());
    assert!(!scaled.is_empty());
    for (index, (a, b)) in scaled.iter().zip(&unscaled).enumerate() {
        assert!((a - b).abs() <= 1e-3, "value {index} differs by {}", a - b);
    }
}

#[test]
fn digital_silence_gives_zeros() {
    let features = Fbank::new(WESPEAKER).features(&vec![0.0; 16_000]);
    assert_eq!(features.len(), 98 * 80);
    for value in features {
        assert!(value.is_finite());
        assert!(value.abs() <= 1e-6, "{value}");
    }
}

fn largest_difference_from_reference(fbank: &Fbank, signal_name: &str, preparation: &str) -> f32 {
    let signal = signal(signal_name);
    let ours = fbank.features(&signal[..REFERENCE_SAMPLES]);
    let reference: Vec<f32> =
        std::fs::read(fixture(&format!("fbank-{preparation}-{signal_name}.f32le")))
            .unwrap()
            .chunks_exact(4)
            .map(|bytes| f32::from_le_bytes(bytes.try_into().unwrap()))
            .collect();
    assert_eq!(reference.len(), REFERENCE_FRAMES * FBANK_BINS);
    assert_eq!(ours.len(), reference.len());
    ours.iter()
        .zip(&reference)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f32::max)
}

fn signal(name: &str) -> Vec<f32> {
    std::fs::read(fixture(&format!("signal-{name}.s16le")))
        .unwrap()
        .chunks_exact(2)
        .map(|bytes| f32::from(i16::from_le_bytes([bytes[0], bytes[1]])) / 32768.0)
        .collect()
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/speaker-embedding")
        .join(name)
}
