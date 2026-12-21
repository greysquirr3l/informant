//! Blocking agent calls for the prompt window.
//!
//! Every call runs on the GPUI background executor via `cx.background_spawn`;
//! nothing here is async and nothing touches tokio, keeping the window process
//! free of the agent's runtime.

use std::path::Path;

use crate::adapters::secondary::agent_client::AgentClient;
use crate::application::ipc::{PendingDto, Request, Response, code};
use crate::application::prompt_wire::prompt_view_from_dto;
use crate::domain::prompt::{PromptId, PromptView};

/// What one poll of the agent found.
#[derive(Debug)]
pub(super) enum FetchOutcome {
    /// The prompt exists; `pending` is `None` when the snapshot request failed.
    Found {
        /// The fresh view.
        view: PromptView,
        /// Current open prompts when the snapshot answered.
        pending: Option<Vec<PendingDto>>,
    },
    /// The prompt no longer exists.
    Missing,
    /// The agent refused or was unreachable.
    Failed(String),
}

/// Read the view of `id` and, when possible, the current open-prompt list.
pub(super) fn fetch_prompt(socket: &Path, id: PromptId) -> FetchOutcome {
    let mut client = match AgentClient::connect(socket) {
        Ok(client) => client,
        Err(error) => return FetchOutcome::Failed(error.to_string()),
    };
    let view = match client.request(&Request::prompt_view(id.0)) {
        Ok(Response::PromptView(dto)) => match prompt_view_from_dto(dto) {
            Ok(view) => view,
            Err(error) => return FetchOutcome::Failed(error.to_string()),
        },
        Ok(Response::Error { code: err, .. }) if err == code::NOT_FOUND => {
            return FetchOutcome::Missing;
        }
        Ok(Response::Error { code, message }) => {
            return FetchOutcome::Failed(format!("{code}: {message}"));
        }
        Ok(other) => return FetchOutcome::Failed(format!("unexpected reply {other:?}")),
        Err(error) => return FetchOutcome::Failed(error.to_string()),
    };
    let pending = match client.request(&Request::snapshot()) {
        Ok(Response::Snapshot(snapshot)) => Some(snapshot.pending),
        _ => None,
    };
    FetchOutcome::Found { view, pending }
}

/// What happened to an answer sent to the agent.
#[derive(Debug)]
pub(super) enum AnswerOutcome {
    /// Accepted; the prompt is resolved.
    Accepted,
    /// The prompt was already resolved elsewhere.
    ResolvedElsewhere,
    /// The agent refused or was unreachable.
    Failed(String),
}

/// Send one `AnswerPrompt` request over a fresh connection.
pub(super) fn send_answer(socket: &Path, request: &Request) -> AnswerOutcome {
    let mut client = match AgentClient::connect(socket) {
        Ok(client) => client,
        Err(error) => return AnswerOutcome::Failed(error.to_string()),
    };
    match client.request(request) {
        Ok(Response::Ok) => AnswerOutcome::Accepted,
        Ok(Response::Error { code: err, .. }) if err == code::NOT_FOUND => {
            AnswerOutcome::ResolvedElsewhere
        }
        Ok(Response::Error { code, message }) => {
            AnswerOutcome::Failed(format!("{code}: {message}"))
        }
        Ok(other) => AnswerOutcome::Failed(format!("unexpected reply {other:?}")),
        Err(error) => AnswerOutcome::Failed(error.to_string()),
    }
}
