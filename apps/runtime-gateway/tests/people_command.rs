//! Runs the built gateway binary in its `people` mode against a real memory database.
#![cfg(unix)]

mod support;

use std::path::PathBuf;
use std::process::{Command, Output};

use conversation_memory::{
    EnrolmentRunId, NewPerson, PeopleStore, PersonName, SignatureKey, SignatureModel,
    SignatureRole, SignatureSource, SqliteMemoryStore, VoiceSignatureDraft,
};
use conversation_protocol::{PersonId, SessionId, UnixTimestampMillis};
use tempfile::TempDir;

use support::{assert_content_free_stderr, config_contents, FakeOllamaServer, GatewayProcess};

const KEY: &str = "11111111111111111111111111111111111111111111111111111111111111aa";

struct Fixture {
    _directory: TempDir,
    config: PathBuf,
    database: PathBuf,
    store: SqliteMemoryStore,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("people-memory.sqlite3");
        SqliteMemoryStore::initialize(&database).unwrap();
        let config = directory.path().join("gateway.toml");
        std::fs::write(
            &config,
            config_contents("http://127.0.0.1:9", Some(&database)),
        )
        .unwrap();
        let store = SqliteMemoryStore::open(&database).unwrap();
        Self {
            _directory: directory,
            config,
            database,
            store,
        }
    }

    /// A person with one conversation sample and two file samples.
    fn jack(&self) -> PersonId {
        let at = UnixTimestampMillis::new(10_000).unwrap();
        let key = SignatureKey::from_hex(KEY).unwrap();
        let person = self
            .store
            .create_person(NewPerson::new(
                PersonName::new("Jack", "jack").unwrap(),
                false,
                at,
            ))
            .unwrap()
            .id();
        for (index, source) in [
            SignatureSource::Conversation(SessionId::new(1)),
            SignatureSource::File(EnrolmentRunId::new(1)),
            SignatureSource::File(EnrolmentRunId::new(2)),
        ]
        .into_iter()
        .enumerate()
        {
            let draft = VoiceSignatureDraft::new(
                SignatureModel::new("ecapa", "1").unwrap(),
                SignatureRole::Enrolment,
                vec![0.0, 1.0, index as f32, 0.0],
                5_000,
                at,
                source,
            )
            .unwrap();
            self.store.add_signature(&key, person, draft).unwrap();
        }
        person
    }

    fn run(&self, arguments: &[&str]) -> Output {
        run(arguments)
    }

    fn list(&self) -> Output {
        self.run(&["list", "--config", self.config.to_str().unwrap()])
    }

    fn delete(&self, person: &str) -> Output {
        self.run(&[
            "delete",
            "--config",
            self.config.to_str().unwrap(),
            "--person",
            person,
        ])
    }
}

fn run(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_conversation-runtime-gateway"))
        .arg("people")
        .args(arguments)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

#[test]
fn list_prints_everyone_with_their_sample_counts_by_source() {
    let fixture = Fixture::new();
    fixture.jack();
    let owner_maturity = match fixture.store.person(PersonId::OWNER).unwrap().maturity() {
        conversation_memory::PersonMaturity::Provisional => "provisional",
        conversation_memory::PersonMaturity::Mature => "mature",
    };

    let output = fixture.list();

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        format!(
            "1\towner\t{owner_maturity}\t-\tconversation=0\tfile=0\t-\n\
             2\tperson\tprovisional\t-\tconversation=1\tfile=2\tJack\n"
        )
    );
    assert_eq!(stderr(&output), "");
}

#[test]
fn delete_removes_the_person_with_their_samples_and_reports_them() {
    let fixture = Fixture::new();
    let jack = fixture.jack();

    let output = fixture.delete("2");

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "deleted\t2\tJack\n");
    assert_eq!(stderr(&output), "");
    assert!(fixture.store.person(jack).is_err());
    let counts = fixture.store.signature_source_counts().unwrap();
    assert!(counts.iter().all(|(id, _)| *id != jack));
    assert!(!stdout(&fixture.list()).contains("Jack"));
}

#[test]
fn deleting_the_owner_is_refused_and_the_owner_remains() {
    let fixture = Fixture::new();

    let output = fixture.delete("1");

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "");
    assert_eq!(
        stderr(&output).trim(),
        "people command failed: the owner cannot be deleted"
    );
    assert!(fixture.store.person(PersonId::OWNER).is_ok());
}

#[test]
fn deleting_an_unknown_identifier_is_refused() {
    let fixture = Fixture::new();

    let output = fixture.delete("99");

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "");
    assert_eq!(
        stderr(&output).trim(),
        "people command failed: no person has that identifier"
    );
}

#[test]
fn invalid_people_arguments_are_refused() {
    let fixture = Fixture::new();
    let config = fixture.config.to_str().unwrap();
    for arguments in [
        vec!["list"],
        vec!["list", "--config", config, "extra"],
        vec!["delete", "--config", config, "--person", "jack"],
        vec!["delete", "--config", config],
        vec!["frobnicate", "--config", config],
        vec![],
    ] {
        let output = fixture.run(&arguments);
        assert_eq!(output.status.code(), Some(1), "{arguments:?}");
        assert_eq!(stdout(&output), "");
        assert_eq!(
            stderr(&output).trim(),
            "people arguments are invalid",
            "{arguments:?}"
        );
    }
}

#[test]
fn a_configuration_without_memory_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("gateway.toml");
    std::fs::write(&config, config_contents("http://127.0.0.1:9", None)).unwrap();

    let output = run(&["list", "--config", config.to_str().unwrap()]);

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "");
    assert_eq!(
        stderr(&output).trim(),
        "people command failed: people command requires a memory section"
    );
}

#[test]
fn failures_never_print_a_name_or_a_path() {
    let fixture = Fixture::new();
    fixture.jack();
    let config = fixture.config.to_str().unwrap();
    let database = fixture.database.to_str().unwrap();
    let mut failures = vec![
        fixture.delete("1"),
        fixture.delete("99"),
        fixture.run(&["list"]),
        fixture.run(&["list", "--config", "relative.toml"]),
    ];
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing.toml");
    failures.push(run(&["list", "--config", missing.to_str().unwrap()]));
    for output in &failures {
        assert_eq!(output.status.code(), Some(1));
        assert_content_free_stderr(
            &stderr(output),
            &[
                "Jack",
                config,
                database,
                missing.to_str().unwrap(),
                "relative.toml",
            ],
        );
    }
}

#[tokio::test]
async fn list_and_delete_work_while_a_gateway_holds_the_same_store() {
    let server = FakeOllamaServer::completing(0).await;
    let gateway = GatewayProcess::start_with_memory(server.endpoint()).await;
    let store = gateway.memory_store();
    let at = UnixTimestampMillis::new(10_000).unwrap();
    let jack = store
        .create_person(NewPerson::new(
            PersonName::new("Jack", "jack").unwrap(),
            false,
            at,
        ))
        .unwrap()
        .id();
    let config = gateway.config_path().to_owned();
    let config_text = config.to_str().unwrap().to_owned();

    let listed = run(&["list", "--config", &config_text]);
    assert!(listed.status.success(), "{}", stderr(&listed));
    assert!(stdout(&listed).contains("Jack"));

    let deleted = run(&[
        "delete",
        "--config",
        &config_text,
        "--person",
        &jack.get().to_string(),
    ]);
    assert!(deleted.status.success(), "{}", stderr(&deleted));
    assert_eq!(stdout(&deleted), format!("deleted\t{}\tJack\n", jack.get()));
    assert!(store.person(jack).is_err());

    let exit = gateway.close().await;
    assert!(exit.status.success());
}

#[test]
fn list_shows_two_names_and_a_named_person_without_samples() {
    let fixture = Fixture::new();
    let at = UnixTimestampMillis::new(10_000).unwrap();
    let person = fixture
        .store
        .create_person(NewPerson::new(
            PersonName::new("Jack", "jack").unwrap(),
            false,
            at,
        ))
        .unwrap()
        .id();
    fixture
        .store
        .add_name(person, PersonName::new("Jackie", "jackie").unwrap())
        .unwrap();

    let output = fixture.list();

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output)
            .contains("2\tperson\tprovisional\t-\tconversation=0\tfile=0\tJack, Jackie\n"),
        "{}",
        stdout(&output)
    );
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
async fn an_unwritable_report_has_its_own_content_free_sentence() {
    use conversation_runtime_gateway::{run_people_command, PeopleCommand};
    let fixture = Fixture::new();
    let jack = fixture.jack();
    let path = fixture.config.to_str().unwrap().to_owned();
    let database = fixture.database.to_str().unwrap().to_owned();

    for command in [PeopleCommand::List, PeopleCommand::Delete { person: jack }] {
        let error = run_people_command(&fixture.config, command, None, &mut FailingOutput)
            .await
            .unwrap_err();
        let text = error.to_string();
        assert_eq!(text, "the report could not be written");
        assert_content_free_stderr(&text, &["Jack", &path, &database]);
    }
    assert!(fixture.store.person(jack).is_err());
}

#[test]
fn list_and_delete_never_open_the_model_file() {
    let fixture = Fixture::new();
    let jack = fixture.jack();
    let key_env = "CONVERSATION_TEST_PEOPLE_COMMAND_KEY_NO_MODEL_FILE";
    let model_path = fixture._directory.path().join("no-such-voice-model.onnx");
    // Schema 3 with `[speaker_identity]` naming a model file that does not exist.
    let contents = format!(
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

[speaker_identity]
key_env = "{key_env}"
wait_ms = 1000
confident_score = 0.80
possible_score = 0.60
margin = 0.10
anchor_score = 0.85
min_sample_ms = 1500
maturity_speech_ms = 5000
refinement_cap = 3
model = "wespeaker-fbank-v1"
model_path = "{}"
model_sha256 = "{}"
"#,
        fixture.database.to_string_lossy().replace('\\', "\\\\"),
        model_path.to_string_lossy().replace('\\', "\\\\"),
        "0".repeat(64)
    );
    std::fs::write(&fixture.config, contents).unwrap();
    assert!(!model_path.exists());
    let config = fixture.config.to_str().unwrap();
    let people = |arguments: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_conversation-runtime-gateway"))
            .arg("people")
            .args(arguments)
            .env(key_env, KEY)
            .output()
            .unwrap()
    };

    let listed = people(&["list", "--config", config]);
    assert!(listed.status.success(), "{}", stderr(&listed));
    assert!(stdout(&listed).contains("\tJack\n"));
    assert_eq!(stderr(&listed), "");

    let deleted = people(&["delete", "--config", config, "--person", "2"]);
    assert!(deleted.status.success(), "{}", stderr(&deleted));
    assert_eq!(stdout(&deleted), "deleted\t2\tJack\n");
    assert_eq!(stderr(&deleted), "");
    assert!(fixture.store.person(jack).is_err());
}
