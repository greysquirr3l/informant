//! Blocking agent calls for the settings window.
//!
//! Every call runs on the GPUI background executor via `cx.background_spawn`;
//! nothing here is async and nothing starts a Tokio runtime, keeping the
//! window process free of the agent's workers.

use std::path::Path;

use crate::adapters::secondary::agent_client::AgentClient;
use crate::application::ipc::{Request, Response, SettingsDto, SettingsUpdateDto, SnapshotDto};

/// What happened to a settings update.
#[derive(Debug)]
pub(super) enum UpdateOutcome {
    /// Stored by the agent; the reply carries the saved settings.
    Updated(SettingsDto),
    /// The agent refused or was unreachable.
    Failed(String),
}

/// What happened to a mode or pause command.
#[derive(Debug)]
pub(super) enum CommandOutcome {
    /// Applied.
    Done,
    /// The agent refused or was unreachable.
    Failed(String),
}

/// What a snapshot fetch found.
#[derive(Debug)]
pub(in crate::adapters::primary::gui) enum SnapshotOutcome {
    /// The agent's current state.
    Loaded(Box<SnapshotDto>),
    /// The agent refused or was unreachable.
    Failed(String),
}

fn error_text(code: &str, message: &str) -> String {
    format!("{code}: {message}")
}

/// Send one `UpdateSettings` request over a fresh connection.
pub(super) fn send_update(socket: &Path, settings: SettingsUpdateDto) -> UpdateOutcome {
    let mut client = match AgentClient::connect(socket) {
        Ok(client) => client,
        Err(error) => return UpdateOutcome::Failed(error.to_string()),
    };
    match client.request(&Request::UpdateSettings { settings }) {
        Ok(Response::Settings(dto)) => UpdateOutcome::Updated(dto),
        Ok(Response::Error { code, message }) => UpdateOutcome::Failed(error_text(&code, &message)),
        Ok(other) => UpdateOutcome::Failed(format!("unexpected reply {other:?}")),
        Err(error) => UpdateOutcome::Failed(error.to_string()),
    }
}

/// Send a mode or pause command over a fresh connection.
pub(super) fn send_command(socket: &Path, request: &Request) -> CommandOutcome {
    let mut client = match AgentClient::connect(socket) {
        Ok(client) => client,
        Err(error) => return CommandOutcome::Failed(error.to_string()),
    };
    match client.request(request) {
        Ok(Response::Ok) => CommandOutcome::Done,
        Ok(Response::Error { code, message }) => {
            CommandOutcome::Failed(error_text(&code, &message))
        }
        Ok(other) => CommandOutcome::Failed(format!("unexpected reply {other:?}")),
        Err(error) => CommandOutcome::Failed(error.to_string()),
    }
}

/// Read the agent snapshot after a mode or pause command.
pub(in crate::adapters::primary::gui) fn fetch_snapshot(socket: &Path) -> SnapshotOutcome {
    let mut client = match AgentClient::connect(socket) {
        Ok(client) => client,
        Err(error) => return SnapshotOutcome::Failed(error.to_string()),
    };
    match client.request(&Request::snapshot()) {
        Ok(Response::Snapshot(snapshot)) => SnapshotOutcome::Loaded(Box::new(snapshot)),
        Ok(Response::Error { code, message }) => {
            SnapshotOutcome::Failed(error_text(&code, &message))
        }
        Ok(other) => SnapshotOutcome::Failed(format!("unexpected reply {other:?}")),
        Err(error) => SnapshotOutcome::Failed(error.to_string()),
    }
}
