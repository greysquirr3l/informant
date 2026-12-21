//! Bounded-batch pruning of the history.

use rusqlite::{Connection, params};

use super::db;
use crate::application::record_event::StoreError;

/// Default row cap.
pub const DEFAULT_MAX_ROWS: u64 = 500_000;
/// Default age cap: 30 days in nanoseconds.
pub const DEFAULT_MAX_AGE_NANOS: i64 = 30 * 86_400 * 1_000_000_000;
/// Rows removed per DELETE statement, so no statement holds the write lock
/// for long.
pub(super) const DELETE_BATCH: u32 = 5_000;

/// What one prune run removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneStats {
    /// Event rows deleted (age plus row cap).
    pub events: u64,
    /// Interned process paths no event refers to any more.
    pub processes: u64,
    /// Interned host names no event refers to any more.
    pub hosts: u64,
    /// Rule-hit rows whose last hit is older than the age cap.
    pub rule_hits: u64,
}

fn run_batches(
    conn: &Connection,
    sql: &str,
    args: &[&dyn rusqlite::ToSql],
) -> Result<u64, StoreError> {
    let mut stmt = conn.prepare_cached(sql).map_err(db)?;
    let mut total = 0_u64;
    loop {
        let n = stmt.execute(args).map_err(db)?;
        total += n as u64;
        if n == 0 {
            return Ok(total);
        }
    }
}

/// Delete the oldest events until both caps hold, then drop orphans.
pub(super) fn prune(
    conn: &Connection,
    max_rows: u64,
    max_age_nanos: i64,
    now_nanos: i64,
    batch: u32,
) -> Result<PruneStats, StoreError> {
    let cutoff = now_nanos.saturating_sub(max_age_nanos);
    let mut stats = PruneStats::default();

    stats.events += run_batches(
        conn,
        "DELETE FROM events WHERE id IN \
         (SELECT id FROM events WHERE ts < ?1 ORDER BY ts LIMIT ?2)",
        &[&cutoff, &batch],
    )?;

    let count: i64 = conn
        .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
        .map_err(db)?;
    let mut excess = u64::try_from(count)
        .map_err(|e| StoreError::Corrupt(e.to_string()))?
        .saturating_sub(max_rows);
    let mut by_cap = conn
        .prepare_cached(
            "DELETE FROM events WHERE id IN \
             (SELECT id FROM events ORDER BY ts, id LIMIT ?1)",
        )
        .map_err(db)?;
    while excess > 0 {
        let take = u32::try_from(excess).unwrap_or(u32::MAX).min(batch);
        let n = by_cap.execute(params![take]).map_err(db)? as u64;
        if n == 0 {
            break;
        }
        stats.events += n;
        excess = excess.saturating_sub(n);
    }
    drop(by_cap);

    stats.processes = run_batches(
        conn,
        "DELETE FROM processes WHERE id IN (SELECT p.id FROM processes p \
         WHERE NOT EXISTS (SELECT 1 FROM events e WHERE e.process_id = p.id) LIMIT ?1)",
        &[&batch],
    )?;
    stats.hosts = run_batches(
        conn,
        "DELETE FROM hosts WHERE id IN (SELECT h.id FROM hosts h \
         WHERE NOT EXISTS (SELECT 1 FROM events e WHERE e.host_id = h.id) LIMIT ?1)",
        &[&batch],
    )?;
    stats.rule_hits = run_batches(
        conn,
        "DELETE FROM rule_hits WHERE rule_name IN \
         (SELECT rule_name FROM rule_hits WHERE last_hit < ?1 LIMIT ?2)",
        &[&cutoff, &batch],
    )?;
    Ok(stats)
}

/// Fold the WAL back into the main file and truncate it.
pub(super) fn wal_checkpoint_truncate(conn: &Connection) -> Result<(), StoreError> {
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .map_err(db)
}
