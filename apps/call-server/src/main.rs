use std::path::PathBuf;
use std::process::ExitCode;

use conversation_call_server::{CallServer, CallServerConfig};
use tokio::signal::unix::{signal, SignalKind};

const USAGE: &str = "usage: conversation-call-server --config <absolute path>";

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), String> {
    let mut arguments = std::env::args_os().skip(1);
    let path = match (arguments.next(), arguments.next(), arguments.next()) {
        (Some(flag), Some(path), None) if flag == "--config" => PathBuf::from(path),
        _ => return Err(USAGE.to_owned()),
    };
    if !path.is_absolute() {
        return Err(USAGE.to_owned());
    }
    let config = CallServerConfig::load(&path).map_err(|error| error.to_string())?;
    let mut terminate =
        signal(SignalKind::terminate()).map_err(|_| "signal handling is unavailable")?;
    let server = CallServer::bind(config)
        .await
        .map_err(|error| format!("the call server could not listen: {}", error.kind()))?;
    let address = server
        .local_addr()
        .map_err(|_| "the call server has no address")?;
    eprintln!("call server listening on {address}");
    server
        .serve(async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        })
        .await
        .map_err(|error| format!("the call server stopped: {}", error.kind()))
}
