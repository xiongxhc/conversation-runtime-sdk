//! Measures a voice embedding model with the runtime's own speech cutter, file enrolment,
//! matcher and classifier.
//!
//! Output is numbers and fixed words only. No name, path, signature or sample is printed, on
//! either stream, in success or in failure, and nothing is logged.

mod manifest;
mod measure;
mod score;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::time::Instant;

use conversation_model_adapters::{
    SpeakerEmbeddingEngine, SpeakerEmbeddingKind, SpeakerEmbeddingLoadError,
};
use conversation_runtime::ModelVoiceEmbedder;

use manifest::{valid_tag, Manifest};
use score::{CachedEmbedder, Grid, ScoreRequest, Values};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    Arguments,
    Manifest,
    AudioUnreadable,
    AudioFormat,
    Range,
    Not16k,
    ModelUnreadable,
    ModelDigest,
    ModelNotLoadable,
    ModelNoVector,
    Measurement,
    Values,
}

impl Failure {
    const fn sentence(self) -> &'static str {
        match self {
            Self::Arguments => "the arguments are invalid",
            Self::Manifest => "the manifest is not valid",
            Self::AudioUnreadable => "an audio file could not be read",
            Self::AudioFormat => "an audio file is not mono 16-bit PCM WAV at its declared rate",
            Self::Range => "a range lies outside its audio file",
            Self::Not16k => "this audio must be 16 kHz",
            Self::ModelUnreadable => "the model file could not be read",
            Self::ModelDigest => "the model file does not match its digest",
            Self::ModelNotLoadable => "the model could not be loaded",
            Self::ModelNoVector => "the model did not give a voice signature for the test input",
            Self::Measurement => "the measurement could not be completed",
            Self::Values => "the values file is not valid",
        }
    }
}

/// Removes the probe's temporary store first, so no path out of the probe leaves it behind.
fn fail(failure: Failure) -> ! {
    score::remove_temporary();
    eprintln!("speaker probe failed: {}", failure.sentence());
    process::exit(1);
}

fn main() {
    // A panic's own message could carry anything; it becomes the fixed sentence instead.
    std::panic::set_hook(Box::new(|_| fail(Failure::Measurement)));
    match run(std::env::args().skip(1).collect()) {
        Ok(output) => {
            score::remove_temporary();
            let mut stdout = std::io::stdout().lock();
            if stdout
                .write_all(output.as_bytes())
                .and_then(|()| stdout.flush())
                .is_err()
            {
                fail(Failure::Measurement);
            }
        }
        Err(failure) => fail(failure),
    }
}

enum Command {
    Timing {
        runs: u32,
    },
    Windows {
        manifest: PathBuf,
        min_sample_ms: u32,
        anchor_scores: Vec<f32>,
    },
    Score {
        manifest: PathBuf,
        values: PathBuf,
        request: ScoreRequest,
    },
    Anchors {
        manifest: PathBuf,
    },
}

struct Model {
    kind: SpeakerEmbeddingKind,
    path: PathBuf,
    sha256: [u8; 32],
}

const MODEL_FLAGS: [&str; 3] = ["--model-kind", "--model-path", "--model-sha256"];
const TIMING_FLAGS: [&str; 1] = ["--runs"];
const WINDOWS_FLAGS: [&str; 3] = ["--manifest", "--min-sample-ms", "--anchor-scores"];
const SCORE_FLAGS: [&str; 6] = [
    "--manifest",
    "--values",
    "--enrol-set",
    "--leave-one-out",
    "--confident-scores",
    "--margins",
];
const ANCHORS_FLAGS: [&str; 1] = ["--manifest"];
/// Flags that take no value.
const SWITCHES: [&str; 1] = ["--leave-one-out"];
const DEFAULT_RUNS: u32 = 20;
/// The most values one grid axis takes: every hundredth from 0 to 1.
const MAX_GRID_VALUES: usize = 101;

/// Nothing is printed until every step has succeeded, so a failure leaves stdout empty.
fn run(arguments: Vec<String>) -> Result<String, Failure> {
    let (model, command) = parse_arguments(arguments)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| Failure::Measurement)?;

    let started = Instant::now();
    let engine =
        SpeakerEmbeddingEngine::load(model.kind, &model.path, &model.sha256).map_err(|error| {
            match error {
                SpeakerEmbeddingLoadError::Unreadable => Failure::ModelUnreadable,
                SpeakerEmbeddingLoadError::DigestMismatch => Failure::ModelDigest,
                SpeakerEmbeddingLoadError::NotLoadable => Failure::ModelNotLoadable,
                SpeakerEmbeddingLoadError::NoVector => Failure::ModelNoVector,
            }
        })?;
    let embedder = ModelVoiceEmbedder::new(engine).map_err(|_| Failure::ModelNotLoadable)?;
    let load_us = started.elapsed().as_micros();

    match command {
        Command::Timing { runs } => {
            let timing = runtime.block_on(measure::timing(&embedder, runs))?;
            Ok(format!(
                "load load_us={load_us} dimension={}\n{timing}",
                embedder.dimension()
            ))
        }
        Command::Windows {
            manifest,
            min_sample_ms,
            anchor_scores,
        } => {
            let manifest = read_manifest(&manifest)?;
            if manifest.clips.is_empty() {
                return Err(Failure::Manifest);
            }
            runtime.block_on(measure::windows(
                &embedder,
                &manifest,
                min_sample_ms,
                &anchor_scores,
            ))
        }
        Command::Score {
            manifest,
            values,
            request,
        } => {
            let manifest = read_manifest(&manifest)?;
            let text = std::fs::read_to_string(values).map_err(|_| Failure::Values)?;
            let values = Values::parse(&text)?;
            let embedder = Arc::new(CachedEmbedder::new(embedder));
            runtime.block_on(score::score(embedder, &manifest, &values, &request))
        }
        Command::Anchors { manifest } => {
            let manifest = read_manifest(&manifest)?;
            runtime.block_on(score::anchors(&CachedEmbedder::new(embedder), &manifest))
        }
    }
}

fn read_manifest(path: &Path) -> Result<Manifest, Failure> {
    let text = std::fs::read_to_string(path).map_err(|_| Failure::Manifest)?;
    Manifest::parse(&text)
}

fn parse_arguments(arguments: Vec<String>) -> Result<(Model, Command), Failure> {
    let mut arguments = arguments.into_iter();
    let command = arguments.next().ok_or(Failure::Arguments)?;
    let command_flags: &[&str] = match command.as_str() {
        "timing" => &TIMING_FLAGS,
        "windows" => &WINDOWS_FLAGS,
        "score" => &SCORE_FLAGS,
        "anchors" => &ANCHORS_FLAGS,
        _ => return Err(Failure::Arguments),
    };
    let mut flags = BTreeMap::new();
    while let Some(flag) = arguments.next() {
        let known = MODEL_FLAGS.contains(&flag.as_str()) || command_flags.contains(&flag.as_str());
        let value = if SWITCHES.contains(&flag.as_str()) {
            String::new()
        } else {
            arguments.next().ok_or(Failure::Arguments)?
        };
        if !known || flags.insert(flag, value).is_some() {
            return Err(Failure::Arguments);
        }
    }
    let mut take = |flag: &str| flags.remove(flag).ok_or(Failure::Arguments);

    let kind = SpeakerEmbeddingKind::parse(&take("--model-kind")?).ok_or(Failure::Arguments)?;
    let path = absolute(take("--model-path")?)?;
    let sha256 = sha256(&take("--model-sha256")?)?;
    let command = match command.as_str() {
        "timing" => timing(&mut flags)?,
        "windows" => Command::Windows {
            manifest: absolute(take("--manifest")?)?,
            min_sample_ms: take("--min-sample-ms")?
                .parse()
                .map_err(|_| Failure::Arguments)?,
            anchor_scores: scores(&take("--anchor-scores")?)?,
        },
        "score" => {
            let manifest = absolute(take("--manifest")?)?;
            let values = absolute(take("--values")?)?;
            let enrol_set = flags
                .remove("--enrol-set")
                .unwrap_or_else(|| "main".to_owned());
            let grid = match (
                flags.remove("--confident-scores"),
                flags.remove("--margins"),
            ) {
                (None, None) => None,
                (Some(confident_scores), Some(margins)) => Some(Grid {
                    confident_scores: grid_axis(&confident_scores)?,
                    margins: grid_axis(&margins)?,
                }),
                _ => return Err(Failure::Arguments),
            };
            if !valid_tag(&enrol_set) {
                return Err(Failure::Arguments);
            }
            Command::Score {
                manifest,
                values,
                request: ScoreRequest {
                    enrol_set,
                    leave_one_out: flags.remove("--leave-one-out").is_some(),
                    grid,
                },
            }
        }
        _ => Command::Anchors {
            manifest: absolute(take("--manifest")?)?,
        },
    };
    Ok((Model { kind, path, sha256 }, command))
}

fn timing(flags: &mut BTreeMap<String, String>) -> Result<Command, Failure> {
    let runs = match flags.remove("--runs") {
        Some(runs) => runs.parse().map_err(|_| Failure::Arguments)?,
        None => DEFAULT_RUNS,
    };
    if runs == 0 {
        return Err(Failure::Arguments);
    }
    Ok(Command::Timing { runs })
}

/// One axis of the score grid: at most `MAX_GRID_VALUES` scores.
fn grid_axis(list: &str) -> Result<Vec<f32>, Failure> {
    let values = scores(list)?;
    if values.len() > MAX_GRID_VALUES {
        return Err(Failure::Arguments);
    }
    Ok(values)
}

fn absolute(path: String) -> Result<PathBuf, Failure> {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(Failure::Arguments)
    }
}

/// 64 hexadecimal digits.
fn sha256(hex: &str) -> Result<[u8; 32], Failure> {
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Failure::Arguments);
    }
    let mut digest = [0_u8; 32];
    for (byte, pair) in digest.iter_mut().zip(hex.as_bytes().chunks_exact(2)) {
        let pair = std::str::from_utf8(pair).map_err(|_| Failure::Arguments)?;
        *byte = u8::from_str_radix(pair, 16).map_err(|_| Failure::Arguments)?;
    }
    Ok(digest)
}

/// Comma-separated cosine scores, each finite and within -1 through 1.
fn scores(list: &str) -> Result<Vec<f32>, Failure> {
    list.split(',')
        .map(|score| match score.parse::<f32>() {
            Ok(score) if score.is_finite() && (-1.0..=1.0).contains(&score) => Ok(score),
            _ => Err(Failure::Arguments),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(list: &[&str]) -> Vec<String> {
        list.iter().map(|argument| (*argument).to_owned()).collect()
    }

    const MODEL: [&str; 6] = [
        "--model-kind",
        "wespeaker-fbank-v1",
        "--model-path",
        "/model.onnx",
        "--model-sha256",
        "00000000000000000000000000000000000000000000000000000000000000ff",
    ];

    #[test]
    fn timing_defaults_to_twenty_runs_and_reads_the_digest() {
        let mut list = vec!["timing"];
        list.extend(MODEL);
        let (model, command) = parse_arguments(arguments(&list)).unwrap();
        assert_eq!(model.sha256[31], 0xff);
        assert_eq!(model.kind, SpeakerEmbeddingKind::WeSpeaker);
        assert!(matches!(command, Command::Timing { runs: 20 }));
    }

    #[test]
    fn invalid_arguments_are_refused() {
        let windows = [
            "--manifest",
            "/m.toml",
            "--min-sample-ms",
            "1500",
            "--anchor-scores",
            "0.5,0.9",
        ];
        let mut valid = vec!["windows"];
        valid.extend(MODEL);
        valid.extend(windows);
        assert!(parse_arguments(arguments(&valid)).is_ok());

        let replace = |from: &str, to: &str| -> Vec<String> {
            valid
                .iter()
                .map(|argument| if *argument == from { to } else { argument })
                .map(str::to_owned)
                .collect()
        };
        for broken in [
            replace("windows", "enrol"),
            replace("/m.toml", "m.toml"),
            replace("/model.onnx", "model.onnx"),
            replace("wespeaker-fbank-v1", "wespeaker"),
            replace("0.5,0.9", "0.5,,0.9"),
            replace("0.5,0.9", "1.5"),
            replace("0.5,0.9", "NaN"),
            replace("1500", "-1"),
            replace("--min-sample-ms", "--runs"),
            replace(MODEL[5], "abc"),
            valid[..valid.len() - 1]
                .iter()
                .map(|argument| (*argument).to_owned())
                .collect(),
        ] {
            assert!(parse_arguments(broken.clone()).is_err(), "{broken:?}");
        }
        let mut doubled = arguments(&valid);
        doubled.extend(arguments(&["--min-sample-ms", "1500"]));
        assert!(parse_arguments(doubled).is_err());

        let mut zero_runs = vec!["timing"];
        zero_runs.extend(MODEL);
        zero_runs.extend(["--runs", "0"]);
        assert!(parse_arguments(arguments(&zero_runs)).is_err());
    }
}
