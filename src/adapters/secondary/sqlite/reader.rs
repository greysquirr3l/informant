//! Keyset-paged reads. SQL text is fixed; every filter value is a bound
//! parameter, and optional clauses are `?n IS NULL OR ...` so no query is
//! ever assembled from input.

use std::net::IpAddr;
use std::str::FromStr;

use rusqlite::{Connection, Row, params};

use super::db;
use super::schema::parse_decided_by;
use crate::application::query_events::{
    Cursor, EventFilter, MAX_PAGE_SIZE, Page, RuleUsage, StoredEvent,
};
use crate::application::record_event::StoreError;
use crate::domain::connection::EventRow;
use crate::domain::search::RowFacts;
use crate::domain::value::{Host, Port, ProcessPath, Protocol, RuleName, Verdict};

/// Upper bound on rule-hit rows returned (one row per distinct rule name;
/// retention also drops stale ones).
const RULE_HITS_LIMIT: i64 = 10_000;

macro_rules! select_events {
    ($extra:expr) => {
        concat!(
            "SELECT e.id, e.ts, e.verdict, e.decided_by, p.path, h.name, e.ip, e.port, \
             e.proto, e.rule_name, e.incoming \
             FROM events e \
             LEFT JOIN processes p ON p.id = e.process_id \
             LEFT JOIN hosts h ON h.id = e.host_id \
             WHERE (?1 IS NULL OR e.ts >= ?1) \
               AND (?2 IS NULL OR e.ts < ?2) \
               AND (?3 IS NULL OR e.verdict = ?3) \
               AND (?4 IS NULL OR instr(lower(p.path), ?4) > 0) \
               AND (?5 IS NULL OR instr(lower(h.name), ?5) > 0) ",
            $extra,
            "ORDER BY e.ts DESC, e.id DESC LIMIT ?8"
        )
    };
}

const FIRST_PAGE: &str = select_events!("");
const NEXT_PAGE: &str = select_events!("AND (e.ts, e.id) < (?6, ?7) ");

fn corrupt<E: std::fmt::Display>(what: &str, e: E) -> StoreError {
    StoreError::Corrupt(format!("{what}: {e}"))
}

fn decode(row: &Row<'_>) -> Result<StoredEvent, StoreError> {
    let id: i64 = row.get(0).map_err(db)?;
    let ts: i64 = row.get(1).map_err(db)?;
    let verdict: String = row.get(2).map_err(db)?;
    let decided_by: String = row.get(3).map_err(db)?;
    let path: Option<String> = row.get(4).map_err(db)?;
    let host: Option<String> = row.get(5).map_err(db)?;
    let ip: String = row.get(6).map_err(db)?;
    let port: i64 = row.get(7).map_err(db)?;
    let proto: String = row.get(8).map_err(db)?;
    let rule: Option<String> = row.get(9).map_err(db)?;
    let incoming: bool = row.get(10).map_err(db)?;

    let process = path
        .as_deref()
        .map(ProcessPath::from_str)
        .transpose()
        .map_err(|e| corrupt("process", e))?;
    let host = host
        .as_deref()
        .map(Host::from_str)
        .transpose()
        .map_err(|e| corrupt("host", e))?;
    let rule = rule
        .as_deref()
        .map(RuleName::from_str)
        .transpose()
        .map_err(|e| corrupt("rule", e))?;
    let row = EventRow {
        process,
        host,
        ip: IpAddr::from_str(&ip).map_err(|e| corrupt("ip", e))?,
        port: Port(u16::try_from(port).map_err(|e| corrupt("port", e))?),
        protocol: Protocol::from_str(&proto).map_err(|e| corrupt("protocol", e))?,
        verdict: Verdict::from_str(&verdict).map_err(|e| corrupt("verdict", e))?,
        timestamp_nanos: ts,
    };
    let decided_by = parse_decided_by(&decided_by)
        .ok_or_else(|| StoreError::Corrupt("unknown decided_by".into()))?;
    Ok(StoredEvent {
        id,
        row,
        facts: RowFacts {
            decided_by,
            incoming,
            country: None,
        },
        rule,
    })
}

/// Fetch one page; `limit` is clamped to `1..=MAX_PAGE_SIZE`.
pub(super) fn page(
    conn: &Connection,
    filter: &EventFilter,
    after: Option<Cursor>,
    limit: u32,
) -> Result<Page, StoreError> {
    let limit = limit.clamp(1, MAX_PAGE_SIZE);
    // One extra row tells us whether another page exists.
    let fetch = i64::from(limit) + 1;
    let process = filter
        .process_contains
        .as_deref()
        .map(str::to_ascii_lowercase);
    let host = filter.host_contains.as_deref().map(str::to_ascii_lowercase);
    let verdict = filter.verdict.map(Verdict::as_str);

    let sql = if after.is_some() {
        NEXT_PAGE
    } else {
        FIRST_PAGE
    };
    let mut stmt = conn.prepare_cached(sql).map_err(db)?;
    let (cur_ts, cur_id) = after.map_or((None, None), |c| (Some(c.ts), Some(c.id)));
    let mut rows = stmt
        .query(params![
            filter.since_nanos,
            filter.until_nanos,
            verdict,
            process,
            host,
            cur_ts,
            cur_id,
            fetch
        ])
        .map_err(db)?;

    let mut out = Vec::with_capacity(usize::try_from(limit).unwrap_or(0) + 1);
    while let Some(row) = rows.next().map_err(db)? {
        out.push(decode(row)?);
    }
    let cap = usize::try_from(limit).unwrap_or(usize::MAX);
    let more = out.len() > cap;
    out.truncate(cap);
    let next = if more {
        out.last().map(|e| Cursor {
            ts: e.row.timestamp_nanos,
            id: e.id,
        })
    } else {
        None
    };
    Ok(Page { rows: out, next })
}

/// Recorded usage per rule: hit count and the time of the most recent hit.
pub(super) fn rule_usage(conn: &Connection) -> Result<Vec<RuleUsage>, StoreError> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT rule_name, count, last_hit FROM rule_hits \
             ORDER BY count DESC, rule_name LIMIT ?1",
        )
        .map_err(db)?;
    let mut rows = stmt.query(params![RULE_HITS_LIMIT]).map_err(db)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(db)? {
        let name: String = row.get(0).map_err(db)?;
        let count: i64 = row.get(1).map_err(db)?;
        let last_hit: i64 = row.get(2).map_err(db)?;
        out.push(RuleUsage {
            name: RuleName::from_str(&name).map_err(|e| corrupt("rule", e))?,
            hits: u64::try_from(count).map_err(|e| corrupt("count", e))?,
            last_hit_nanos: last_hit,
        });
    }
    Ok(out)
}

/// Hit counts, most used first.
pub(super) fn rule_hits(conn: &Connection) -> Result<Vec<(RuleName, u64)>, StoreError> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT rule_name, count FROM rule_hits ORDER BY count DESC, rule_name LIMIT ?1",
        )
        .map_err(db)?;
    let mut rows = stmt.query(params![RULE_HITS_LIMIT]).map_err(db)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(db)? {
        let name: String = row.get(0).map_err(db)?;
        let count: i64 = row.get(1).map_err(db)?;
        out.push((
            RuleName::from_str(&name).map_err(|e| corrupt("rule", e))?,
            u64::try_from(count).map_err(|e| corrupt("count", e))?,
        ));
    }
    Ok(out)
}
