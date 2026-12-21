//! Blocking requests, SQLite history reads and clocks for the Control Center.
//!
//! Everything here runs on GPUI's background executor via `background_spawn`;
//! the window process never starts an async runtime.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::adapters::secondary::agent_client::AgentClient;
use crate::adapters::secondary::sqlite::{Mode, SqliteStore, default_history_path};
use crate::application::activity_chart::{ActivityChart, ActivityVm, ChartNow, Range};
use crate::application::control_center::{
    APP_ROW_CAP, AppRowVm, DayTotals, app_rows, initial_span, span_bounds,
};
use crate::application::ipc::{
    BlocklistsDto, DeniedListDto, NoArgs, ProfilesDto, Request, Response, SettingsUpdateDto,
    SnapshotDto,
};
use crate::application::record_event::StoreError;

/// Timeout for one request/reply round trip.
const UI_TIMEOUT: Duration = Duration::from_secs(5);
/// Nanoseconds in one second.
const NANOS: i64 = 1_000_000_000;
/// Seconds in one day.
const DAY_SECS: i64 = 86_400;

/// The current wall clock in unix nanoseconds, read at the adapter boundary.
pub(super) fn now_nanos() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX)
        })
}

/// The UTC offset used for the chart's hour window.
///
/// The project has no timezone crate and the popover only needs recent-minute
/// labels and a rolling hour window; UTC is used and documented, mirroring the
/// monitor.
pub(super) const fn utc_offset_secs() -> i32 {
    0
}

/// Every IPC read the popover needs from one connection.
#[derive(Debug)]
pub(super) struct AgentState {
    /// Snapshot reply.
    pub snapshot: Result<SnapshotDto, String>,
    /// Profiles reply.
    pub profiles: Result<ProfilesDto, String>,
    /// Blocklists reply.
    pub blocklists: Result<BlocklistsDto, String>,
    /// Recently denied reply.
    pub denied: Result<DeniedListDto, String>,
}

/// History read for the initial popover paint.
#[derive(Debug)]
pub(super) struct InitialHistory {
    /// Chart state (loading is never returned here).
    pub activity: ActivityVm,
    /// Last-24-hour totals, when the history database could be read.
    pub day: Option<DayTotals>,
    /// Per-app rows for the initial span.
    pub apps: Vec<AppRowVm>,
    /// Initial selected bucket span.
    pub span: Option<(usize, usize)>,
    /// A non-fatal history note (for example totals unavailable).
    pub note: Option<String>,
}

impl InitialHistory {
    /// An unavailable history state with `reason` painted under the chart.
    fn unavailable(reason: &str) -> Self {
        Self {
            activity: ActivityVm::Unavailable(reason.to_owned()),
            day: None,
            apps: Vec::new(),
            span: None,
            note: None,
        }
    }
}

/// Everything one open/reload fetches.
#[derive(Debug)]
pub(super) struct InitialLoad {
    /// Agent IPC state.
    pub agent: AgentState,
    /// Read-only history state.
    pub history: InitialHistory,
}

/// Fetch snapshot, profiles, blocklists and recently denied over one connection.
pub(super) fn fetch_state(socket: &Path) -> AgentState {
    let mut client = match AgentClient::connect_with_timeout(socket, UI_TIMEOUT) {
        Ok(client) => client,
        Err(error) => {
            let message = error.to_string();
            return AgentState {
                snapshot: Err(message.clone()),
                profiles: Err(message.clone()),
                blocklists: Err(message.clone()),
                denied: Err(message),
            };
        }
    };
    let snapshot = match client.request(&Request::snapshot()) {
        Ok(Response::Snapshot(dto)) => Ok(dto),
        Ok(Response::Error { code, message }) => Err(format!("{code}: {message}")),
        Ok(other) => Err(format!("unexpected reply: {other:?}")),
        Err(error) => Err(error.to_string()),
    };
    let profiles = match client.request(&Request::list_profiles()) {
        Ok(Response::Profiles(dto)) => Ok(dto),
        Ok(Response::Error { code, message }) => Err(format!("{code}: {message}")),
        Ok(other) => Err(format!("unexpected reply: {other:?}")),
        Err(error) => Err(error.to_string()),
    };
    let blocklists = match client.request(&Request::ListBlocklists(NoArgs {})) {
        Ok(Response::Blocklists(dto)) => Ok(dto),
        Ok(Response::Error { code, message }) => Err(format!("{code}: {message}")),
        Ok(other) => Err(format!("unexpected reply: {other:?}")),
        Err(error) => Err(error.to_string()),
    };
    let denied = match client.request(&Request::RecentlyDenied(NoArgs {})) {
        Ok(Response::RecentlyDenied(dto)) => Ok(dto),
        Ok(Response::Error { code, message }) => Err(format!("{code}: {message}")),
        Ok(other) => Err(format!("unexpected reply: {other:?}")),
        Err(error) => Err(error.to_string()),
    };
    AgentState {
        snapshot,
        profiles,
        blocklists,
        denied,
    }
}

/// Send one settings update and require the stored settings reply.
pub(super) fn send_settings(socket: &Path, settings: SettingsUpdateDto) -> Result<(), String> {
    let mut client =
        AgentClient::connect_with_timeout(socket, UI_TIMEOUT).map_err(|e| e.to_string())?;
    match client.request(&Request::UpdateSettings { settings }) {
        Ok(Response::Settings(_)) => Ok(()),
        Ok(Response::Error { code, message }) => Err(format!("{code}: {message}")),
        Ok(other) => Err(format!("unexpected reply: {other:?}")),
        Err(error) => Err(error.to_string()),
    }
}

/// Send every request on one connection and require `ok` for each.
pub(super) fn send_requests(socket: &Path, requests: &[Request]) -> Result<(), String> {
    let mut client =
        AgentClient::connect_with_timeout(socket, UI_TIMEOUT).map_err(|e| e.to_string())?;
    for request in requests {
        let response = client.request(request).map_err(|e| e.to_string())?;
        match response {
            Response::Ok => {}
            Response::Error { code, message } => return Err(format!("{code}: {message}")),
            other => return Err(format!("unexpected reply: {other:?}")),
        }
    }
    Ok(())
}

/// Fetch the agent state and history for one popover open or reload.
pub(super) fn load_all(socket: &Path) -> InitialLoad {
    InitialLoad {
        agent: fetch_state(socket),
        history: load_initial_history(),
    }
}

/// Read the rolling-hour chart, last-24-hour totals and initial app rows.
pub(super) fn load_initial_history() -> InitialHistory {
    let now = now_nanos();
    let offset = utc_offset_secs();
    let path = default_history_path();
    load_history_at(path.as_deref(), now, offset)
}

fn load_history_at(path: Option<&Path>, now_nanos: i64, offset_secs: i32) -> InitialHistory {
    let Some(path) = path else {
        return InitialHistory::unavailable("No history location is configured.");
    };
    if !path.exists() {
        return InitialHistory::unavailable("No history has been recorded yet.");
    }
    let store = match SqliteStore::open(path, Mode::ReadOnly) {
        Ok(store) => store,
        Err(StoreError::NotMigrated) => {
            return InitialHistory::unavailable("No history has been recorded yet.");
        }
        Err(error) => return InitialHistory::unavailable(&error.to_string()),
    };
    let now = ChartNow::fixed(now_nanos, offset_secs);
    let data = match ActivityChart::new(store).load(Range::Hour, &now) {
        Ok(data) => data,
        Err(StoreError::NotMigrated) => {
            return InitialHistory::unavailable("No history has been recorded yet.");
        }
        Err(error) => return InitialHistory::unavailable(&error.to_string()),
    };
    let span = initial_span(data.buckets.len());
    let mut apps = Vec::new();
    let mut day = None;
    let mut note = None;
    match SqliteStore::open(path, Mode::ReadOnly) {
        Ok(store) => {
            if let Some((first, last)) = span
                && let Some((since, until)) = span_bounds(&data, first, last)
            {
                match store.app_usage(since, until) {
                    Ok(usage) => apps = app_rows(&usage, APP_ROW_CAP),
                    Err(error) => note = Some(format!("app usage unavailable: {error}")),
                }
            }
            let since = now_nanos.saturating_sub(DAY_SECS.saturating_mul(NANOS));
            let until = now_nanos.saturating_add(1);
            match store.day_totals(since, until) {
                Ok(totals) => day = Some(totals),
                Err(error) => {
                    if note.is_none() {
                        note = Some(format!("history totals unavailable: {error}"));
                    }
                }
            }
        }
        Err(error) => {
            if note.is_none() {
                note = Some(format!("history stats unavailable: {error}"));
            }
        }
    }
    InitialHistory {
        activity: ActivityVm::Ready(Box::new(data)),
        day,
        apps,
        span,
        note,
    }
}

/// Read per-app rows for one selected nanosecond span.
pub(super) fn load_app_usage(since_nanos: i64, until_nanos: i64) -> Result<Vec<AppRowVm>, String> {
    let path =
        default_history_path().ok_or_else(|| "No history location is configured.".to_owned())?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let store = match SqliteStore::open(&path, Mode::ReadOnly) {
        Ok(store) => store,
        Err(StoreError::NotMigrated) => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    let usage = match store.app_usage(since_nanos, until_nanos) {
        Ok(usage) => usage,
        Err(StoreError::NotMigrated) => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    Ok(app_rows(&usage, APP_ROW_CAP))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_history_states_are_explicit() {
        let missing_path = load_history_at(None, 1, 0);
        assert!(matches!(missing_path.activity, ActivityVm::Unavailable(_)));
        assert_eq!(missing_path.apps.len(), 0);
        assert!(missing_path.span.is_none());
        assert!(missing_path.day.is_none());

        let tmp = tempfile::tempdir().map_err(|e| e.to_string());
        let Ok(tmp) = tmp else {
            return;
        };
        let missing = tmp.path().join("history.sqlite3");
        let no_db = load_history_at(Some(&missing), 1, 0);
        assert!(matches!(no_db.activity, ActivityVm::Unavailable(_)));
        assert_eq!(utc_offset_secs(), 0);
        assert!(now_nanos() > 0);
    }
}
