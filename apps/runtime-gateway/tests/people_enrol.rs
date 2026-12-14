//! `people enrol` against a real memory database. Most runs go through `run_people_command`
//! with a table embedder standing in for the model, so a clip's voices are chosen exactly; the
//! built binary is run with the configured toy model file, and to show that it refuses a
//! missing model file and malformed arguments.
//!
//! A clip is written as a 16 kHz mono 16-bit WAV file of 5 s stretches of one constant level,
//! so each stretch is cut as one window whose first sample is that level; the table embedder
//! maps the level to a fixed voice. Embeddings have five axes: Chris on the first, Jack on the
//! second, a stranger nobody has stored on the fifth.
#![cfg(unix)]

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use conversation_memory::{PeopleStore, PersonMaturity, SignatureModel, SqliteMemoryStore};
use conversation_model_adapters::synthetic_voice;
use conversation_protocol::{PersonId, RuntimeError};
use conversation_runtime::{FileEnrolmentTarget, SpeakerFuture, VoiceEmbedder};
use conversation_runtime_gateway::{
    parse_people_arguments, run_people_command, PeopleCommand, MAX_ENROLMENT_CLIP_SAMPLES,
};
use conversation_speaker_embedding::speaker_model_digest;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use support::assert_content_free_stderr;

/// Deliberately fake signature keys: 64 hexadecimal characters, nothing more.
const KEY: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const OTHER_KEY: &str = "3333333333333333333333333333333333333333333333333333333333333333";

const WINDOW: usize = 80_000;

// Levels a clip's stretches are made of; each names the voice the embedder returns.
const CHRIS: i16 = 16_384;
const JACK: i16 = 19_661;
const STRANGER: i16 = 26_214;
/// Scores about 0.7 against Chris: a possible match, not a confident one.
const LIKE_CHRIS: i16 = 13_107;

const REFUSED: &str = "the enrolment was refused";

fn voice(level: i16) -> Vec<f32> {
    match level {
        CHRIS => vec![1.0, 0.0, 0.0, 0.0, 0.0],
        JACK => vec![0.0, 1.0, 0.0, 0.0, 0.0],
        STRANGER => vec![0.0, 0.0, 0.0, 0.0, 1.0],
        LIKE_CHRIS => vec![0.7, 0.0, 0.0, 0.714, 0.0],
        other => panic!("a level the table does not know: {other}"),
    }
}

struct TableEmbedder {
    model: SignatureModel,
    calls: AtomicUsize,
}

impl VoiceEmbedder for TableEmbedder {
    fn model(&self) -> &SignatureModel {
        &self.model
    }

    fn embed(
        &self,
        samples: Vec<f32>,
        _cancellation: CancellationToken,
    ) -> SpeakerFuture<'_, Result<Vec<f32>, RuntimeError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        // 16-bit samples decode to value / 32768, which is exact for every level above.
        let level = (samples[0] * 32_768.0).round() as i16;
        Box::pin(async move { Ok(voice(level)) })
    }
}

/// Values from the runtime's own test policy: maturity takes 15 s of speech, three of the
/// clips' 5 s windows, and one kept window is enough for a clip to make a person mature, so
/// that speech alone decides it. The model file named does not exist: the runs that pass a
/// table embedder never open it.
fn section(key_env: &str) -> String {
    section_with_model(
        key_env,
        Path::new("/nonexistent/people-enrol-test/voice-model.onnx"),
        &"0".repeat(64),
    )
}

fn section_with_model(key_env: &str, model_path: &Path, model_sha256: &str) -> String {
    format!(
        "key_env = \"{key_env}\"\nwait_ms = 1000\nconfident_score = 0.80\npossible_score = 0.60\nmargin = 0.10\nanchor_score = 0.85\nmin_sample_ms = 1500\nmaturity_speech_ms = 15000\nrefinement_cap = 3\nfile_min_kept_share = 0.75\nfile_min_mature_windows = 1\nmodel = \"wespeaker-fbank-v1\"\nmodel_path = \"{}\"\nmodel_sha256 = \"{model_sha256}\"\n",
        model_path.to_string_lossy().replace('\\', "\\\\")
    )
}

/// The engine's toy model file, made for the tests: a real model's shape, no weights.
fn toy_model() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/speaker-embedding/tests/fixtures/speaker-embedding/toy-speaker.onnx")
        .canonicalize()
        .unwrap()
}

/// Schema 3, offline, with `[memory]` on `database` and the given `[speaker_identity]` body.
fn config(database: &Path, speaker_identity: Option<&str>) -> String {
    let mut config = format!(
        r#"schema_version = 3
privacy_mode = "local-only"

[language]
backend = "ollama-compatible"
execution = "local"
provider = "local-language"
provider_host = "language-host"
endpoint = "http://127.0.0.1:9"
model = "local-model-id"
thinking = false
temperature = 0.7
seed = 42
num_predict = 1024
num_ctx = 8192
max_assistant_content_bytes = 65536

[persona]
mode = "direct-answer"
warmth = 80
humor = 60
teasing = 40
initiative = 35
directness = 80
intimacy = 30
verbosity = 20
follow_up_frequency = 25

[[provider_hosts]]
id = "language-host"
ownership = "external"
readiness_url = "http://127.0.0.1:9/api/tags"
startup_timeout_ms = 5000
environment = "inherit"

[memory]
database = "{}"
maximum_items = 4
maximum_bytes = 4096
"#,
        database.to_string_lossy().replace('\\', "\\\\")
    );
    if let Some(body) = speaker_identity {
        config.push_str("\n[speaker_identity]\n");
        config.push_str(body);
    }
    config
}

struct Fixture {
    directory: TempDir,
    config: PathBuf,
    key_env: String,
    store: SqliteMemoryStore,
    embedder: Arc<TableEmbedder>,
}

impl Fixture {
    /// `name` makes the key's environment variable this test's own: tests in one process share
    /// the environment.
    fn new(name: &str) -> Self {
        let key_env = format!("CONVERSATION_TEST_PEOPLE_ENROL_KEY_{name}");
        Self::with_section(&key_env, Some(&section(&key_env)))
    }

    fn with_section(key_env: &str, speaker_identity: Option<&str>) -> Self {
        std::env::set_var(key_env, KEY);
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("people-memory.sqlite3");
        SqliteMemoryStore::initialize(&database).unwrap();
        let config = directory.path().join("gateway.toml");
        std::fs::write(&config, self::config(&database, speaker_identity)).unwrap();
        let store = SqliteMemoryStore::open(&database).unwrap();
        Self {
            directory,
            config,
            key_env: key_env.to_owned(),
            store,
            embedder: Arc::new(TableEmbedder {
                model: SignatureModel::new("ecapa", "1").unwrap(),
                calls: AtomicUsize::new(0),
            }),
        }
    }

    /// One 5 s window per level, written to a file in the fixture's directory.
    fn clip(&self, file: &str, levels: &[i16]) -> PathBuf {
        let samples: Vec<i16> = levels
            .iter()
            .flat_map(|&level| std::iter::repeat_n(level, WINDOW))
            .collect();
        let path = self.directory.path().join(file);
        std::fs::write(&path, wav(16_000, 1, &samples)).unwrap();
        path
    }

    fn missing_audio(&self) -> PathBuf {
        self.directory.path().join("no-such-clip.wav")
    }

    async fn enrol(
        &self,
        target: FileEnrolmentTarget,
        audio: &Path,
        check: bool,
    ) -> (String, Result<(), String>) {
        self.run(PeopleCommand::Enrol {
            target,
            audio: audio.to_owned(),
            check,
        })
        .await
    }

    async fn list(&self) -> String {
        let (output, result) = self.run(PeopleCommand::List).await;
        result.unwrap();
        output
    }

    async fn run(&self, command: PeopleCommand) -> (String, Result<(), String>) {
        let mut output = Vec::new();
        let embedder: Arc<dyn VoiceEmbedder> = self.embedder.clone();
        let result = run_people_command(&self.config, command, Some(embedder), &mut output)
            .await
            .map_err(|error| error.to_string());
        (String::from_utf8(output).unwrap(), result)
    }

    fn embedded(&self) -> usize {
        self.embedder.calls.load(Ordering::SeqCst)
    }

    fn owner_line(&self, file: usize) -> String {
        let maturity = match self.store.person(PersonId::OWNER).unwrap().maturity() {
            PersonMaturity::Provisional => "provisional",
            PersonMaturity::Mature => "mature",
        };
        format!("1\towner\t{maturity}\t-\tconversation=0\tfile={file}\t-\n")
    }

    /// Stores Chris from four windows of his voice; he is then mature, as person 2.
    async fn chris(&self) {
        let clip = self.clip("chris.wav", &[CHRIS; 4]);
        let (_, result) = self.enrol(name("Chris"), &clip, false).await;
        result.unwrap();
    }
}

fn name(display: &str) -> FileEnrolmentTarget {
    FileEnrolmentTarget::NewPerson {
        display: display.to_owned(),
    }
}

fn wav(sample_rate_hz: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
    let data_bytes = u32::try_from(samples.len() * 2).unwrap();
    let mut bytes = Vec::with_capacity(44 + samples.len() * 2);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&channels.to_le_bytes());
    bytes.extend_from_slice(&sample_rate_hz.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate_hz * 2 * u32::from(channels)).to_le_bytes());
    bytes.extend_from_slice(&(2 * channels).to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_bytes.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

fn report(lines: &[&str]) -> String {
    lines.iter().map(|line| format!("{line}\n")).collect()
}

#[tokio::test]
async fn a_new_person_is_enrolled_and_then_listed_with_file_samples() {
    let fixture = Fixture::new("NEW_PERSON");
    let clip = fixture.clip("jack.wav", &[JACK; 2]);

    let (output, result) = fixture.enrol(name("Jack"), &clip, false).await;

    result.unwrap();
    assert_eq!(
        output,
        report(&[
            "outcome\tstored",
            "person\t2\tJack",
            "windows\t2",
            "kept\t2",
            "not-matching\t0",
            "over-limit\t0",
            "dropped-ms\t0",
            "stored-speech-ms\t10000",
            "maturity\tprovisional",
        ])
    );
    assert_eq!(
        fixture.list().await,
        fixture.owner_line(0) + "2\tperson\tprovisional\t-\tconversation=0\tfile=2\tJack\n"
    );
}

#[tokio::test]
async fn check_mode_prints_would_store_and_stores_nothing() {
    let fixture = Fixture::new("CHECK");
    let clip = fixture.clip("jack.wav", &[JACK; 2]);

    let (output, result) = fixture.enrol(name("Jack"), &clip, true).await;

    result.unwrap();
    assert_eq!(
        output,
        report(&[
            "outcome\twould-store",
            "windows\t2",
            "kept\t2",
            "not-matching\t0",
            "over-limit\t0",
            "dropped-ms\t0",
            "stored-speech-ms\t10000",
            "maturity\tprovisional",
        ])
    );
    assert_eq!(fixture.list().await, fixture.owner_line(0));
    assert!(fixture.store.signature_source_counts().unwrap().is_empty());
}

#[tokio::test]
async fn a_two_voice_clip_is_refused_with_its_reason_and_exit_failure() {
    let fixture = Fixture::new("TWO_VOICES");
    let clip = fixture.clip("two.wav", &[JACK, JACK, STRANGER, STRANGER]);

    let (output, result) = fixture.enrol(name("Jack"), &clip, false).await;

    assert_eq!(result.unwrap_err(), REFUSED);
    assert_eq!(
        output,
        report(&[
            "outcome\trefused",
            "reason\tnot-one-voice",
            "windows\t4",
            "kept\t0",
            "not-matching\t2",
            "over-limit\t0",
            "dropped-ms\t0",
            "stored-speech-ms\t0",
        ])
    );
    assert_eq!(fixture.list().await, fixture.owner_line(0));
}

#[tokio::test]
async fn a_mature_person_enrolled_again_short_of_maturity_is_refused_with_its_reason() {
    let fixture = Fixture::new("SHORT_OF_MATURITY");
    fixture.chris().await;
    let listed = fixture.list().await;
    // The deployment's model file changes: Chris has no voice under the new one.
    let replaced: Arc<dyn VoiceEmbedder> = Arc::new(TableEmbedder {
        model: SignatureModel::new("ecapa", "2").unwrap(),
        calls: AtomicUsize::new(0),
    });
    let clip = fixture.clip("chris-again.wav", &[CHRIS; 2]);

    let mut output = Vec::new();
    let result = run_people_command(
        &fixture.config,
        PeopleCommand::Enrol {
            target: FileEnrolmentTarget::Person(PersonId::new(2).unwrap()),
            audio: clip,
            check: false,
        },
        Some(replaced),
        &mut output,
    )
    .await
    .map_err(|error| error.to_string());

    assert_eq!(result.unwrap_err(), REFUSED);
    assert_eq!(
        String::from_utf8(output).unwrap(),
        report(&[
            "outcome\trefused",
            "reason\tshort-of-maturity",
            "person\t2\tChris",
            "windows\t2",
            "kept\t0",
            "not-matching\t0",
            "over-limit\t0",
            "dropped-ms\t0",
            "stored-speech-ms\t0",
            "maturity\tmature",
        ])
    );
    assert_eq!(fixture.list().await, listed);
}

#[tokio::test]
async fn a_clip_of_another_person_names_them_in_the_report() {
    let fixture = Fixture::new("ANOTHER_PERSON");
    fixture.chris().await;
    let chris_clip = fixture.clip("chris-again.wav", &[CHRIS; 2]);

    // A new person whose clip is Chris.
    let (output, result) = fixture.enrol(name("Jack"), &chris_clip, false).await;

    assert_eq!(result.unwrap_err(), REFUSED);
    assert_eq!(
        output,
        report(&[
            "outcome\trefused",
            "reason\tmatches-another-person",
            "other-person\t2\tChris",
            "windows\t2",
            "kept\t0",
            "not-matching\t0",
            "over-limit\t0",
            "dropped-ms\t0",
            "stored-speech-ms\t0",
        ])
    );

    // Chris as the target of Jack's clip, once Jack is stored as person 3.
    let jack_clip = fixture.clip("jack.wav", &[JACK; 4]);
    fixture
        .enrol(name("Jack"), &jack_clip, false)
        .await
        .1
        .unwrap();
    let (output, result) = fixture
        .enrol(
            FileEnrolmentTarget::Person(PersonId::new(2).unwrap()),
            &jack_clip,
            false,
        )
        .await;

    assert_eq!(result.unwrap_err(), REFUSED);
    assert_eq!(
        output,
        report(&[
            "outcome\trefused",
            "reason\tdoes-not-match-target",
            "other-person\t3\tJack",
            "person\t2\tChris",
            "windows\t4",
            "kept\t0",
            "not-matching\t4",
            "over-limit\t0",
            "dropped-ms\t0",
            "stored-speech-ms\t0",
            "maturity\tmature",
        ])
    );
    assert_eq!(
        fixture.list().await,
        fixture.owner_line(0)
            + "2\tperson\tmature\t-\tconversation=0\tfile=4\tChris\n\
               3\tperson\tmature\t-\tconversation=0\tfile=4\tJack\n"
    );
}

#[tokio::test]
async fn a_clip_that_resembles_a_known_person_is_stored_reports_them_and_lists_the_new_person_for_review(
) {
    let fixture = Fixture::new("RESEMBLES");
    fixture.chris().await;
    let clip = fixture.clip("like-chris.wav", &[LIKE_CHRIS; 2]);

    let (output, result) = fixture.enrol(name("Jack"), &clip, false).await;

    result.unwrap();
    assert_eq!(
        output,
        report(&[
            "outcome\tstored",
            "resembles\t2\tChris",
            "person\t3\tJack",
            "windows\t2",
            "kept\t2",
            "not-matching\t0",
            "over-limit\t0",
            "dropped-ms\t0",
            "stored-speech-ms\t10000",
            "maturity\tprovisional",
        ])
    );
    assert_eq!(
        fixture.list().await,
        fixture.owner_line(0)
            + "2\tperson\tmature\t-\tconversation=0\tfile=4\tChris\n\
               3\tperson\tprovisional\treview\tconversation=0\tfile=2\tJack\n"
    );
}

#[tokio::test]
async fn the_owner_by_person_1_and_by_owner_take_the_same_path() {
    let by_owner = Fixture::new("OWNER_BY_FLAG");
    let by_identifier = Fixture::new("OWNER_BY_IDENTIFIER");
    let config = by_owner.config.to_str().unwrap();
    let audio = "/clips/owner.wav";
    let parse = |target: &[&str]| {
        let arguments = [
            &["enrol", "--config", config][..],
            target,
            &["--audio", audio][..],
        ]
        .concat();
        parse_people_arguments(arguments.into_iter().map(std::ffi::OsString::from))
            .unwrap()
            .1
    };
    let flagged = parse(&["--owner"]);
    let identified = parse(&["--person", "1"]);
    assert_eq!(
        flagged,
        PeopleCommand::Enrol {
            target: FileEnrolmentTarget::Owner,
            audio: PathBuf::from(audio),
            check: false,
        }
    );
    assert_eq!(
        identified,
        PeopleCommand::Enrol {
            target: FileEnrolmentTarget::Person(PersonId::OWNER),
            audio: PathBuf::from(audio),
            check: false,
        }
    );
    // Three windows reach the maturity threshold, which marks an ordinary person mature and
    // never the owner.
    let mut outputs = Vec::new();
    for (fixture, target) in [
        (&by_owner, FileEnrolmentTarget::Owner),
        (&by_identifier, FileEnrolmentTarget::Person(PersonId::OWNER)),
    ] {
        let clip = fixture.clip("owner.wav", &[CHRIS; 3]);
        let (output, result) = fixture.enrol(target, &clip, false).await;
        result.unwrap();
        assert_eq!(fixture.list().await, fixture.owner_line(3));
        outputs.push(output);
    }

    assert_eq!(
        outputs[0],
        report(&[
            "outcome\tstored",
            "person\t1\t-",
            "windows\t3",
            "kept\t3",
            "not-matching\t0",
            "over-limit\t0",
            "dropped-ms\t0",
            "stored-speech-ms\t15000",
            "maturity\tprovisional",
        ])
    );
    assert_eq!(outputs[0], outputs[1]);
}

#[tokio::test]
async fn the_owners_first_clip_short_of_maturity_is_refused_and_stores_nothing() {
    let fixture = Fixture::new("OWNER_SHORT");
    // Two windows, 10 s: short of the 15 s that would mature an ordinary person.
    let clip = fixture.clip("owner.wav", &[CHRIS; 2]);
    let config = fixture.config.to_str().unwrap();
    let audio = clip.to_str().unwrap();
    let (_, command) = parse_people_arguments(
        ["enrol", "--config", config, "--owner", "--audio", audio]
            .into_iter()
            .map(std::ffi::OsString::from),
    )
    .unwrap();

    let (output, result) = fixture.run(command).await;

    assert_eq!(result.unwrap_err(), REFUSED);
    assert_eq!(
        output,
        report(&[
            "outcome\trefused",
            "reason\tshort-of-maturity",
            "person\t1\t-",
            "windows\t2",
            "kept\t0",
            "not-matching\t0",
            "over-limit\t0",
            "dropped-ms\t0",
            "stored-speech-ms\t0",
            "maturity\tprovisional",
        ])
    );
    assert!(fixture.store.signature_source_counts().unwrap().is_empty());
    assert_eq!(fixture.list().await, fixture.owner_line(0));
}

#[tokio::test]
async fn a_name_that_normalises_to_nothing_is_refused() {
    let fixture = Fixture::new("EMPTY_NAME");
    let too_long = "a".repeat(129);

    for display in ["", "   ", "!?-", too_long.as_str()] {
        // The audio does not exist: the name is refused before it is opened.
        let (output, result) = fixture
            .enrol(name(display), &fixture.missing_audio(), false)
            .await;

        assert_eq!(result.unwrap_err(), REFUSED, "{display:?}");
        assert_eq!(
            output,
            report(&[
                "outcome\trefused",
                "reason\tinvalid-name",
                "windows\t0",
                "kept\t0",
                "not-matching\t0",
                "over-limit\t0",
                "dropped-ms\t0",
                "stored-speech-ms\t0",
            ]),
            "{display:?}"
        );
    }
    assert_eq!(fixture.embedded(), 0);
    assert_eq!(fixture.list().await, fixture.owner_line(0));
}

#[tokio::test]
async fn a_name_holding_a_control_character_is_refused_and_nothing_is_stored() {
    let fixture = Fixture::new("CONTROL_NAME");
    let clip = fixture.clip("jack.wav", &[JACK; 2]);

    for display in ["Ja\tck", "Ja\nck", "Ja\0ck"] {
        let (output, result) = fixture.enrol(name(display), &clip, false).await;

        assert_eq!(result.unwrap_err(), REFUSED, "{display:?}");
        assert!(
            output.starts_with("outcome\trefused\nreason\tinvalid-name\nwindows\t0\n"),
            "{display:?}: {output}"
        );
    }
    assert_eq!(fixture.embedded(), 0);
    assert_eq!(fixture.list().await, fixture.owner_line(0));
}

#[tokio::test]
async fn a_name_with_surrounding_spaces_is_stored_and_listed_trimmed() {
    let fixture = Fixture::new("TRIMMED_NAME");
    let clip = fixture.clip("jack.wav", &[JACK; 2]);

    let (output, result) = fixture.enrol(name("  Jack  "), &clip, false).await;

    result.unwrap();
    assert!(output.contains("person\t2\tJack\n"), "{output}");
    assert_eq!(
        fixture.list().await,
        fixture.owner_line(0) + "2\tperson\tprovisional\t-\tconversation=0\tfile=2\tJack\n"
    );
}

#[tokio::test]
async fn the_owners_clip_that_resembles_a_known_person_is_refused_and_names_them() {
    let fixture = Fixture::new("OWNER_RESEMBLES");
    fixture.chris().await;
    let clip = fixture.clip("like-chris.wav", &[LIKE_CHRIS; 2]);
    let owner_maturity = match fixture.store.person(PersonId::OWNER).unwrap().maturity() {
        PersonMaturity::Provisional => "provisional",
        PersonMaturity::Mature => "mature",
    };

    for target in [
        FileEnrolmentTarget::Owner,
        FileEnrolmentTarget::Person(PersonId::OWNER),
    ] {
        let (output, result) = fixture.enrol(target.clone(), &clip, false).await;

        assert_eq!(result.unwrap_err(), REFUSED, "{target:?}");
        assert_eq!(
            output,
            report(&[
                "outcome\trefused",
                "reason\tmatches-another-person",
                "other-person\t2\tChris",
                "resembles\t2\tChris",
                "person\t1\t-",
                "windows\t2",
                "kept\t0",
                "not-matching\t0",
                "over-limit\t0",
                "dropped-ms\t0",
                "stored-speech-ms\t0",
                &format!("maturity\t{owner_maturity}"),
            ]),
            "{target:?}"
        );
    }
    assert_eq!(
        fixture.list().await,
        fixture.owner_line(0) + "2\tperson\tmature\t-\tconversation=0\tfile=4\tChris\n"
    );
}

#[tokio::test]
async fn audio_in_another_format_is_refused_and_nothing_is_stored() {
    let fixture = Fixture::new("FORMAT");
    let samples = vec![JACK; WINDOW];
    let files = [
        ("eight-khz.wav", wav(8_000, 1, &samples)),
        ("stereo.wav", wav(16_000, 2, &samples)),
        ("notes.txt", b"not audio".to_vec()),
    ];

    for (file, bytes) in files {
        let path = fixture.directory.path().join(file);
        std::fs::write(&path, bytes).unwrap();

        let (output, result) = fixture.enrol(name("Jack"), &path, false).await;

        assert_eq!(
            result.unwrap_err(),
            "the audio must be 16 kHz mono 16-bit PCM WAV",
            "{file}"
        );
        assert_eq!(output, "", "{file}");
    }
    assert_eq!(fixture.embedded(), 0);
    assert_eq!(fixture.list().await, fixture.owner_line(0));
}

#[tokio::test]
async fn an_audio_file_that_cannot_be_read_is_refused() {
    let fixture = Fixture::new("UNREADABLE");

    for path in [fixture.missing_audio(), fixture.directory.path().to_owned()] {
        let (output, result) = fixture.enrol(name("Jack"), &path, false).await;

        assert_eq!(result.unwrap_err(), "the audio file could not be read");
        assert_eq!(output, "");
    }
    assert_eq!(fixture.list().await, fixture.owner_line(0));
}

#[tokio::test]
async fn a_clip_over_ten_minutes_is_refused() {
    let fixture = Fixture::new("TOO_LONG");
    assert_eq!(MAX_ENROLMENT_CLIP_SAMPLES, 16_000 * 600);

    // More than 20 MiB on disk is refused before it is decoded: these bytes are not a WAV.
    let large = fixture.directory.path().join("large.wav");
    std::fs::write(&large, vec![0_u8; 20 * 1024 * 1024 + 1]).unwrap();
    // Under 20 MiB, but one sample over ten minutes once decoded.
    let long = fixture.directory.path().join("long.wav");
    std::fs::write(
        &long,
        wav(16_000, 1, &vec![JACK; MAX_ENROLMENT_CLIP_SAMPLES + 1]),
    )
    .unwrap();

    for path in [&large, &long] {
        let (output, result) = fixture.enrol(name("Jack"), path, false).await;

        assert_eq!(result.unwrap_err(), "the audio is longer than 10 minutes");
        assert_eq!(output, "");
    }
    assert_eq!(fixture.embedded(), 0);

    // Exactly ten minutes is accepted.
    std::fs::write(
        &long,
        wav(16_000, 1, &vec![JACK; MAX_ENROLMENT_CLIP_SAMPLES]),
    )
    .unwrap();
    let (output, result) = fixture.enrol(name("Jack"), &long, true).await;
    result.unwrap();
    assert!(
        output.starts_with("outcome\twould-store\nwindows\t120\n"),
        "{output}"
    );
    assert_eq!(fixture.list().await, fixture.owner_line(0));
}

#[tokio::test]
async fn a_configuration_without_speaker_identity_is_refused_before_the_audio_is_opened() {
    let fixture = Fixture::with_section("CONVERSATION_TEST_PEOPLE_ENROL_KEY_NO_SECTION", None);

    let (output, result) = fixture
        .enrol(name("Jack"), &fixture.missing_audio(), false)
        .await;

    assert_eq!(
        result.unwrap_err(),
        "people enrol requires a speaker_identity section"
    );
    assert_eq!(output, "");
}

#[tokio::test]
async fn a_configuration_without_file_min_kept_share_is_refused_before_the_audio_is_opened() {
    let key_env = "CONVERSATION_TEST_PEOPLE_ENROL_KEY_NO_SHARE";
    let without_share = section(key_env).replace("file_min_kept_share = 0.75\n", "");
    let fixture = Fixture::with_section(key_env, Some(&without_share));

    let (output, result) = fixture
        .enrol(name("Jack"), &fixture.missing_audio(), false)
        .await;

    assert_eq!(
        result.unwrap_err(),
        "people enrol requires file_min_kept_share"
    );
    assert_eq!(output, "");
}

#[tokio::test]
async fn a_configuration_without_file_min_mature_windows_is_refused_before_the_audio_is_opened() {
    let key_env = "CONVERSATION_TEST_PEOPLE_ENROL_KEY_NO_MATURE_WINDOWS";
    let without_windows = section(key_env).replace("file_min_mature_windows = 1\n", "");
    let fixture = Fixture::with_section(key_env, Some(&without_windows));

    let (output, result) = fixture
        .enrol(name("Jack"), &fixture.missing_audio(), false)
        .await;

    assert_eq!(
        result.unwrap_err(),
        "people enrol requires file_min_mature_windows"
    );
    assert_eq!(output, "");
}

#[tokio::test]
async fn a_wrong_signature_key_is_refused_before_the_audio_is_opened() {
    let fixture = Fixture::new("WRONG_KEY");
    // Chris's samples bind the store to the key; a store with none would take the other.
    fixture.chris().await;
    std::env::set_var(&fixture.key_env, OTHER_KEY);

    let (output, result) = fixture
        .enrol(name("Jack"), &fixture.missing_audio(), false)
        .await;

    assert_eq!(
        result.unwrap_err(),
        "speaker identity key does not match the key this memory store's voice signatures were stored with"
    );
    assert_eq!(output, "");
}

#[tokio::test]
async fn the_report_never_contains_the_audio_path_and_standard_error_never_contains_a_name() {
    let fixture = Fixture::new("CONTENT_FREE");
    fixture.chris().await;
    let jack = fixture.clip("jack-private-clip.wav", &[JACK; 2]);
    let two = fixture.clip("two-private-clip.wav", &[JACK, STRANGER]);
    let chris = fixture.clip("chris-private-clip.wav", &[CHRIS; 2]);
    let stereo = fixture.directory.path().join("stereo-private-clip.wav");
    std::fs::write(&stereo, wav(16_000, 2, &[JACK; 4])).unwrap();

    let runs = [
        fixture.enrol(name("Jack"), &jack, true).await,
        fixture.enrol(name("Jack"), &jack, false).await,
        fixture.enrol(name("Jack"), &jack, false).await,
        fixture.enrol(name("Jackie"), &two, false).await,
        fixture.enrol(name("Jackie"), &chris, false).await,
        fixture.enrol(name("Jackie"), &stereo, false).await,
        fixture
            .enrol(name("Jackie"), &fixture.missing_audio(), false)
            .await,
        fixture.enrol(name("!!!"), &jack, false).await,
    ];

    let directory = fixture.directory.path().to_str().unwrap();
    let mut failures = 0;
    for (output, result) in &runs {
        for path in [&jack, &two, &chris, &stereo] {
            let file = path.file_name().unwrap().to_str().unwrap();
            assert!(!output.contains(file), "{output}");
        }
        assert!(!output.contains(directory), "{output}");
        if let Err(error) = result {
            failures += 1;
            assert_content_free_stderr(
                error,
                &[
                    "Jack",
                    "Chris",
                    "!!!",
                    directory,
                    "private-clip",
                    fixture.config.to_str().unwrap(),
                ],
            );
        }
    }
    // Every run but the check and the first store fails.
    assert_eq!(failures, runs.len() - 2);
}

fn run_binary(arguments: &[&str], key_env: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_conversation-runtime-gateway"))
        .arg("people")
        .args(arguments)
        .env(key_env, KEY)
        .output()
        .unwrap()
}

#[test]
fn the_shipped_binary_refuses_enrol_when_the_model_file_is_missing_before_opening_the_audio() {
    let fixture = Fixture::new("SHIPPED_BINARY");
    let config = fixture.config.to_str().unwrap();
    let missing = fixture.missing_audio();

    let output = run_binary(
        &[
            "enrol",
            "--config",
            config,
            "--name",
            "Jack",
            "--audio",
            missing.to_str().unwrap(),
        ],
        &fixture.key_env,
    );

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "");
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "people command failed: speaker identity model file could not be read\n"
    );
}

#[test]
fn the_shipped_binary_enrols_a_generated_voice_with_the_configured_model() {
    let key_env = "CONVERSATION_TEST_PEOPLE_ENROL_KEY_SHIPPED_MODEL";
    let model = toy_model();
    let digest = speaker_model_digest(&std::fs::read(&model).unwrap());
    let fixture =
        Fixture::with_section(key_env, Some(&section_with_model(key_env, &model, &digest)));
    let samples: Vec<i16> = synthetic_voice(300.0, 16_000, 177_600, 2)
        .iter()
        .map(|&sample| (sample * 32_767.0).round() as i16)
        .collect();
    let clip = fixture.directory.path().join("generated-voice.wav");
    std::fs::write(&clip, wav(16_000, 1, &samples)).unwrap();

    let output = run_binary(
        &[
            "enrol",
            "--config",
            fixture.config.to_str().unwrap(),
            "--name",
            "Jack",
            "--audio",
            clip.to_str().unwrap(),
        ],
        key_env,
    );

    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(lines.contains(&"outcome\tstored"), "{stdout}");
    assert!(lines.contains(&"kept\t2"), "{stdout}");
}

#[test]
fn enrol_arguments_outside_the_form_are_refused() {
    let fixture = Fixture::new("ARGUMENTS");
    let config = fixture.config.to_str().unwrap();
    let clip = fixture.clip("jack.wav", &[JACK]);
    let audio = clip.to_str().unwrap();

    for arguments in [
        vec![
            "enrol", "--config", config, "--name", "Jack", "--owner", "--audio", audio,
        ],
        vec![
            "enrol", "--config", config, "--owner", "--person", "2", "--audio", audio,
        ],
        vec!["enrol", "--config", config, "--audio", audio],
        vec![
            "enrol", "--config", config, "--owner", "--check", "--audio", audio,
        ],
        vec!["enrol", "--config", config, "--owner"],
        vec!["enrol", "--config", config, "--owner", "--audio"],
        vec![
            "enrol", "--config", config, "--owner", "--audio", audio, "--check", "extra",
        ],
        vec![
            "enrol", "--config", config, "--person", "x", "--audio", audio,
        ],
        vec!["enrol", "--config", config, "--name", "--audio", audio],
        vec![
            "enrol", "--name", "Jack", "--config", config, "--audio", audio,
        ],
    ] {
        let output = run_binary(&arguments, &fixture.key_env);

        assert_eq!(output.status.code(), Some(1), "{arguments:?}");
        assert_eq!(String::from_utf8(output.stdout).unwrap(), "");
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            "people arguments are invalid\n",
            "{arguments:?}"
        );
    }
}

struct FailingOutput;

impl std::io::Write for FailingOutput {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("refused"))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::other("refused"))
    }
}

#[tokio::test]
async fn an_unwritable_report_is_its_own_failure_for_a_stored_and_a_refused_run() {
    let fixture = Fixture::new("UNWRITABLE");
    let jack = fixture.clip("jack-private-clip.wav", &[JACK; 2]);
    let two = fixture.clip("two-private-clip.wav", &[JACK, STRANGER]);
    let directory = fixture.directory.path().to_str().unwrap().to_owned();

    for (display, clip) in [("Jack", &jack), ("Jackie", &two)] {
        let embedder: Arc<dyn VoiceEmbedder> = fixture.embedder.clone();
        let error = run_people_command(
            &fixture.config,
            PeopleCommand::Enrol {
                target: name(display),
                audio: clip.clone(),
                check: false,
            },
            Some(embedder),
            &mut FailingOutput,
        )
        .await
        .unwrap_err()
        .to_string();

        // The write error wins over the refusal.
        assert_eq!(error, "the report could not be written", "{display}");
        assert_content_free_stderr(&error, &["Jack", &directory, "private-clip"]);
    }

    // The stored run stored Jack; the refused run stored nobody.
    assert_eq!(
        fixture.list().await,
        fixture.owner_line(0) + "2\tperson\tprovisional\t-\tconversation=0\tfile=2\tJack\n"
    );
}

#[test]
fn a_named_pipe_is_refused_without_waiting_for_a_writer() {
    let fixture = Fixture::new("NAMED_PIPE");
    let pipe = fixture.directory.path().join("clip.wav");
    let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
    assert!(made.success());
    let config = fixture.config.clone();
    let embedder: Arc<dyn VoiceEmbedder> = fixture.embedder.clone();

    // Opening a pipe for reading blocks until something writes to it, so the run is on its own
    // thread and the test waits a bounded time for it.
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut output = Vec::new();
        let result = runtime.block_on(run_people_command(
            &config,
            PeopleCommand::Enrol {
                target: name("Jack"),
                audio: pipe,
                check: false,
            },
            Some(embedder),
            &mut output,
        ));
        let _ = sender.send((output, result.map_err(|error| error.to_string())));
    });

    let (output, result) = receiver
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the run waited on the pipe instead of returning");
    assert_eq!(result.unwrap_err(), "the audio file could not be read");
    assert!(output.is_empty());
}
