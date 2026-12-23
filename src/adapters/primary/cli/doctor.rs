//! `informant doctor`: report whether this session can run Informant well.

use std::io::Write;
use std::path::PathBuf;

use super::commands::{CliError, default_socket};
use crate::adapters::secondary::agent_client::AgentClient;
use crate::adapters::secondary::session_probe::SessionProbe;
use crate::application::doctor::{self, Level, LocalFacts};

#[cfg(feature = "gui")]
fn wayland() -> Result<(), String> {
    super::display::ensure_display().map_err(|error| error.to_string())
}

#[cfg(not(feature = "gui"))]
fn wayland() -> Result<(), String> {
    std::env::var_os("WAYLAND_DISPLAY")
        .filter(|value| !value.is_empty())
        .map(drop)
        .ok_or_else(|| "WAYLAND_DISPLAY is not set".to_owned())
}

fn local_facts(socket: Option<PathBuf>) -> LocalFacts {
    let agent = socket
        .map_or_else(default_socket, Ok)
        .map_err(|error| error.to_string())
        .and_then(|path| {
            AgentClient::connect(&path)
                .map(drop)
                .map_err(|error| format!("cannot reach the agent at {}: {error}", path.display()))
        });
    LocalFacts {
        desktop: std::env::var("XDG_CURRENT_DESKTOP")
            .ok()
            .filter(|value| !value.is_empty()),
        wayland: wayland(),
        agent,
    }
}

/// Run every check and print the report.
///
/// # Errors
/// [`CliError::ChecksFailed`] when a check at `FAIL` level was found, and
/// [`CliError::Output`] when the report cannot be written.
pub fn run_doctor(socket: Option<PathBuf>, out: &mut impl Write) -> Result<(), CliError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let local = local_facts(socket);
    let checks = runtime.block_on(doctor::run(&SessionProbe, local));
    write!(out, "{}", doctor::render(&checks))?;
    if doctor::worst(&checks) == Level::Fail {
        return Err(CliError::ChecksFailed);
    }
    Ok(())
}
