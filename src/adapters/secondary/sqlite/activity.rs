//! Activity chart aggregates over the history database.
//!
//! Fixed SQL; every window bound and the sample step are bound parameters.
//! Samples are grouped by the step offset from the window start, so local day
//! boundaries stay on sample boundaries when the chart folds them.

use rusqlite::{Connection, params};

use super::SqliteStore;
use super::db;
use crate::application::activity_chart::{ActivityHistory, ChartEvent, WindowTotals};
use crate::application::record_event::StoreError;

const SAMPLES_SQL: &str = "SELECT (ts - ?1) / ?3 AS grp,      SUM(CASE WHEN decided_by = 'silent' THEN 1 ELSE 0 END),      SUM(CASE WHEN decided_by <> 'silent' AND verdict IN ('deny', 'reject') THEN 1 ELSE 0 END),      SUM(CASE WHEN decided_by <> 'silent' AND verdict = 'allow' THEN 1 ELSE 0 END)      FROM events WHERE ts >= ?1 AND ts < ?2 GROUP BY grp ORDER BY grp";

const TOTALS_SQL: &str = "SELECT COUNT(*),      COALESCE(SUM(CASE WHEN verdict IN ('deny', 'reject') THEN 1 ELSE 0 END), 0),      COALESCE(SUM(CASE WHEN port = 53 THEN 1 ELSE 0 END), 0),      COALESCE(SUM(CASE WHEN rule_name IS NOT NULL AND rule_name <> '' THEN 1 ELSE 0 END), 0)      FROM events WHERE ts >= ?1 AND ts < ?2";

fn to_u64(value: i64) -> u64 {
    u64::try_from(value.max(0)).unwrap_or(0)
}

fn samples(
    conn: &Connection,
    since_nanos: i64,
    until_nanos: i64,
    step_nanos: i64,
) -> Result<Vec<ChartEvent>, StoreError> {
    let step = step_nanos.max(1);
    let mut stmt = conn.prepare_cached(SAMPLES_SQL).map_err(db)?;
    let mut rows = stmt
        .query(params![since_nanos, until_nanos, step])
        .map_err(db)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(db)? {
        let group: i64 = row.get(0).map_err(db)?;
        let silent: i64 = row.get(1).map_err(db)?;
        let denied: i64 = row.get(2).map_err(db)?;
        let allowed: i64 = row.get(3).map_err(db)?;
        out.push(ChartEvent {
            at_nanos: since_nanos.saturating_add(group.saturating_mul(step)),
            allowed: to_u64(allowed),
            denied: to_u64(denied),
            silent: to_u64(silent),
        });
    }
    Ok(out)
}

fn totals(
    conn: &Connection,
    since_nanos: i64,
    until_nanos: i64,
) -> Result<WindowTotals, StoreError> {
    let mut stmt = conn.prepare_cached(TOTALS_SQL).map_err(db)?;
    let mut rows = stmt.query(params![since_nanos, until_nanos]).map_err(db)?;
    let Some(row) = rows.next().map_err(db)? else {
        return Ok(WindowTotals::default());
    };
    let connections: i64 = row.get(0).map_err(db)?;
    let denied: i64 = row.get(1).map_err(db)?;
    let dns: i64 = row.get(2).map_err(db)?;
    let rule_hits: i64 = row.get(3).map_err(db)?;
    Ok(WindowTotals {
        connections: to_u64(connections),
        denied: to_u64(denied),
        dns: to_u64(dns),
        rule_hits: to_u64(rule_hits),
    })
}

impl ActivityHistory for SqliteStore {
    fn samples(
        &self,
        since_nanos: i64,
        until_nanos: i64,
        step_nanos: i64,
    ) -> Result<Vec<ChartEvent>, StoreError> {
        samples(&self.conn, since_nanos, until_nanos, step_nanos)
    }

    fn totals(&self, since_nanos: i64, until_nanos: i64) -> Result<WindowTotals, StoreError> {
        totals(&self.conn, since_nanos, until_nanos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::secondary::sqlite::Mode;
    use crate::application::activity_chart::{ActivityChart, ChartNow, Range};
    use crate::application::record_event::{EventSink, NewEvent};
    use crate::domain::connection::EventRow;
    use crate::domain::search::DecidedBy;
    use crate::domain::value::{Port, ProcessPath, Protocol, RuleName, Uid, Verdict};

    type R = Result<(), Box<dyn std::error::Error>>;

    const NANOS: i64 = 1_000_000_000;
    const NOON: i64 = 1_772_971_200;

    fn sample(
        at_secs: i64,
        verdict: Verdict,
        decided_by: DecidedBy,
        port: u16,
        rule: Option<&str>,
    ) -> Result<NewEvent, Box<dyn std::error::Error>> {
        let rule = rule.map(str::parse::<RuleName>).transpose()?;
        Ok(NewEvent {
            row: EventRow {
                process: Some("/usr/bin/curl".parse::<ProcessPath>()?),
                host: Some("example.com".parse()?),
                ip: "93.184.216.34".parse()?,
                port: Port(port),
                protocol: Protocol::Tcp,
                verdict,
                timestamp_nanos: at_secs.saturating_mul(NANOS),
            },
            decided_by,
            rule,
            uid: Uid(1000),
            incoming: false,
        })
    }

    fn seeded() -> Result<SqliteStore, Box<dyn std::error::Error>> {
        let mut store = SqliteStore::open_in_memory()?;
        let mintue = 60;
        store.record(sample(
            NOON - 30 * mintue,
            Verdict::Allow,
            DecidedBy::Rule,
            443,
            Some("allow-curl"),
        )?)?;
        store.record(sample(
            NOON - 15 * mintue,
            Verdict::Deny,
            DecidedBy::Silent,
            53,
            None,
        )?)?;
        store.record(sample(
            NOON - 10 * mintue,
            Verdict::Reject,
            DecidedBy::Rule,
            53,
            Some("block-dns"),
        )?)?;
        store.record(sample(
            NOON - 2 * 3_600,
            Verdict::Allow,
            DecidedBy::Default,
            443,
            None,
        )?)?;
        store.flush()?;
        Ok(store)
    }

    #[test]
    fn hourly_window_folds_buckets_and_totals() -> R {
        let store = seeded()?;
        let now = ChartNow::fixed(NOON * NANOS, 0);
        let chart = ActivityChart::new(store).load(Range::Hour, &now)?;
        assert_eq!(chart.buckets.len(), 60);
        let allowed_bucket = chart.buckets.get(29).ok_or("allow bucket")?;
        assert_eq!(allowed_bucket.allowed, 1);
        assert_eq!(allowed_bucket.label, "11:30");
        let silent_bucket = chart.buckets.get(44).ok_or("silent bucket")?;
        assert_eq!(silent_bucket.silent, 1);
        assert_eq!((silent_bucket.allowed, silent_bucket.denied), (0, 0));
        let denied_bucket = chart.buckets.get(49).ok_or("deny bucket")?;
        assert_eq!(denied_bucket.denied, 1);
        assert_eq!(chart.max_total, 1);
        assert_eq!(chart.totals.connections, 3);
        assert_eq!(chart.totals.denied, 2);
        assert_eq!(chart.totals.dns, 2);
        assert_eq!(chart.totals.rule_hits, 2);
        assert_eq!(
            chart.stats.first().map(|t| t.value_label.as_str()),
            Some("3")
        );
        Ok(())
    }

    #[test]
    fn daily_window_uses_hour_samples() -> R {
        let store = seeded()?;
        let now = ChartNow::fixed(NOON * NANOS, 0);
        let chart = ActivityChart::new(store).load(Range::Day, &now)?;
        assert_eq!(chart.buckets.len(), 24);
        let eleven = chart.buckets.get(22).ok_or("11:00 bucket")?;
        assert_eq!(eleven.label, "11:00");
        assert_eq!((eleven.allowed, eleven.denied, eleven.silent), (1, 1, 1));
        let ten = chart.buckets.get(21).ok_or("10:00 bucket")?;
        assert_eq!(ten.allowed, 1);
        assert_eq!(chart.max_total, 3);
        assert_eq!(chart.totals.connections, 4);
        Ok(())
    }

    #[test]
    fn empty_history_loads_zero_buckets() -> R {
        let store = SqliteStore::open_in_memory()?;
        let now = ChartNow::fixed(NOON * NANOS, 0);
        let chart = ActivityChart::new(store).load(Range::Week, &now)?;
        assert_eq!(chart.buckets.len(), 7);
        assert!(chart.buckets.iter().all(|bucket| bucket.total() == 0));
        assert_eq!(chart.totals.connections, 0);
        assert_eq!(chart.totals.denied, 0);
        assert_eq!(chart.totals.dns, 0);
        assert_eq!(chart.totals.rule_hits, 0);
        Ok(())
    }

    #[test]
    fn read_only_store_serves_activity() -> R {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("history.sqlite3");
        {
            let mut store = SqliteStore::open(&path, Mode::ReadWrite)?;
            store.record(sample(
                NOON - 120,
                Verdict::Allow,
                DecidedBy::Rule,
                443,
                Some("r"),
            )?)?;
            store.flush()?;
        }
        let store = SqliteStore::open(&path, Mode::ReadOnly)?;
        let now = ChartNow::fixed(NOON * NANOS, 0);
        let chart = ActivityChart::new(store).load(Range::Hour, &now)?;
        assert_eq!(chart.totals.connections, 1);
        assert_eq!(chart.totals.rule_hits, 1);
        assert_eq!(chart.buckets.get(57).map(|b| b.allowed), Some(1));
        Ok(())
    }
}
