//! Blocking requests, SQLite history and clocks for the monitor window.
//!
//! Everything here runs on GPUI's background executor (never on the
//! foreground thread) and talks to the agent through the same blocking
//! `AgentClient` the other windows use. The window process never starts tokio.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::adapters::secondary::agent_client::AgentClient;
use crate::adapters::secondary::sqlite::{Mode, SqliteStore};
use crate::application::activity_chart::{ActivityChart, ActivityData, ChartNow, Range};
use crate::application::ipc::{Request, Response, RuleDto, SnapshotDto};
use crate::application::query_events::{Cursor, EventFilter, QueryEvents, StoredEvent};
use crate::application::record_event::StoreError;
use crate::domain::rule::Rule;

/// Timeout for one request/reply round trip.
pub(super) const UI_TIMEOUT: Duration = Duration::from_secs(5);
/// Rows fetched per history page (the keyset pager's page size).
pub(super) const HISTORY_PAGE_SIZE: u32 = 500;

/// What one activity chart read produced.
pub(super) enum ActivityOutcome {
    /// Chart data for the requested range and anchor instant.
    Ready(Box<ActivityData>),
    /// No history database exists yet (the agent has not written any events).
    Empty,
    /// The database could not be read.
    Failed(String),
}

/// What one history page read produced.
pub(super) enum HistoryOutcome {
    /// A page of stored events and the cursor for the next (older) page.
    Page {
        /// Stored events, newest first.
        rows: Vec<StoredEvent>,
        /// Cursor for the next page, or `None` on the last page.
        next: Option<Cursor>,
    },
    /// No history database exists yet (the agent has not written any events).
    Empty,
    /// The database could not be read.
    Failed(String),
}

/// The current wall clock in unix nanoseconds, read at the adapter boundary.
pub(super) fn now_nanos() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX)
        })
}

/// The UTC offset used for `since:`/`until:` day boundaries.
///
/// The project has no timezone crate; relative labels need no zone and day
/// tokens use UTC. Documented instead of reading `/etc/localtime`.
pub(super) const fn utc_offset_secs() -> i32 {
    0
}

/// `$XDG_STATE_HOME/informant/history.sqlite3`, else
/// `$HOME/.local/state/informant/history.sqlite3`, or `None` when neither
/// variable names an absolute directory.
pub(super) fn default_history_path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".local").join("state"))
        })?;
    Some(state.join("informant").join("history.sqlite3"))
}

fn request_once(socket: &Path, request: &Request) -> Result<Response, String> {
    let mut client =
        AgentClient::connect_with_timeout(socket, UI_TIMEOUT).map_err(|error| error.to_string())?;
    client.request(request).map_err(|error| error.to_string())
}

/// Ask the agent for the daemon's current mode and liveness.
pub(super) fn fetch_snapshot(socket: &Path) -> Result<SnapshotDto, String> {
    match request_once(socket, &Request::snapshot())? {
        Response::Snapshot(dto) => Ok(dto),
        Response::Error { code, message } => Err(format!("{code}: {message}")),
        other => Err(format!("unexpected reply: {other:?}")),
    }
}

/// Fetch and parse every rule the daemon has loaded.
pub(super) fn fetch_rules(socket: &Path) -> Result<Vec<Rule>, String> {
    match request_once(socket, &Request::list_rules())? {
        Response::Rules(list) => parse_rules(&list.rules),
        Response::Error { code, message } => Err(format!("{code}: {message}")),
        other => Err(format!("unexpected reply: {other:?}")),
    }
}

fn parse_rules(dtos: &[RuleDto]) -> Result<Vec<Rule>, String> {
    let mut rules = Vec::with_capacity(dtos.len());
    for dto in dtos {
        match Rule::try_from(dto) {
            Ok(rule) => rules.push(rule),
            Err(error) => return Err(format!("rule {}: {error}", dto.name)),
        }
    }
    Ok(rules)
}

/// Send one command and require an `ok` reply.
pub(super) fn send_command(socket: &Path, request: &Request) -> Result<(), String> {
    match request_once(socket, request)? {
        Response::Ok => Ok(()),
        Response::Error { code, message } => Err(format!("{code}: {message}")),
        other => Err(format!("unexpected reply: {other:?}")),
    }
}

/// Read one page of history from the read-only SQLite store.
pub(super) fn load_history(path: &Path, after: Option<Cursor>, limit: u32) -> HistoryOutcome {
    if !path.exists() {
        return HistoryOutcome::Empty;
    }
    let store = match SqliteStore::open(path, Mode::ReadOnly) {
        Ok(store) => store,
        Err(error) => return HistoryOutcome::Failed(error.to_string()),
    };
    match QueryEvents::new(store).page(&EventFilter::default(), after, limit) {
        Ok(page) => HistoryOutcome::Page {
            rows: page.rows,
            next: page.next,
        },
        Err(error) => HistoryOutcome::Failed(error.to_string()),
    }
}

/// Read the activity chart window from the read-only store.
pub(super) fn load_activity(
    path: &Path,
    range: Range,
    now_nanos: i64,
    offset_secs: i32,
) -> ActivityOutcome {
    if !path.exists() {
        return ActivityOutcome::Empty;
    }
    let store = match SqliteStore::open(path, Mode::ReadOnly) {
        Ok(store) => store,
        Err(StoreError::NotMigrated) => return ActivityOutcome::Empty,
        Err(error) => return ActivityOutcome::Failed(error.to_string()),
    };
    match ActivityChart::new(store).load(range, &ChartNow::fixed(now_nanos, offset_secs)) {
        Ok(data) => ActivityOutcome::Ready(Box::new(data)),
        Err(StoreError::NotMigrated) => ActivityOutcome::Empty,
        Err(error) => ActivityOutcome::Failed(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::record_event::{EventSink, NewEvent};
    use crate::domain::connection::EventRow;
    use crate::domain::search::DecidedBy;
    use crate::domain::value::{Port, ProcessPath, Protocol, Uid, Verdict};

    type R = Result<(), Box<dyn std::error::Error>>;

    fn sample_event(ts: i64) -> Result<NewEvent, Box<dyn std::error::Error>> {
        Ok(NewEvent {
            row: EventRow {
                process: Some("/usr/bin/curl".parse::<ProcessPath>()?),
                host: Some("example.com".parse()?),
                ip: "93.184.216.34".parse()?,
                port: Port(443),
                protocol: Protocol::Tcp,
                verdict: Verdict::Allow,
                timestamp_nanos: ts,
            },
            decided_by: DecidedBy::Rule,
            rule: None,
            uid: Uid(1000),
            incoming: false,
        })
    }

    #[test]
    fn missing_history_has_no_activity() -> R {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("history.sqlite3");
        assert!(matches!(
            load_activity(&path, Range::Hour, 1_000 * 1_000_000_000, 0),
            ActivityOutcome::Empty
        ));
        Ok(())
    }

    #[test]
    fn activity_reads_totals_from_the_history() -> R {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("history.sqlite3");
        let now = 1_772_971_200_i64;
        {
            let mut store = SqliteStore::open(&path, Mode::ReadWrite)?;
            store.record(sample_event((now - 120) * 1_000_000_000)?)?;
            store.flush()?;
        }
        match load_activity(&path, Range::Hour, now * 1_000_000_000, 0) {
            ActivityOutcome::Ready(data) => {
                assert_eq!(data.buckets.len(), 60);
                assert_eq!(data.totals.connections, 1);
                assert_eq!(data.stats.first().map(|t| t.value), Some(1));
            }
            ActivityOutcome::Empty => return Err("expected activity data, got empty".into()),
            ActivityOutcome::Failed(reason) => return Err(reason.into()),
        }
        Ok(())
    }

    #[test]
    fn missing_history_is_empty_not_an_error() -> R {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("history.sqlite3");
        assert!(matches!(
            load_history(&path, None, 10),
            HistoryOutcome::Empty
        ));
        Ok(())
    }

    #[test]
    fn history_pages_newest_first_with_a_cursor() -> R {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("history.sqlite3");
        {
            let mut store = SqliteStore::open(&path, Mode::ReadWrite)?;
            for ts in 1..=5 {
                store.record(sample_event(ts * 1_000_000_000)?)?;
            }
            store.flush()?;
        }
        let first = load_history(&path, None, 2);
        let HistoryOutcome::Page { rows, next } = first else {
            return Err("expected a page".into());
        };
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows.first().map(|r| r.row.timestamp_nanos),
            Some(5_000_000_000)
        );
        assert_eq!(
            rows.get(1).map(|r| r.row.timestamp_nanos),
            Some(4_000_000_000)
        );
        let cursor = next.ok_or("a next cursor")?;
        let second = load_history(&path, Some(cursor), 2);
        match second {
            HistoryOutcome::Page { rows, next } => {
                assert_eq!(rows.len(), 2);
                assert_eq!(
                    rows.first().map(|r| r.row.timestamp_nanos),
                    Some(3_000_000_000)
                );
                let last = load_history(&path, next, 2);
                match last {
                    HistoryOutcome::Page { rows, next } => {
                        assert_eq!(rows.len(), 1);
                        assert!(next.is_none());
                    }
                    _ => return Err("expected the final page".into()),
                }
            }
            _ => return Err("expected a second page".into()),
        }
        Ok(())
    }

    #[test]
    fn history_path_prefers_state_home() {
        assert_eq!(utc_offset_secs(), 0);
        assert!(now_nanos() > 0);
        let path = default_history_path();
        assert!(
            path.as_ref()
                .is_none_or(|p| p.ends_with("informant/history.sqlite3")),
            "{path:?}"
        );
    }
}
