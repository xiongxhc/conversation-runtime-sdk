//! The owner-run `people` mode of the gateway binary: the people the runtime knows, listed,
//! deleted and enrolled from a recording on the command line. It never starts a session and
//! writes nothing to standard error but one fixed sentence per failure.

use std::ffi::OsString;
use std::fmt;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use conversation_memory::{
    MemoryClock, MemoryStoreErrorKind, PeopleStore, Person, PersonMaturity, PersonName,
    SystemMemoryClock,
};
use conversation_model_adapters::wav_pcm16_mono_16k;
use conversation_protocol::PersonId;
use conversation_runtime::{
    name_key, EnrolmentRefusal, FileEnrolment, FileEnrolmentOutcome, FileEnrolmentReport,
    FileEnrolmentRequest, FileEnrolmentTarget, VoiceEmbedder,
};
use tokio_util::sync::CancellationToken;

use crate::config::{voice_embedding_model_unavailable, GatewayConfig};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PeopleCommand {
    List,
    Delete {
        person: PersonId,
    },
    Enrol {
        target: FileEnrolmentTarget,
        audio: PathBuf,
        check: bool,
    },
}

/// The longest clip `enrol` takes: 10 minutes at 16 kHz.
pub const MAX_ENROLMENT_CLIP_SAMPLES: usize = 9_600_000;
/// The largest audio file `enrol` reads; 10 minutes of 16 kHz 16-bit audio is under it.
const MAX_ENROLMENT_FILE_BYTES: u64 = 20 * 1024 * 1024;

/// The arguments after the leading `people`, in exactly one of these orders:
/// `list --config <path>`, `delete --config <path> --person <id>`, or
/// `enrol --config <path> (--name <name> | --person <id> | --owner) --audio <path> [--check]`.
/// `None` for anything else.
pub fn parse_people_arguments(
    mut arguments: impl Iterator<Item = OsString>,
) -> Option<(PathBuf, PeopleCommand)> {
    let subcommand = arguments.next()?;
    if arguments.next()? != "--config" {
        return None;
    }
    // The path is checked where the gateway checks its own: when the configuration loads.
    let config = PathBuf::from(arguments.next()?);
    let command = match subcommand.to_str()? {
        "list" => PeopleCommand::List,
        "delete" => {
            if arguments.next()? != "--person" {
                return None;
            }
            PeopleCommand::Delete {
                person: person_id(arguments.next()?)?,
            }
        }
        "enrol" => {
            let target = match arguments.next()?.to_str()? {
                "--name" => {
                    let display = arguments.next()?.into_string().ok()?;
                    // A flag where the name belongs is a malformed command, not a name.
                    if display.starts_with("--") {
                        return None;
                    }
                    FileEnrolmentTarget::NewPerson { display }
                }
                "--person" => FileEnrolmentTarget::Person(person_id(arguments.next()?)?),
                "--owner" => FileEnrolmentTarget::Owner,
                _ => return None,
            };
            if arguments.next()? != "--audio" {
                return None;
            }
            let audio = PathBuf::from(arguments.next()?);
            let check = match arguments.next() {
                None => false,
                Some(flag) if flag == "--check" => true,
                Some(_) => return None,
            };
            PeopleCommand::Enrol {
                target,
                audio,
                check,
            }
        }
        _ => return None,
    };
    arguments.next().is_none().then_some((config, command))
}

/// A decimal person identifier: digits only.
fn person_id(argument: OsString) -> Option<PersonId> {
    let digits = argument.into_string().ok()?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    PersonId::new(digits.parse().ok()?).ok()
}

/// Why a people command failed. Its text is one fixed sentence and holds no name, path or value.
#[derive(Debug)]
pub struct PeopleCommandError(Failure);

#[derive(Debug)]
enum Failure {
    OwnerProtected,
    UnknownPerson,
    Configuration(String),
    Store,
    ReportNotWritten,
    NoSpeakerIdentity,
    NoKeptShare,
    AudioTooLong,
    AudioUnreadable,
    AudioFormat,
    EnrolmentNotCompleted,
    EnrolmentRefused,
}

impl fmt::Display for PeopleCommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Failure::OwnerProtected => formatter.write_str("the owner cannot be deleted"),
            Failure::UnknownPerson => formatter.write_str("no person has that identifier"),
            // Configuration errors name fixed sections and rules, never a configured value.
            Failure::Configuration(text) => formatter.write_str(text),
            Failure::Store => formatter.write_str("the memory store refused the operation"),
            Failure::ReportNotWritten => formatter.write_str("the report could not be written"),
            Failure::NoSpeakerIdentity => {
                formatter.write_str("people enrol requires a speaker_identity section")
            }
            Failure::NoKeptShare => {
                formatter.write_str("people enrol requires file_min_kept_share")
            }
            Failure::AudioTooLong => formatter.write_str("the audio is longer than 10 minutes"),
            Failure::AudioUnreadable => formatter.write_str("the audio file could not be read"),
            Failure::AudioFormat => {
                formatter.write_str("the audio must be 16 kHz mono 16-bit PCM WAV")
            }
            Failure::EnrolmentNotCompleted => {
                formatter.write_str("the enrolment could not be completed")
            }
            Failure::EnrolmentRefused => formatter.write_str("the enrolment was refused"),
        }
    }
}

impl std::error::Error for PeopleCommandError {}

impl From<conversation_memory::MemoryStoreError> for PeopleCommandError {
    fn from(error: conversation_memory::MemoryStoreError) -> Self {
        Self(match error.kind() {
            MemoryStoreErrorKind::NotFound => Failure::UnknownPerson,
            MemoryStoreErrorKind::Conflict => Failure::OwnerProtected,
            _ => Failure::Store,
        })
    }
}

/// Runs one people command against the store the configuration names.
pub async fn run_people_command(
    config: &Path,
    command: PeopleCommand,
    embedder: Option<Arc<dyn VoiceEmbedder>>,
    output: &mut (dyn Write + Send),
) -> Result<(), PeopleCommandError> {
    let access = GatewayConfig::people_access(config)
        .map_err(|error| PeopleCommandError(Failure::Configuration(error.to_string())))?;
    let store = Arc::new(access.store);
    match command {
        PeopleCommand::List => {
            let counts = store.signature_source_counts()?;
            let mut people = store.people()?;
            people.sort_by_key(Person::id);
            for person in people {
                let held = counts
                    .iter()
                    .find(|(id, _)| *id == person.id())
                    .map(|(_, counts)| *counts)
                    .unwrap_or_default();
                writeln!(
                    output,
                    "{}\t{}\t{}\t{}\tconversation={}\tfile={}\t{}",
                    person.id().get(),
                    if person.is_owner() { "owner" } else { "person" },
                    maturity(person.maturity()),
                    if person.needs_review() { "review" } else { "-" },
                    held.conversation,
                    held.file,
                    names(&person),
                )
                .map_err(|_| PeopleCommandError(Failure::ReportNotWritten))?;
            }
        }
        PeopleCommand::Delete { person } => {
            let held = store.person(person)?;
            store.delete_person(person)?;
            writeln!(output, "deleted\t{}\t{}", person.get(), names(&held))
                .map_err(|_| PeopleCommandError(Failure::ReportNotWritten))?;
        }
        PeopleCommand::Enrol {
            target,
            audio,
            check,
        } => {
            // 1. The configuration, before anything else is read.
            let settings = access
                .speaker_identity
                .ok_or(PeopleCommandError(Failure::NoSpeakerIdentity))?;
            let min_kept_share = settings
                .file_min_kept_share
                .ok_or(PeopleCommandError(Failure::NoKeptShare))?;
            let embedder = embedder.ok_or_else(|| {
                PeopleCommandError(Failure::Configuration(
                    voice_embedding_model_unavailable().to_string(),
                ))
            })?;
            // A name that cannot be stored is refused before the audio is opened, with the
            // report the run itself would give.
            if let FileEnrolmentTarget::NewPerson { display } = &target {
                if name_key(display)
                    .and_then(|key| PersonName::new(display.as_str(), key).ok())
                    .is_none()
                {
                    let report = FileEnrolmentReport {
                        person: None,
                        windows: 0,
                        kept: 0,
                        not_matching: 0,
                        over_limit: 0,
                        dropped_ms: 0,
                        stored_speech_ms: 0,
                        maturity: None,
                        resembles: None,
                        outcome: FileEnrolmentOutcome::Refused(EnrolmentRefusal::InvalidName),
                    };
                    return write_enrolment_report(store.as_ref(), &report, output);
                }
            }

            // 2. The audio.
            let samples = read_clip(&audio)?;

            // 3. The run.
            let at = SystemMemoryClock
                .now()
                .map_err(|_| PeopleCommandError(Failure::EnrolmentNotCompleted))?;
            let enrolment = FileEnrolment {
                store: store.clone(),
                key: settings.key,
                embedder,
                policy: settings.policy,
                min_kept_share,
            };
            let report = enrolment
                .run(
                    FileEnrolmentRequest {
                        target,
                        samples,
                        at,
                        check,
                    },
                    CancellationToken::new(),
                )
                .await
                .map_err(|_| PeopleCommandError(Failure::EnrolmentNotCompleted))?;

            // 4. The report.
            return write_enrolment_report(store.as_ref(), &report, output);
        }
    }
    Ok(())
}

/// The clip's samples, or the fixed sentence for a file that is too long, unreadable or in
/// another format.
fn read_clip(path: &Path) -> Result<Vec<f32>, PeopleCommandError> {
    let unreadable = || PeopleCommandError(Failure::AudioUnreadable);
    // Only a regular file is read. Opening a named pipe blocks until something writes to it,
    // so the path is checked before it is opened, and the opened file again in case the
    // path changed in between.
    if !std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return Err(unreadable());
    }
    let file = File::open(path).map_err(|_| unreadable())?;
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Err(unreadable());
    }
    let mut bytes = Vec::new();
    // One byte past the limit is enough to know the file is over it.
    file.take(MAX_ENROLMENT_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unreadable())?;
    if bytes.len() as u64 > MAX_ENROLMENT_FILE_BYTES {
        return Err(PeopleCommandError(Failure::AudioTooLong));
    }
    let samples =
        wav_pcm16_mono_16k(&bytes).map_err(|_| PeopleCommandError(Failure::AudioFormat))?;
    if samples.len() > MAX_ENROLMENT_CLIP_SAMPLES {
        return Err(PeopleCommandError(Failure::AudioTooLong));
    }
    Ok(samples)
}

/// Writes the report, tab-separated, a line left out when it has no value. A refused run is a
/// failure once its report is written.
fn write_enrolment_report(
    store: &dyn PeopleStore,
    report: &FileEnrolmentReport,
    output: &mut (dyn Write + Send),
) -> Result<(), PeopleCommandError> {
    // Built whole, then written once.
    let mut text = String::new();
    let mut line = |label: &str, value: &str| {
        let _ = writeln!(text, "{label}\t{value}");
    };
    let refusal = match report.outcome {
        FileEnrolmentOutcome::Refused(refusal) => Some(refusal),
        FileEnrolmentOutcome::Stored | FileEnrolmentOutcome::WouldStore => None,
    };
    line(
        "outcome",
        match report.outcome {
            FileEnrolmentOutcome::Stored => "stored",
            FileEnrolmentOutcome::WouldStore => "would-store",
            FileEnrolmentOutcome::Refused(_) => "refused",
        },
    );
    if let Some(refusal) = refusal {
        line("reason", reason(refusal));
    }
    let other_person = match refusal {
        Some(EnrolmentRefusal::MatchesAnotherPerson(person))
        | Some(EnrolmentRefusal::DoesNotMatchTarget {
            closest: Some(person),
        }) => Some(person),
        _ => None,
    };
    for (label, person) in [
        ("other-person", other_person),
        ("resembles", report.resembles),
        ("person", report.person),
    ] {
        if let Some(person) = person {
            line(label, &named(store, person));
        }
    }
    line("windows", &report.windows.to_string());
    line("kept", &report.kept.to_string());
    line("not-matching", &report.not_matching.to_string());
    line("over-limit", &report.over_limit.to_string());
    line("dropped-ms", &report.dropped_ms.to_string());
    line("stored-speech-ms", &report.stored_speech_ms.to_string());
    if let Some(held) = report.maturity {
        line("maturity", maturity(held));
    }
    output
        .write_all(text.as_bytes())
        .map_err(|_| PeopleCommandError(Failure::ReportNotWritten))?;
    match refusal {
        Some(_) => Err(PeopleCommandError(Failure::EnrolmentRefused)),
        None => Ok(()),
    }
}

/// `<id>\t<names>` for a person the report names, with `-` for names that can no longer be
/// read: the run has already happened, so its report is still printed.
fn named(store: &dyn PeopleStore, person: PersonId) -> String {
    let names = store
        .person(person)
        .map_or_else(|_| "-".to_owned(), |held| names(&held));
    format!("{}\t{names}", person.get())
}

const fn reason(refusal: EnrolmentRefusal) -> &'static str {
    match refusal {
        EnrolmentRefusal::NoSpeech => "no-speech",
        EnrolmentRefusal::InvalidName => "invalid-name",
        EnrolmentRefusal::NameTaken => "name-taken",
        EnrolmentRefusal::UnknownPerson => "unknown-person",
        EnrolmentRefusal::MatureWithoutCurrentModel => "mature-without-current-model",
        EnrolmentRefusal::MatchesAnotherPerson(_) => "matches-another-person",
        EnrolmentRefusal::NotOneVoice => "not-one-voice",
        EnrolmentRefusal::DoesNotMatchTarget { .. } => "does-not-match-target",
        EnrolmentRefusal::NoRoom => "no-room",
        EnrolmentRefusal::PeopleLimit => "people-limit",
        EnrolmentRefusal::StoreChanged => "store-changed",
    }
}

const fn maturity(maturity: PersonMaturity) -> &'static str {
    match maturity {
        PersonMaturity::Provisional => "provisional",
        PersonMaturity::Mature => "mature",
    }
}

fn names(person: &Person) -> String {
    if person.names().is_empty() {
        return "-".to_owned();
    }
    person
        .names()
        .iter()
        .map(|name| name.display())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use conversation_memory::SqliteMemoryStore;

    use super::*;

    fn report(outcome: FileEnrolmentOutcome) -> FileEnrolmentReport {
        FileEnrolmentReport {
            person: Some(PersonId::new(99).unwrap()),
            windows: 2,
            kept: 2,
            not_matching: 0,
            over_limit: 0,
            dropped_ms: 0,
            stored_speech_ms: 10_000,
            maturity: Some(PersonMaturity::Provisional),
            resembles: Some(PersonId::new(98).unwrap()),
            outcome,
        }
    }

    #[test]
    fn people_the_store_no_longer_holds_are_reported_by_identifier_with_no_names() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteMemoryStore::initialize(directory.path().join("people.sqlite3")).unwrap();

        let mut stored = Vec::new();
        write_enrolment_report(&store, &report(FileEnrolmentOutcome::Stored), &mut stored).unwrap();
        let mut refused = Vec::new();
        let error = write_enrolment_report(
            &store,
            &report(FileEnrolmentOutcome::Refused(
                EnrolmentRefusal::MatchesAnotherPerson(PersonId::new(97).unwrap()),
            )),
            &mut refused,
        )
        .unwrap_err();

        let stored = String::from_utf8(stored).unwrap();
        assert!(
            stored.starts_with("outcome\tstored\nresembles\t98\t-\nperson\t99\t-\n"),
            "{stored}"
        );
        let refused = String::from_utf8(refused).unwrap();
        assert!(
            refused.starts_with(
                "outcome\trefused\nreason\tmatches-another-person\nother-person\t97\t-\nresembles\t98\t-\nperson\t99\t-\n"
            ),
            "{refused}"
        );
        assert_eq!(error.to_string(), "the enrolment was refused");
    }
}
