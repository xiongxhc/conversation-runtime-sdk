//! The owner-run `people` mode of the gateway binary: the people the runtime knows, listed and
//! deleted from the command line. It never starts a session and writes nothing to standard
//! error but one fixed sentence per failure.

use std::ffi::OsString;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use conversation_memory::{MemoryStoreErrorKind, PeopleStore, Person, PersonMaturity};
use conversation_protocol::PersonId;
use conversation_runtime::VoiceEmbedder;

use crate::config::GatewayConfig;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PeopleCommand {
    List,
    Delete { person: PersonId },
}

/// The arguments after the leading `people`: `list --config <path>` or
/// `delete --config <path> --person <id>`, in exactly that order. `None` for anything else.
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
            let digits = arguments.next()?.into_string().ok()?;
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            PeopleCommand::Delete {
                person: PersonId::new(digits.parse().ok()?).ok()?,
            }
        }
        _ => return None,
    };
    arguments.next().is_none().then_some((config, command))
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
    _embedder: Option<Arc<dyn VoiceEmbedder>>,
    output: &mut (dyn Write + Send),
) -> Result<(), PeopleCommandError> {
    let access = GatewayConfig::people_access(config)
        .map_err(|error| PeopleCommandError(Failure::Configuration(error.to_string())))?;
    let store = access.store;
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
                    "{}\t{}\t{}\tconversation={}\tfile={}\t{}",
                    person.id().get(),
                    if person.is_owner() { "owner" } else { "person" },
                    maturity(person.maturity()),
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
    }
    Ok(())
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
