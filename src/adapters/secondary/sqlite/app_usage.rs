//! Per-app activity and 24-hour totals for the Control Center popover.
//!
//! Fixed SQL; the window bounds are bound parameters. Rows are grouped by the
//! interned process path, so the result is bounded by the query's LIMIT.

use rusqlite::{Connection, params};

use super::SqliteStore;
use super::db;
use crate::application::control_center::{AppUsage, DayTotals};
use crate::application::record_event::StoreError;

/// Most distinct process rows returned for one span.
const APP_ROWS_LIMIT: i64 = 64;

const APP_USAGE_SQL: &str = "SELECT COALESCE(p.path, ''), COUNT(*),      COALESCE(SUM(CASE WHEN e.verdict IN ('deny', 'reject') THEN 1 ELSE 0 END), 0)      FROM events e LEFT JOIN processes p ON p.id = e.process_id      WHERE e.ts >= ?1 AND e.ts < ?2      GROUP BY COALESCE(p.path, '')      ORDER BY COUNT(*) DESC, COALESCE(p.path, '') ASC      LIMIT ?3";

const DAY_TOTALS_SQL: &str = "SELECT COUNT(*),      COALESCE(SUM(CASE WHEN verdict IN ('deny', 'reject') THEN 1 ELSE 0 END), 0),      COALESCE(SUM(CASE WHEN rule_name IS NOT NULL AND rule_name <> '' THEN 1 ELSE 0 END), 0)      FROM events WHERE ts >= ?1 AND ts < ?2";

fn to_u64(value: i64) -> u64 {
    u64::try_from(value.max(0)).unwrap_or(0)
}

pub(super) fn app_usage(
    conn: &Connection,
    since_nanos: i64,
    until_nanos: i64,
) -> Result<Vec<AppUsage>, StoreError> {
    let mut stmt = conn.prepare_cached(APP_USAGE_SQL).map_err(db)?;
    let mut rows = stmt
        .query(params![since_nanos, until_nanos, APP_ROWS_LIMIT])
        .map_err(db)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(db)? {
        let process: String = row.get(0).map_err(db)?;
        let connections: i64 = row.get(1).map_err(db)?;
        let denied: i64 = row.get(2).map_err(db)?;
        out.push(AppUsage {
            process,
            connections: to_u64(connections),
            denied: to_u64(denied),
        });
    }
    Ok(out)
}

pub(super) fn day_totals(
    conn: &Connection,
    since_nanos: i64,
    until_nanos: i64,
) -> Result<DayTotals, StoreError> {
    let mut stmt = conn.prepare_cached(DAY_TOTALS_SQL).map_err(db)?;
    let mut rows = stmt.query(params![since_nanos, until_nanos]).map_err(db)?;
    let Some(row) = rows.next().map_err(db)? else {
        return Ok(DayTotals::default());
    };
    let connections: i64 = row.get(0).map_err(db)?;
    let denied: i64 = row.get(1).map_err(db)?;
    let rule_hits: i64 = row.get(2).map_err(db)?;
    Ok(DayTotals {
        connections: to_u64(connections),
        denied: to_u64(denied),
        rule_hits: to_u64(rule_hits),
    })
}

impl SqliteStore {
    /// Per-app connection counts in `[since_nanos, until_nanos)`, most used first.
    ///
    /// # Errors
    /// Fails when the store cannot be read.
    pub fn app_usage(
        &self,
        since_nanos: i64,
        until_nanos: i64,
    ) -> Result<Vec<AppUsage>, StoreError> {
        app_usage(&self.conn, since_nanos, until_nanos)
    }

    /// Connection, denied and rule-hit totals in `[since_nanos, until_nanos)`.
    ///
    /// # Errors
    /// Fails when the store cannot be read.
    pub fn day_totals(&self, since_nanos: i64, until_nanos: i64) -> Result<DayTotals, StoreError> {
        day_totals(&self.conn, since_nanos, until_nanos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::secondary::sqlite::Mode;
    use crate::application::record_event::{EventSink, NewEvent};
    use crate::domain::connection::EventRow;
    use crate::domain::search::DecidedBy;
    use crate::domain::value::{Port, ProcessPath, Protocol, RuleName, Uid, Verdict};

    type R = Result<(), Box<dyn std::error::Error>>;

    const NANOS: i64 = 1_000_000_000;
    const NOON: i64 = 1_772_971_200;

    fn event(
        process: &str,
        at_secs: i64,
        verdict: Verdict,
        rule: Option<&str>,
    ) -> Result<NewEvent, Box<dyn std::error::Error>> {
        Ok(NewEvent {
            row: EventRow {
                process: Some(process.parse::<ProcessPath>()?),
                host: Some("example.com".parse()?),
                ip: "93.184.216.34".parse()?,
                port: Port(443),
                protocol: Protocol::Tcp,
                verdict,
                timestamp_nanos: at_secs.saturating_mul(NANOS),
            },
            decided_by: DecidedBy::Rule,
            rule: rule.map(str::parse::<RuleName>).transpose()?,
            uid: Uid(1000),
            incoming: false,
        })
    }

    #[test]
    fn app_usage_groups_sorts_and_counts_denied() -> R {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("history.sqlite3");
        {
            let mut store = SqliteStore::open(&path, Mode::ReadWrite)?;
            store.record(event("/usr/bin/curl", NOON - 10, Verdict::Allow, None)?)?;
            store.record(event("/usr/bin/curl", NOON - 5, Verdict::Deny, None)?)?;
            store.record(event(
                "/usr/bin/firefox",
                NOON - 20,
                Verdict::Allow,
                Some("allow-firefox"),
            )?)?;
            store.record(event("/usr/bin/firefox", NOON - 15, Verdict::Allow, None)?)?;
            store.record(event("/usr/bin/firefox", NOON - 12, Verdict::Reject, None)?)?;
            store.record(event("/usr/bin/old", NOON - 200, Verdict::Allow, None)?)?;
            store.flush()?;
        }
        let store = SqliteStore::open(&path, Mode::ReadOnly)?;
        let since = (NOON - 60) * NANOS;
        let until = NOON * NANOS;
        let usage = store.app_usage(since, until)?;
        assert_eq!(usage.len(), 2);
        assert_eq!(
            usage.first(),
            Some(&AppUsage {
                process: "/usr/bin/firefox".to_owned(),
                connections: 3,
                denied: 1,
            })
        );
        assert_eq!(
            usage.get(1),
            Some(&AppUsage {
                process: "/usr/bin/curl".to_owned(),
                connections: 2,
                denied: 1,
            })
        );
        let day = store.day_totals(since, until)?;
        assert_eq!(day.connections, 5);
        assert_eq!(day.denied, 2);
        assert_eq!(day.rule_hits, 1);
        Ok(())
    }

    #[test]
    fn empty_span_has_no_rows_and_zero_totals() -> R {
        let store = SqliteStore::open_in_memory()?;
        assert_eq!(store.app_usage(0, 10)?.len(), 0);
        assert_eq!(store.day_totals(0, 10)?, DayTotals::default());
        Ok(())
    }
}
