//! Shared agent state helpers: the bounded list of recently denied
//! connections (tray "Recently denied") and conversions to IPC DTOs.

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::application::ipc::EventDto;
use crate::application::record_event::NewEvent;
use crate::application::tray_menu::{DeniedItem, RECENTLY_DENIED_CAP};
use crate::domain::connection::{Connection, EventRow};
use crate::domain::value::{Pid, Port, Uid};

/// Lock a standard mutex, recovering the value from a poisoned lock (no code
/// holds one across a panic point, so the guarded data stays consistent).
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Clone)]
struct DeniedEntry {
    id: u64,
    connection: Connection,
}

/// The last few denied connections, for the tray menu. Bounded to
/// `RECENTLY_DENIED_CAP`; the oldest entry leaves when a newer one arrives.
#[derive(Debug)]
pub(crate) struct RecentDenied {
    entries: Mutex<VecDeque<DeniedEntry>>,
    next_id: AtomicU64,
}

fn app_name(conn: &Connection) -> &str {
    conn.process_path
        .as_ref()
        .map_or("unknown process", |path| {
            let text = path.as_str();
            text.rsplit('/')
                .next()
                .filter(|name| !name.is_empty())
                .unwrap_or(text)
        })
}

fn denied_label(conn: &Connection) -> String {
    let host = conn
        .dst_host
        .as_ref()
        .map_or_else(|| conn.dst_ip.to_string(), |host| host.as_str().to_owned());
    format!("{} -> {}:{}", app_name(conn), host, conn.dst_port.0)
}

impl RecentDenied {
    /// An empty list.
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            entries: Mutex::new(VecDeque::new()),
            next_id: AtomicU64::new(1),
        })
    }

    /// Remember a denied connection. Process detail is stripped so the list
    /// never keeps arguments or environments beyond the decision.
    pub(crate) fn push(&self, conn: &Connection) {
        let mut stripped = conn.clone();
        stripped.detail = None;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut entries = lock(&self.entries);
        if entries.len() >= RECENTLY_DENIED_CAP {
            entries.pop_front();
        }
        entries.push_back(DeniedEntry {
            id,
            connection: stripped,
        });
    }

    /// Newest first, capped at `RECENTLY_DENIED_CAP`.
    pub(crate) fn snapshot(&self) -> Vec<DeniedItem> {
        lock(&self.entries)
            .iter()
            .rev()
            .map(|entry| DeniedItem {
                id: entry.id,
                label: denied_label(&entry.connection),
            })
            .collect()
    }

    /// The connection behind a tray entry, if it is still in the list.
    pub(crate) fn connection(&self, id: u64) -> Option<Connection> {
        lock(&self.entries)
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.connection.clone())
    }

    /// Forget the entry `id` after it was allowed, so it does not reappear
    /// the next time Recently Denied is read.
    pub(crate) fn remove(&self, id: u64) {
        lock(&self.entries).retain(|entry| entry.id != id);
    }
}

/// Rebuild the connection facts a rule needs from a compact event row.
pub(crate) fn connection_from_row(row: &EventRow, uid: Uid) -> Connection {
    Connection {
        protocol: row.protocol,
        src_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        src_port: Port(0),
        dst_ip: row.ip,
        dst_host: row.host.clone(),
        dst_port: row.port,
        uid,
        pid: Pid(0),
        process_path: row.process.clone(),
        detail: None,
    }
}

/// One event as the live IPC feed sees it.
pub(crate) fn event_dto(event: &NewEvent) -> EventDto {
    EventDto {
        time_nanos: event.row.timestamp_nanos,
        process: event
            .row
            .process
            .as_ref()
            .map_or_else(String::new, |path| path.as_str().to_owned()),
        destination: event
            .row
            .host
            .as_ref()
            .map_or_else(|| event.row.ip.to_string(), |host| host.as_str().to_owned()),
        port: event.row.port.0,
        protocol: event.row.protocol.as_str().to_owned(),
        verdict: event.row.verdict.as_str().to_owned(),
        rule: event.rule.as_ref().map(|name| name.as_str().to_owned()),
    }
}
