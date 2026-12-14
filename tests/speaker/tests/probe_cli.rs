use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use conversation_model_adapters::synthetic_voice;
use conversation_speaker_embedding::speaker_model_digest;

const FAILURES: [&str; 12] = [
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
    "the values file is not valid",
];

fn toy_model() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/speaker-embedding/tests/fixtures/speaker-embedding/toy-speaker.onnx")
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
    probe_with_temporary(command, arguments, &std::env::temp_dir())
}

fn probe_with_temporary(command: &str, arguments: &[String], temporary: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_conversation-speaker-probe"))
        .arg(command)
        .args(arguments)
        .env("TMPDIR", temporary)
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

const VALUES: &str = "confident_score = 0.80\npossible_score = 0.60\nmargin = 0.10\n\
anchor_score = 0.85\nmin_sample_ms = 1500\nmaturity_speech_ms = 5000\nrefinement_cap = 3\n\
file_min_kept_share = 0.75\nfile_min_mature_windows = 2\n";

/// Generated voices: 300 Hz is label 1, 3000 Hz is label 2. Audio 1 and 2 enrol them; 3, 4
/// and 5 are 2 s items (5 at 24 kHz); 6 and 7 are further enrolment clips of each voice.
fn voices(directory: &Path) -> String {
    let files = [
        (1, 300.0, 16_000, 177_600, 1),
        (2, 3_000.0, 16_000, 177_600, 2),
        (3, 300.0, 16_000, 32_000, 5),
        (4, 3_000.0, 16_000, 32_000, 6),
        (5, 300.0, 24_000, 48_000, 7),
        (6, 300.0, 16_000, 177_600, 8),
        (7, 3_000.0, 16_000, 177_600, 9),
    ];
    let mut text = String::new();
    for (id, frequency, rate, samples, seed) in files {
        let path = directory.join(format!("voice-{id}.wav"));
        write_wav(
            &path,
            rate,
            &pcm16(&synthetic_voice(frequency, rate, samples, seed)),
        );
        text += &format!("[[audio]]\nid = {id}\npath = {path:?}\nrate_hz = {rate}\n\n");
    }
    text
}

fn enrol(label: u32, audio: u32, end: u32, set: &str) -> String {
    format!(
        "[[enrol]]\nlabel = {label}\naudio = {audio}\nstart = 0\nend = {end}\nset = {set:?}\n\n"
    )
}

fn item(label: u32, audio: u32, end: u32, condition: &str, anchor: bool) -> String {
    format!(
        "[[item]]\nlabel = {label}\naudio = {audio}\nstart = 0\nend = {end}\nsplit = \"tune\"\n\
         condition = {condition:?}\nanchor = {anchor}\n\n"
    )
}

/// Both voices enrolled; items 0 (label 1), 1 (label 2) and 2 (label 1, from 24 kHz).
fn scored_manifest(directory: &Path) -> PathBuf {
    let text = voices(directory)
        + &enrol(1, 1, 177_600, "main")
        + &enrol(2, 2, 177_600, "main")
        + &item(1, 3, 32_000, "room-room", true)
        + &item(2, 4, 32_000, "room-other", false)
        + &item(1, 5, 48_000, "media-room", false);
    write_manifest(directory, &text)
}

fn write_manifest(directory: &Path, text: &str) -> PathBuf {
    let manifest = directory.join("manifest.toml");
    std::fs::write(&manifest, text).unwrap();
    manifest
}

fn score_arguments(directory: &Path, manifest: &Path, extra: &[&str]) -> Vec<String> {
    let values = directory.join("values.toml");
    if !values.exists() {
        std::fs::write(&values, VALUES).unwrap();
    }
    let mut arguments = model_arguments(&toy_digest());
    arguments.extend([
        "--manifest".into(),
        manifest.to_str().unwrap().into(),
        "--values".into(),
        values.to_str().unwrap().into(),
    ]);
    arguments.extend(extra.iter().map(|argument| (*argument).to_owned()));
    arguments
}

fn line_starting<'a>(lines: &'a [String], prefix: &str) -> &'a str {
    let mut found = lines.iter().filter(|line| line.starts_with(prefix));
    let line = found
        .next()
        .unwrap_or_else(|| panic!("no line starts {prefix}: {lines:?}"));
    assert!(found.next().is_none(), "two lines start {prefix}");
    line
}

fn score(field_value: &str) -> f32 {
    field_value.parse().unwrap()
}

#[test]
fn score_enrols_and_scores_generated_voices() {
    let directory = tempfile::tempdir().unwrap();
    let manifest = scored_manifest(directory.path());
    let lines = stdout_lines(&probe(
        "score",
        &score_arguments(directory.path(), &manifest, &[]),
    ));

    for (index, label) in [(0, 1), (1, 2)] {
        let enrol = line_starting(&lines, &format!("enrol index={index} "));
        assert!(
            enrol.starts_with(&format!(
                "enrol index={index} label={label} set=main outcome=stored reason=- windows=2 \
                 kept=2 not_matching=0 over_limit=0 dropped_ms="
            )),
            "{enrol}"
        );
        assert_digits(field(enrol, "dropped_ms"));
        assert!(
            enrol.ends_with(" stored_speech_ms=10000 maturity=mature"),
            "{enrol}"
        );
    }
    for (index, label, ms) in [(0, 1, 2000), (1, 2, 2000), (2, 1, 2000)] {
        let item = line_starting(&lines, &format!("item index={index} "));
        assert!(
            item.starts_with(&format!(
                "item index={index} label={label} known=1 split=tune "
            )),
            "{item}"
        );
        assert_eq!(field(item, "group"), "main");
        assert_eq!(field(item, "ms"), ms.to_string());
        assert_eq!(field(item, "best"), label.to_string(), "{item}");
        assert_eq!(field(item, "evidence"), "confident", "{item}");
        assert!(score(field(item, "best_score")) >= 0.80);
        score(field(item, "runner_up"));
        assert_digits(field(item, "embed_us"));
    }
    let summary = line_starting(
        &lines,
        "summary split=tune group=main condition=room-room length=all ",
    );
    assert_eq!(field(summary, "items"), "1");
    assert_eq!(field(summary, "confident_correct"), "1");
    assert_eq!(field(summary, "confident_wrong"), "0");
    line_starting(
        &lines,
        "summary split=tune group=main condition=room-room length=medium items=1 ",
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("summary "))
            .count(),
        6
    );
    assert!(!lines.iter().any(|line| line.starts_with("grid ")));
}

#[test]
fn leave_one_out_scores_the_left_out_label_as_unknown() {
    let directory = tempfile::tempdir().unwrap();
    let manifest = scored_manifest(directory.path());
    let lines = stdout_lines(&probe(
        "score",
        &score_arguments(directory.path(), &manifest, &["--leave-one-out"]),
    ));

    let left_out: Vec<&String> = lines
        .iter()
        .filter(|line| line.starts_with("item index=1 label=2 known=0 "))
        .collect();
    assert_eq!(left_out.len(), 1, "{lines:?}");
    assert_eq!(field(left_out[0], "evidence"), "unknown", "{}", left_out[0]);
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("item "))
            .count(),
        6
    );
    let summary = line_starting(
        &lines,
        "summary split=tune group=main condition=room-other length=all ",
    );
    assert_eq!(field(summary, "items"), "1");
    assert_eq!(field(summary, "left_out_items"), "1");
    assert_eq!(field(summary, "left_out_unknown"), "1");
    assert_eq!(field(summary, "left_out_confident"), "0");
}

#[test]
fn a_second_enrol_entry_for_a_label_goes_to_that_person() {
    let directory = tempfile::tempdir().unwrap();
    let text = voices(directory.path())
        + &enrol(1, 1, 177_600, "main")
        + &enrol(1, 6, 177_600, "main")
        + &enrol(1, 7, 177_600, "main");
    let manifest = write_manifest(directory.path(), &text);
    let lines = stdout_lines(&probe(
        "score",
        &score_arguments(directory.path(), &manifest, &[]),
    ));

    assert!(
        line_starting(&lines, "enrol index=1 ")
            .starts_with("enrol index=1 label=1 set=main outcome=stored reason=- "),
        "{lines:?}"
    );
    assert!(
        line_starting(&lines, "enrol index=2 ").starts_with(
            "enrol index=2 label=1 set=main outcome=refused reason=does-not-match-target "
        ),
        "{lines:?}"
    );
}

#[test]
fn enrol_sets_select_which_entries_apply() {
    let directory = tempfile::tempdir().unwrap();
    let text =
        voices(directory.path()) + &enrol(1, 1, 177_600, "main") + &enrol(2, 2, 177_600, "s5");
    let manifest = write_manifest(directory.path(), &text);

    let main = stdout_lines(&probe(
        "score",
        &score_arguments(directory.path(), &manifest, &[]),
    ));
    assert_eq!(main.len(), 1, "{main:?}");
    assert!(main[0].starts_with("enrol index=0 label=1 set=main outcome=stored "));

    let s5 = stdout_lines(&probe(
        "score",
        &score_arguments(directory.path(), &manifest, &["--enrol-set", "s5"]),
    ));
    assert_eq!(s5.len(), 1, "{s5:?}");
    assert!(s5[0].starts_with("enrol index=1 label=2 set=s5 outcome=stored "));
}

#[test]
fn the_grid_counts_follow_the_shipped_classifier() {
    let directory = tempfile::tempdir().unwrap();
    let manifest = scored_manifest(directory.path());
    let lines = stdout_lines(&probe(
        "score",
        &score_arguments(
            directory.path(),
            &manifest,
            &["--confident-scores", "0.5,0.8,1.0", "--margins", "0.0"],
        ),
    ));

    // The values file holds possible 0.60 and anchor 0.85: 0.5 is below possible and 1.0
    // above anchor, so the gateway would refuse both; 0.8 it would accept.
    let grid: Vec<&String> = lines
        .iter()
        .filter(|line| line.starts_with("grid "))
        .collect();
    assert_eq!(grid.len(), 3, "{lines:?}");
    for (confident, correct, possible, valid) in [
        ("0.5000", "3", "0", "0"),
        ("0.8000", "3", "0", "1"),
        // At the strictest setting no score reaches 1.0, so all three items, each at least
        // 0.80 for its own person, went to possible.
        ("1.0000", "0", "3", "0"),
    ] {
        let line = line_starting(
            &lines,
            &format!("grid confident_score={confident} margin=0.0000 split=tune "),
        );
        assert_eq!(field(line, "items"), "3", "{line}");
        assert_eq!(field(line, "confident_correct"), correct, "{line}");
        assert_eq!(field(line, "confident_wrong"), "0", "{line}");
        assert_eq!(field(line, "possible"), possible, "{line}");
        assert_eq!(field(line, "unknown"), "0", "{line}");
        assert!(line.ends_with(&format!(" valid={valid}")), "{line}");
    }

    let mut one_grid = score_arguments(directory.path(), &manifest, &["--margins", "0.0"]);
    assert_fixed_failure(
        &probe("score", &one_grid),
        "the arguments are invalid",
        directory.path(),
    );
    one_grid.truncate(one_grid.len() - 2);
    one_grid.extend(["--confident-scores".into(), "0.5,,1.0".into()]);
    assert_fixed_failure(
        &probe("score", &one_grid),
        "the arguments are invalid",
        directory.path(),
    );
}

#[test]
fn anchors_prints_one_pair_per_anchor_and_other_item() {
    let directory = tempfile::tempdir().unwrap();
    let manifest = scored_manifest(directory.path());
    let mut arguments = model_arguments(&toy_digest());
    arguments.extend(["--manifest".into(), manifest.to_str().unwrap().into()]);
    let lines = stdout_lines(&probe("anchors", &arguments));

    assert_eq!(lines.len(), 2, "{lines:?}");
    let other = lines[0]
        .strip_prefix("pair anchor=0 item=1 same=0 score=")
        .unwrap();
    assert!(score(other) <= 0.50, "{other}");
    let same = lines[1]
        .strip_prefix("pair anchor=0 item=2 same=1 score=")
        .unwrap();
    assert!(score(same) >= 0.90, "{same}");
}

#[test]
fn enrolling_from_24_khz_audio_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let text = voices(directory.path()) + &enrol(1, 5, 48_000, "main");
    let manifest = write_manifest(directory.path(), &text);
    assert_fixed_failure(
        &probe("score", &score_arguments(directory.path(), &manifest, &[])),
        "this audio must be 16 kHz",
        directory.path(),
    );
}

#[test]
fn a_values_file_missing_a_key_or_holding_another_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let manifest = scored_manifest(directory.path());
    let values = directory.path().join("values.toml");
    for text in [
        VALUES.replace("refinement_cap = 3\n", ""),
        format!("{VALUES}speaker = 1\n"),
        VALUES.replace("possible_score = 0.60", "possible_score = 0.90"),
        VALUES.replace("file_min_kept_share = 0.75", "file_min_kept_share = 1.5"),
        VALUES.replace("file_min_mature_windows = 2", "file_min_mature_windows = 0"),
        // With `refinement_cap = 3`, a file run can store at most 64 - 3 = 61 samples.
        VALUES.replace(
            "file_min_mature_windows = 2",
            "file_min_mature_windows = 62",
        ),
        VALUES.replace("min_sample_ms = 1500", "min_sample_ms = 1000"),
    ] {
        std::fs::write(&values, &text).unwrap();
        assert_fixed_failure(
            &probe("score", &score_arguments(directory.path(), &manifest, &[])),
            "the values file is not valid",
            directory.path(),
        );
    }

    // The most windows a file run can store is accepted; two windows then leave a person
    // provisional.
    std::fs::write(
        &values,
        VALUES.replace(
            "file_min_mature_windows = 2",
            "file_min_mature_windows = 61",
        ),
    )
    .unwrap();
    let lines = stdout_lines(&probe(
        "score",
        &score_arguments(directory.path(), &manifest, &[]),
    ));
    assert!(
        line_starting(&lines, "enrol index=0 ").ends_with(" maturity=provisional"),
        "{lines:?}"
    );
}

#[test]
fn output_holds_no_path_no_name_and_no_vector() {
    let directory = tempfile::tempdir().unwrap();
    let manifest = scored_manifest(directory.path());
    let mut anchors = model_arguments(&toy_digest());
    anchors.extend(["--manifest".into(), manifest.to_str().unwrap().into()]);
    let runs = [
        probe(
            "score",
            &score_arguments(
                directory.path(),
                &manifest,
                &[
                    "--leave-one-out",
                    "--confident-scores",
                    "0.5",
                    "--margins",
                    "0.1",
                ],
            ),
        ),
        probe("anchors", &anchors),
    ];
    for output in runs {
        assert!(output.status.success());
        for stream in [&output.stdout, &output.stderr] {
            let text = String::from_utf8(stream.clone()).unwrap();
            assert!(!text.contains(directory.path().to_str().unwrap()), "{text}");
            assert!(!text.contains('/') && !text.contains(".wav"), "{text}");
            assert!(!text.contains("probe "), "{text}");
            assert!(!text.contains('['), "{text}");
        }
    }
}

#[test]
fn the_temporary_store_is_gone_when_the_probe_ends() {
    let directory = tempfile::tempdir().unwrap();
    let temporary = directory.path().join("temporary");
    std::fs::create_dir(&temporary).unwrap();
    let manifest = scored_manifest(directory.path());

    let stored = probe_with_temporary(
        "score",
        &score_arguments(directory.path(), &manifest, &["--leave-one-out"]),
        &temporary,
    );
    stdout_lines(&stored);
    assert_eq!(std::fs::read_dir(&temporary).unwrap().count(), 0);

    let text =
        voices(directory.path()) + &enrol(1, 1, 177_600, "main") + &enrol(1, 5, 48_000, "main");
    let refused = write_manifest(directory.path(), &text);
    let output = probe_with_temporary(
        "score",
        &score_arguments(directory.path(), &refused, &[]),
        &temporary,
    );
    assert_fixed_failure(&output, "this audio must be 16 kHz", directory.path());
    assert_eq!(std::fs::read_dir(&temporary).unwrap().count(), 0);
}

/// Labels 1 (300 Hz) and 2 (3000 Hz) enrolled; one 2 s item labelled 2 whose voice is a third
/// generated voice, 450 Hz (seed 33, the first 32,000 samples of a 177,600-sample file). On the
/// toy model that voice scores about 0.79 against label 1 and about 0.24 against label 2.
fn wrong_name_manifest(directory: &Path) -> PathBuf {
    let near = directory.join("near.wav");
    write_wav(
        &near,
        16_000,
        &pcm16(&synthetic_voice(450.0, 16_000, 177_600, 33)),
    );
    let text = voices(directory)
        + &format!("[[audio]]\nid = 8\npath = {near:?}\nrate_hz = 16000\n\n")
        + &enrol(1, 1, 177_600, "main")
        + &enrol(2, 2, 177_600, "main")
        + &item(2, 8, 32_000, "room-room", false);
    write_manifest(directory, &text)
}

/// Both settings are valid with the values file (possible 0.60 <= confident <= anchor 0.85).
const WRONG_NAME_GRID: [&str; 4] = ["--confident-scores", "0.75,0.80", "--margins", "0.10"];

fn grid_line<'a>(lines: &'a [String], confident: &str) -> &'a str {
    let line = line_starting(
        lines,
        &format!("grid confident_score={confident} margin=0.1000 split=tune "),
    );
    assert!(line.ends_with(" valid=1"), "{line}");
    line
}

#[test]
fn a_voice_confidently_given_to_another_label_counts_as_confident_wrong() {
    let directory = tempfile::tempdir().unwrap();
    let manifest = wrong_name_manifest(directory.path());
    let lines = stdout_lines(&probe(
        "score",
        &score_arguments(directory.path(), &manifest, &WRONG_NAME_GRID),
    ));

    // The premise: the item's best person is label 1, scored between 0.75 and 0.80 and leading
    // the runner-up by more than 0.10.
    let item = line_starting(&lines, "item index=0 label=2 known=1 ");
    assert_eq!(field(item, "best"), "1", "{item}");
    let best = score(field(item, "best_score"));
    assert!(best > 0.75 && best < 0.80, "{item}");
    assert!(best - score(field(item, "runner_up")) > 0.10, "{item}");
    assert_eq!(field(item, "evidence"), "possible", "{item}");

    // At 0.75 the one item is confident for label 1, not its own label 2: one wrong name.
    let loose = grid_line(&lines, "0.7500");
    assert_eq!(field(loose, "items"), "1");
    assert_eq!(field(loose, "confident_wrong"), "1", "{loose}");
    assert_eq!(field(loose, "confident_correct"), "0", "{loose}");
    assert_eq!(field(loose, "possible"), "0", "{loose}");
    // At 0.80 its score falls short of confident but reaches possible 0.60.
    let strict = grid_line(&lines, "0.8000");
    assert_eq!(field(strict, "confident_wrong"), "0", "{strict}");
    assert_eq!(field(strict, "possible"), "1", "{strict}");
    assert_eq!(field(strict, "left_out_items"), "0", "{strict}");
}

#[test]
fn a_left_out_voice_confident_for_another_label_counts_as_left_out_confident() {
    let directory = tempfile::tempdir().unwrap();
    let manifest = wrong_name_manifest(directory.path());
    let mut extra = vec!["--leave-one-out"];
    extra.extend(WRONG_NAME_GRID);
    let lines = stdout_lines(&probe(
        "score",
        &score_arguments(directory.path(), &manifest, &extra),
    ));

    // Only label 2 has items, so one pass: a store holding label 1 alone. The item scores the
    // same against label 1 and, with nobody else, leads by its whole score.
    let left_out = line_starting(&lines, "item index=0 label=2 known=0 ");
    assert_eq!(field(left_out, "best"), "1", "{left_out}");
    assert_eq!(field(left_out, "runner_up"), "-", "{left_out}");
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("item "))
            .count(),
        2
    );

    // At 0.75 the left-out line is confident for label 1, and the known line a wrong name.
    let loose = grid_line(&lines, "0.7500");
    assert_eq!(field(loose, "left_out_items"), "1", "{loose}");
    assert_eq!(field(loose, "left_out_confident"), "1", "{loose}");
    assert_eq!(field(loose, "left_out_possible"), "0", "{loose}");
    assert_eq!(field(loose, "confident_wrong"), "1", "{loose}");
    // At 0.80 it is counted apart, as possible, and nothing is confident.
    let strict = grid_line(&lines, "0.8000");
    assert_eq!(field(strict, "left_out_confident"), "0", "{strict}");
    assert_eq!(field(strict, "left_out_possible"), "1", "{strict}");
    assert_eq!(field(strict, "left_out_unknown"), "0", "{strict}");
    assert_eq!(field(strict, "confident_wrong"), "0", "{strict}");
}
