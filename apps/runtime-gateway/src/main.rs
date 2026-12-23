use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use conversation_memory::{MemoryClock, MemoryStore, SystemMemoryClock};
use conversation_runtime::TextTurnRuntime;
use conversation_runtime_gateway::{
    attach_speaker_identity, input_relay, parse_people_arguments, run_people_command,
    GatewayAdapters, GatewayConfig, GatewaySession, MediaServer, ProviderSupervisor,
    ProviderSupervisorError,
};
use tokio_util::sync::CancellationToken;

/// Bounds the wait for blocking work at exit: a write to an output nobody reads never returns.
const BLOCKING_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);

fn main() -> ExitCode {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("the async runtime could not start");
    let result = runtime.block_on(async {
        let mut arguments = env::args_os().skip(1);
        if arguments.next().is_some_and(|first| first == "people") {
            run_people(arguments).await
        } else {
            run().await
        }
    });
    runtime.shutdown_timeout(BLOCKING_SHUTDOWN_TIMEOUT);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(()) => ExitCode::FAILURE,
    }
}

/// The owner-run people mode: never starts a session and prints one fixed sentence on failure.
async fn run_people(arguments: impl Iterator<Item = std::ffi::OsString>) -> Result<(), ()> {
    let (config, command) = parse_people_arguments(arguments).ok_or_else(|| {
        eprintln!("people arguments are invalid");
    })?;
    run_people_command(&config, command, None, &mut std::io::stdout())
        .await
        .map_err(|error| {
            eprintln!("people command failed: {error}");
        })
}

async fn run() -> Result<(), ()> {
    let (config_path, protocol_v4) = parse_arguments(env::args_os().skip(1)).ok_or_else(|| {
        eprintln!("gateway arguments are invalid");
    })?;
    // Configuration errors name fixed sections and rules, never a configured value or secret.
    let adapters = GatewayConfig::load(&config_path).map_err(|error| {
        eprintln!("gateway configuration failed: {error}");
    })?;
    let status = if adapters.voice.is_some() {
        adapters.status.clone()
    } else {
        adapters.text_only_status()
    };
    let GatewayAdapters {
        context,
        language,
        voice,
        memory_store,
        memory_extraction,
        provider_hosts,
        recording,
        diarizer,
        media,
        speaker_identity,
        status: _,
    } = adapters;
    // Voice signatures live in the memory store; never start without a configured feature.
    if speaker_identity.is_some() && memory_store.is_none() {
        eprintln!("gateway speaker identity requires a memory store");
        return Err(());
    }
    // The configuration loader validates this before any runtime component is
    // started. Keep the owning handle here while each GatewaySession receives
    // only a shared capability, so every gateway exit can join the listener.
    #[cfg(feature = "media-admission-evidence")]
    if env::var_os("RUNTIME_MEDIA_ADMISSION_EVIDENCE_PATH").is_some() && media.is_none() {
        eprintln!("gateway media evidence requires configured media");
        return Err(());
    }
    let media_server = match media {
        Some(config) => Some(Arc::new(MediaServer::bind(config).await.map_err(|_| {
            eprintln!("gateway media server failed");
        })?)),
        None => None,
    };
    let cancellation = CancellationToken::new();
    #[cfg(unix)]
    stop_on_signal(cancellation.clone()).map_err(|_| {
        eprintln!("gateway signal handling failed");
    })?;
    let relay = input_relay(std::io::stdin(), cancellation.clone());
    let mut providers = match ProviderSupervisor::start(provider_hosts, relay.ended.clone()).await {
        Ok(providers) => providers,
        // The client left before the providers were ready: nothing failed.
        Err(error) if error.is_startup_cancelled() => {
            if let Some(server) = media_server.as_ref() {
                server.shutdown().await;
                #[cfg(feature = "media-admission-evidence")]
                if !server.media_evidence_complete() {
                    eprintln!("gateway media evidence incomplete");
                    return Err(());
                }
            }
            return Ok(());
        }
        Err(error) => {
            if let Some(server) = media_server.as_ref() {
                server.shutdown().await;
                #[cfg(feature = "media-admission-evidence")]
                if !server.media_evidence_complete() {
                    eprintln!("gateway media evidence incomplete");
                    return Err(());
                }
            }
            eprintln!(
                "gateway provider supervision failed: {}",
                error.diagnostic_code()
            );
            return Err(());
        }
    };
    let runtime = TextTurnRuntime::new(context, language.clone());
    let provider_failure = CancellationToken::new();
    let mut session =
        GatewaySession::new(runtime, status).with_provider_failure(provider_failure.clone());
    if protocol_v4 {
        session = session.with_v4_control();
    }
    session = session.with_control_closed(relay.ended.clone());
    let sidecar_turn_audio = voice
        .as_ref()
        .and_then(|voice| voice.sidecar_turn_audio.clone());
    if let Some(voice_adapters) = voice {
        session = session.with_voice(voice_adapters, language.clone());
    }
    if let Some(media_server) = media_server.as_ref() {
        session = session.with_media_server(Arc::clone(media_server));
    }
    if let Some(recording) = recording {
        session = session.with_recording(recording);
    }
    if let Some(diarizer) = diarizer {
        session = session.with_reconciliation(diarizer);
    }
    // Loading has read and checked the configured voice embedding model; the memory store is
    // present, checked at startup above.
    if let (Some(identity), Some(store)) = (speaker_identity, memory_store.as_ref()) {
        session = attach_speaker_identity(
            session,
            identity,
            store.clone(),
            language,
            sidecar_turn_audio,
        );
    }
    if let Some(store) = memory_store {
        let store: Arc<dyn MemoryStore> = Arc::new(store);
        let clock: Arc<dyn MemoryClock> = Arc::new(SystemMemoryClock);
        session = session.with_memory_inspection(store.clone(), clock.clone());
        if let Some(extraction) = memory_extraction {
            session = session.with_memory_extraction(
                store,
                extraction.language,
                clock,
                extraction.settings,
            );
        }
    }
    let session = session.run(relay.input, tokio::io::stdout());
    tokio::pin!(session);
    let (session_result, provider_error) = tokio::select! {
        biased;
        provider_error = providers.wait_for_exit() => {
            provider_failure.cancel();
            (session.await, Some(provider_error))
        }
        session_result = &mut session => (session_result, None),
    };
    cancellation.cancel();
    let input_result = relay.task.await;
    let shutdown = providers.shutdown().await;
    if let Some(server) = media_server.as_ref() {
        server.shutdown().await;
        #[cfg(feature = "media-admission-evidence")]
        if !server.media_evidence_complete() {
            eprintln!("gateway media evidence incomplete");
            return Err(());
        }
    }
    let failure = provider_error
        .map(supervision_failure)
        .or_else(|| {
            session_result
                .err()
                .map(|error| format!("gateway session failed: {}", error.diagnostic_code()))
        })
        .or_else(|| {
            matches!(input_result, Ok(Err(_)))
                .then(|| "gateway session failed: input_read_failed".to_owned())
        })
        .or_else(|| shutdown.err().map(supervision_failure));
    if let Some(failure) = failure {
        eprintln!("{failure}");
        return Err(());
    }
    Ok(())
}

/// Ends the client input on a termination signal, so it takes the same path as end of input:
/// the recording is closed and owned providers, which run in their own process groups, stop.
#[cfg(unix)]
fn stop_on_signal(stop: CancellationToken) -> std::io::Result<()> {
    use std::io::IsTerminal;
    use tokio::signal::unix::{signal, SignalKind};

    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    // Ctrl-C reaches the whole foreground group. A client that owns the input decides what it
    // means and ends the gateway itself, so the gateway only acts on it when run by hand.
    let interactive = std::io::stdin().is_terminal();
    tokio::spawn(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = hangup.recv() => {}
            _ = interrupt.recv(), if interactive => {}
        }
        stop.cancel();
    });
    Ok(())
}

fn supervision_failure(error: ProviderSupervisorError) -> String {
    format!(
        "gateway provider supervision failed: {}",
        error.diagnostic_code()
    )
}

fn parse_arguments(
    mut arguments: impl Iterator<Item = std::ffi::OsString>,
) -> Option<(PathBuf, bool)> {
    if arguments.next()?.to_str()? != "--config" {
        return None;
    }
    let path = PathBuf::from(arguments.next()?);
    let protocol_v4 = match arguments.next() {
        None => false,
        Some(option) if option == "--client-protocol-version" => {
            if arguments.next()? != "4" {
                return None;
            }
            true
        }
        Some(_) => return None,
    };
    if arguments.next().is_some() {
        return None;
    }
    Some((path, protocol_v4))
}

#[cfg(test)]
mod tests {
    use super::*;
    use conversation_protocol::PersonId;
    use conversation_runtime::FileEnrolmentTarget;
    use conversation_runtime_gateway::PeopleCommand;

    #[test]
    fn protocol_selection_is_explicit_exact_and_validated_before_configuration() {
        let parse = |args: &[&str]| parse_arguments(args.iter().map(std::ffi::OsString::from));
        assert_eq!(
            parse(&["--config", "/abs/config"]),
            Some((PathBuf::from("/abs/config"), false))
        );
        assert_eq!(
            parse(&["--config", "/abs/config", "--client-protocol-version", "4"]),
            Some((PathBuf::from("/abs/config"), true))
        );
        for version in ["1", "2", "3", "5", "04", "4 ", ""] {
            assert!(parse(&[
                "--config",
                "/abs/config",
                "--client-protocol-version",
                version
            ])
            .is_none());
        }
        assert!(parse(&["--config", "/abs/config", "--client-protocol-version"]).is_none());
        assert!(parse(&[
            "--config",
            "/abs/config",
            "--client-protocol-version",
            "4",
            "extra"
        ])
        .is_none());
        assert!(parse(&["--config", "/abs/config", "people"]).is_none());
    }

    #[test]
    fn a_name_that_is_a_flag_is_outside_the_enrol_form() {
        let parse =
            |args: &[&str]| parse_people_arguments(args.iter().map(std::ffi::OsString::from));
        for flag in ["--owner", "--check", "--person", "--"] {
            assert!(parse(&[
                "enrol",
                "--config",
                "/abs/config",
                "--name",
                flag,
                "--audio",
                "/abs/jack.wav",
            ])
            .is_none());
        }
        // A single dash is an unusual name, not a flag.
        assert!(parse(&[
            "enrol",
            "--config",
            "/abs/config",
            "--name",
            "-Jack",
            "--audio",
            "/abs/jack.wav",
        ])
        .is_some());
    }

    #[test]
    fn people_arguments_accept_the_three_forms_and_nothing_else() {
        let parse =
            |args: &[&str]| parse_people_arguments(args.iter().map(std::ffi::OsString::from));
        assert_eq!(
            parse(&["list", "--config", "/abs/config"]),
            Some((PathBuf::from("/abs/config"), PeopleCommand::List))
        );
        assert_eq!(
            parse(&["delete", "--config", "/abs/config", "--person", "2"]),
            Some((
                PathBuf::from("/abs/config"),
                PeopleCommand::Delete {
                    person: PersonId::new(2).unwrap()
                }
            ))
        );
        assert_eq!(
            parse(&[
                "enrol",
                "--config",
                "/abs/config",
                "--name",
                "Jack",
                "--audio",
                "/abs/jack.wav",
                "--check",
            ]),
            Some((
                PathBuf::from("/abs/config"),
                PeopleCommand::Enrol {
                    target: FileEnrolmentTarget::NewPerson {
                        display: "Jack".to_owned()
                    },
                    audio: PathBuf::from("/abs/jack.wav"),
                    check: true,
                }
            ))
        );
        assert_eq!(
            parse(&[
                "enrol",
                "--config",
                "/abs/config",
                "--person",
                "2",
                "--audio",
                "/abs/jack.wav",
            ]),
            Some((
                PathBuf::from("/abs/config"),
                PeopleCommand::Enrol {
                    target: FileEnrolmentTarget::Person(PersonId::new(2).unwrap()),
                    audio: PathBuf::from("/abs/jack.wav"),
                    check: false,
                }
            ))
        );
        for args in [
            &[][..],
            &["list"],
            &["list", "--config"],
            &["list", "/abs/config"],
            &["list", "--config", "/abs/config", "extra"],
            &["list", "--config", "/abs/config", "--person", "2"],
            &["delete", "--config", "/abs/config"],
            &["delete", "--person", "2", "--config", "/abs/config"],
            &["delete", "--config", "/abs/config", "--person", "x"],
            &["delete", "--config", "/abs/config", "--person", "+2"],
            &["delete", "--config", "/abs/config", "--person", "0"],
            &["delete", "--config", "/abs/config", "--person", ""],
            &[
                "delete",
                "--config",
                "/abs/config",
                "--person",
                "2",
                "extra",
            ],
            &["enrol", "--config", "/abs/config"],
            &["enrol", "--config", "/abs/config", "--owner"],
            &[
                "enrol",
                "--config",
                "/abs/config",
                "--audio",
                "/abs/jack.wav",
                "--owner",
            ],
            &[
                "enrol",
                "--config",
                "/abs/config",
                "--person",
                "0",
                "--audio",
                "/abs/jack.wav",
            ],
            &[
                "enrol",
                "--config",
                "/abs/config",
                "--owner",
                "--audio",
                "/abs/jack.wav",
                "--dry-run",
            ],
        ] {
            assert!(parse(args).is_none(), "{args:?}");
        }
    }
}
