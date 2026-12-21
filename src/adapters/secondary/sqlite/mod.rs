//! `SQLite` event history: capped, WAL, interned process and host names.
//!
//! Synchronous on purpose; the agent calls it through `spawn_blocking` and
//! the windows from `background_spawn`. Memory: the only growing collection
//! is the pending-event buffer (at most [`writer::BATCH_CAP`] entries, emptied
//! on every flush); statement caching is rusqlite's own LRU (default 16).
//! The agent owns the 250 ms flush timer and the periodic [`SqliteStore::prune`].

mod activity;
mod migrate;
mod reader;
mod retention;
mod schema;
#[cfg(test)]
mod tests;
mod writer;

use std::fs::{DirBuilder, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

pub use retention::{DEFAULT_MAX_AGE_NANOS, DEFAULT_MAX_ROWS, PruneStats};

use crate::application::query_events::{Cursor, EventFilter, EventQuery, Page};
use crate::application::record_event::{EventSink, NewEvent, StoreError};
use crate::domain::value::RuleName;

/// Map a driver error to the application error (message only).
#[expect(
    clippy::needless_pass_by_value,
    reason = "used as a `map_err` function pointer, which passes by value"
)]
fn db(e: rusqlite::Error) -> StoreError {
    StoreError::Sqlite(e.to_string())
}

/// How a store is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The agent: creates, migrates and writes.
    ReadWrite,
    /// A window: never migrates, never writes.
    ReadOnly,
}

/// The `SQLite` store; implements both history ports.
#[derive(Debug)]
pub struct SqliteStore {
    conn: Connection,
    pending: Vec<NewEvent>,
    mode: Mode,
}

impl SqliteStore {
    /// Open (and for `ReadWrite`, create and migrate) the database at `path`.
    /// The directory is created `0700` and the file `0600`.
    ///
    /// # Errors
    /// Fails on I/O or database errors, or when a `ReadOnly` open finds a
    /// missing or outdated schema.
    pub fn open(path: &Path, mode: Mode) -> Result<Self, StoreError> {
        let conn = match mode {
            Mode::ReadWrite => {
                if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                    DirBuilder::new()
                        .recursive(true)
                        .mode(0o700)
                        .create(dir)
                        .map_err(|e| StoreError::Io(e.to_string()))?;
                }
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .mode(0o600)
                    .open(path)
                    .map_err(|e| StoreError::Io(e.to_string()))?;
                Connection::open(path).map_err(db)?
            }
            Mode::ReadOnly => Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(db)?,
        };
        Self::configure(conn, mode, true)
    }

    /// A private in-memory read-write store, for tests.
    ///
    /// # Errors
    /// Fails when the database cannot be created.
    pub fn open_in_memory() -> Result<Self, StoreError> {
        Self::configure(
            Connection::open_in_memory().map_err(db)?,
            Mode::ReadWrite,
            false,
        )
    }

    fn configure(mut conn: Connection, mode: Mode, on_disk: bool) -> Result<Self, StoreError> {
        conn.busy_timeout(Duration::from_millis(2000)).map_err(db)?;
        conn.pragma_update(None, "foreign_keys", true).map_err(db)?;
        // 2 MB page cache, no memory-mapped I/O, and temp tables in memory so
        // no history fragments land in /tmp (our queries are index-ordered,
        // so temp use stays tiny).
        conn.pragma_update(None, "cache_size", -2000).map_err(db)?;
        conn.pragma_update(None, "mmap_size", 0).map_err(db)?;
        conn.pragma_update(None, "temp_store", "MEMORY")
            .map_err(db)?;
        match mode {
            Mode::ReadWrite => {
                if on_disk {
                    // WAL persists in the file; the result row is the new mode.
                    conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))
                        .map_err(db)?;
                }
                conn.pragma_update(None, "synchronous", "NORMAL")
                    .map_err(db)?;
                migrate::run(&mut conn)?;
            }
            Mode::ReadOnly => {
                if migrate::current_version(&conn)? < schema::latest_version() {
                    return Err(StoreError::NotMigrated);
                }
            }
        }
        Ok(Self {
            conn,
            pending: Vec::new(),
            mode,
        })
    }

    /// Delete old and surplus events in bounded batches, drop orphaned
    /// interned rows and stale rule hits. Flushes queued events first.
    ///
    /// # Errors
    /// Fails on a read-only store or a database error.
    pub fn prune(
        &mut self,
        max_rows: u64,
        max_age_nanos: i64,
        now_nanos: i64,
    ) -> Result<PruneStats, StoreError> {
        self.require_write()?;
        self.flush()?;
        retention::prune(
            &self.conn,
            max_rows,
            max_age_nanos,
            now_nanos,
            retention::DELETE_BATCH,
        )
    }

    /// Truncate the WAL file (call after a large prune).
    ///
    /// # Errors
    /// Fails on a read-only store or a database error.
    pub fn wal_checkpoint_truncate(&self) -> Result<(), StoreError> {
        self.require_write()?;
        retention::wal_checkpoint_truncate(&self.conn)
    }

    const fn require_write(&self) -> Result<(), StoreError> {
        match self.mode {
            Mode::ReadWrite => Ok(()),
            Mode::ReadOnly => Err(StoreError::ReadOnly),
        }
    }
}

impl EventSink for SqliteStore {
    fn record(&mut self, event: NewEvent) -> Result<(), StoreError> {
        self.require_write()?;
        self.pending.push(event);
        if self.pending.len() < writer::BATCH_CAP {
            return Ok(());
        }
        let result = writer::flush(&mut self.conn, &mut self.pending);
        if result.is_err() {
            // Keep the buffer bounded when the database is unwritable.
            self.pending.remove(0);
        }
        result
    }

    fn flush(&mut self) -> Result<(), StoreError> {
        self.require_write()?;
        writer::flush(&mut self.conn, &mut self.pending)
    }
}

impl EventQuery for SqliteStore {
    fn page(
        &self,
        filter: &EventFilter,
        after: Option<Cursor>,
        limit: u32,
    ) -> Result<Page, StoreError> {
        reader::page(&self.conn, filter, after, limit)
    }

    fn rule_hits(&self) -> Result<Vec<(RuleName, u64)>, StoreError> {
        reader::rule_hits(&self.conn)
    }
}
