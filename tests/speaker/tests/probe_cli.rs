use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use conversation_model_adapters::{speaker_model_digest, synthetic_voice};

const FAILURES: [&str; 11] = [
    "the arguments are invalid",
    "the manifest is not valid",
    "an audio file could not be read",
    "an audio file is not mono 16-bit PCM WAV at its declared rate",
    "a range lies outside its audio file",
    "this audio must be 16 kHz",
    "the model file could not be read",
    "the model file does not match its digest",
    "the model could not be loaded",
    "the model did not give a voice signature for the test input",
    "the measurement could not be completed",
];

fn toy_model() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/model-adapters/tests/fixtures/speaker-embedding/toy-speaker.onnx")
}

fn toy_digest() -> String {
    speaker_model_digest(&std::fs::read(toy_model()).unwrap())
}

fn model_arguments(digest: &str) -> Vec<String> {
    vec![
        "--model-kind".into(),
        "wespeaker-fbank-v1".into(),
        "--model-path".into(),
        toy_model().to_str().unwrap().into(),
        "--model-sha256".into(),
        digest.into(),
    ]
}

fn probe(command: &str, arguments: &[String]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_conversation-speaker-probe"))
        .arg(command)
        .args(arguments)
        .output()
        .unwrap()
}

fn pcm16(samples: &[f32]) -> Vec<i16> {
    samples
        .iter()
        .map(|sample| (sample * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16)
        .collect()
}

/// Mono 16-bit PCM WAV.
fn write_wav(path: &Path, sample_rate_hz: u32, samples: &[i16]) {
    let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&sample_rate_hz.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate_hz * 2).to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&data);
    std::fs::write(path, bytes).unwrap();
}

fn windows_arguments(manifest: &Path) -> Vec<String> {
    let mut arguments = model_arguments(&toy_digest());
    arguments.extend([
        "--manifest".into(),
        manifest.to_str().unwrap().into(),
        "--min-sample-ms".into(),
        "1500".into(),
        "--anchor-scores".into(),
        "0.5,0.9".into(),
    ]);
    arguments
}

fn stdout_lines(output: &Output) -> Vec<String> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn field<'a>(line: &'a str, key: &str) -> &'a str {
    line.split(' ')
        .find_map(|part| part.strip_prefix(&format!("{key}=")))
        .unwrap_or_else(|| panic!("{line} has no {key}"))
}

fn assert_digits(value: &str) {
    assert!(
        !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()),
        "{value}"
    );
}

#[test]
fn timing_prints_only_numbers() {
    let mut arguments = model_arguments(&toy_digest());
    arguments.extend(["--runs".into(), "3".into()]);
    let lines = stdout_lines(&probe("timing", &arguments));

    assert_eq!(lines.len(), 2, "{lines:?}");
    let load = lines[0].strip_prefix("load load_us=").unwrap();
    let (load_us, dimension) = load.split_once(' ').unwrap();
    assert_digits(load_us);
    assert_eq!(dimension, "dimension=16");
    let timing = lines[1]
        .strip_prefix("timing samples=160000 runs=3 median_us=")
        .unwrap();
    let (median, p95) = timing.split_once(" p95_us=").unwrap();
    assert_digits(median);
    assert_digits(p95);
}

#[test]
fn windows_reports_what_the_cutter_and_the_enrolment_rule_keep() {
    let directory = tempfile::tempdir().unwrap();
    let one = directory.path().join("one.wav");
    write_wav(
        &one,
        16_000,
        &pcm16(&synthetic_voice(300.0, 16_000, 241_600, 1)),
    );
    let mut two = synthetic_voice(300.0, 16_000, 80_000, 2);
    two.extend(synthetic_voice(3_000.0, 16_000, 80_000, 3));
    two.extend(synthetic_voice(300.0, 16_000, 81_600, 4));
    let two_path = directory.path().join("two.wav");
    write_wav(&two_path, 16_000, &pcm16(&two));
    let manifest = directory.path().join("manifest.toml");
    std::fs::write(
        &manifest,
        format!(
            "[[audio]]\nid = 1\npath = {one:?}\nrate_hz = 16000\n\n\
             [[audio]]\nid = 2\npath = {two_path:?}\nrate_hz = 16000\n\n\
             [[clip]]\naudio = 1\nstart = 0\nend = 241600\ntag = \"one\"\n\n\
             [[clip]]\naudio = 2\nstart = 0\nend = 241600\ntag = \"two\"\n"
        ),
    )
    .unwrap();

    let lines = stdout_lines(&probe("windows", &windows_arguments(&manifest)));

    assert_eq!(lines.len(), 6, "{lines:?}");
    for (index, tag) in [(0, "one"), (1, "two")] {
        let clip = &lines[index * 3];
        assert!(
            clip.starts_with(&format!(
                "clip index={index} tag={tag} clip_ms=15100 windows=3 "
            )),
            "{clip}"
        );
        assert_digits(field(clip, "speech_ms"));
        assert_digits(field(clip, "dropped_ms"));
        assert!(lines[index * 3 + 1].starts_with(&format!(
            "clip-kept index={index} anchor_score=0.5000 kept="
        )));
    }
    assert_eq!(
        lines[2],
        "clip-kept index=0 anchor_score=0.9000 kept=3 not_matching=0"
    );
    assert_eq!(
        lines[5],
        "clip-kept index=1 anchor_score=0.9000 kept=2 not_matching=1"
    );
}

fn assert_fixed_failure(output: &Output, expected: &str, given: &Path) {
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr.clone()).unwrap();
    let sentence = stderr
        .strip_prefix("speaker probe failed: ")
        .and_then(|rest| rest.strip_suffix('\n'))
        .unwrap_or_else(|| panic!("{stderr}"));
    assert!(FAILURES.contains(&sentence), "{stderr}");
    assert_eq!(sentence, expected);
    assert!(!stderr.contains(given.to_str().unwrap()), "{stderr}");
    assert!(
        !stderr.contains(".wav") && !stderr.contains(".toml"),
        "{stderr}"
    );
}

#[test]
fn manifest_errors_are_fixed_sentences_without_paths() {
    let directory = tempfile::tempdir().unwrap();
    let audio_16k = directory.path().join("a.wav");
    write_wav(
        &audio_16k,
        16_000,
        &pcm16(&synthetic_voice(300.0, 16_000, 32_000, 1)),
    );
    let audio_24k = directory.path().join("b.wav");
    write_wav(
        &audio_24k,
        24_000,
        &pcm16(&synthetic_voice(300.0, 24_000, 48_000, 1)),
    );
    let audio = |id: u32, path: &Path, rate: u32| {
        format!("[[audio]]\nid = {id}\npath = {path:?}\nrate_hz = {rate}\n\n")
    };
    let clip = |audio: u32, end: u32, tag: &str| {
        format!("[[clip]]\naudio = {audio}\nstart = 0\nend = {end}\ntag = {tag:?}\n\n")
    };
    let cases = [
        (
            audio(1, &audio_16k, 16_000) + &clip(1, 32_001, "past-end"),
            "a range lies outside its audio file",
        ),
        (
            audio(1, &audio_16k, 16_000) + &clip(2, 16_000, "unknown-audio"),
            "the manifest is not valid",
        ),
        (
            audio(1, Path::new("relative/a.wav"), 16_000) + &clip(1, 16_000, "relative"),
            "the manifest is not valid",
        ),
        (
            audio(1, &audio_16k, 8_000) + &clip(1, 16_000, "rate"),
            "the manifest is not valid",
        ),
        (
            audio(1, &audio_16k, 24_000) + &clip(1, 16_000, "header"),
            "an audio file is not mono 16-bit PCM WAV at its declared rate",
        ),
        (
            audio(1, &audio_16k, 16_000) + &clip(1, 16_000, "Upper"),
            "the manifest is not valid",
        ),
        (
            audio(1, &audio_16k, 16_000) + &clip(1, 16_000, "extra") + "speaker = 1\n",
            "the manifest is not valid",
        ),
        (
            audio(1, &audio_24k, 24_000) + &clip(1, 24_000, "media"),
            "this audio must be 16 kHz",
        ),
    ];

    for (text, expected) in cases {
        let manifest = directory.path().join("manifest.toml");
        std::fs::write(&manifest, &text).unwrap();
        let output = probe("windows", &windows_arguments(&manifest));
        assert_fixed_failure(&output, expected, directory.path());
    }
}

#[test]
fn a_wrong_digest_stops_the_probe_before_any_audio_is_read() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing.wav");
    let manifest = directory.path().join("manifest.toml");
    std::fs::write(
        &manifest,
        format!(
            "[[audio]]\nid = 1\npath = {missing:?}\nrate_hz = 16000\n\n\
             [[clip]]\naudio = 1\nstart = 0\nend = 16000\ntag = \"missing\"\n"
        ),
    )
    .unwrap();
    let mut arguments = model_arguments(&"0".repeat(64));
    arguments.extend([
        "--manifest".into(),
        manifest.to_str().unwrap().into(),
        "--min-sample-ms".into(),
        "1500".into(),
        "--anchor-scores".into(),
        "0.9".into(),
    ]);

    let output = probe("windows", &arguments);

    assert_fixed_failure(
        &output,
        "the model file does not match its digest",
        directory.path(),
    );
}
