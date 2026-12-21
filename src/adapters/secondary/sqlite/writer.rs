//! Batched event inserts: one transaction per flush.

use rusqlite::{Connection, TransactionBehavior, params};

use super::db;
use super::schema::decided_by_code;
use crate::application::record_event::{NewEvent, StoreError};
use crate::domain::value::RuleName;

/// Most events held before `record` forces a flush. The buffer is a `Vec`
/// that is cleared after each successful flush; when a forced flush fails the
/// oldest queued event is dropped, so memory stays bounded.
pub(super) const BATCH_CAP: usize = 500;

const INTERN_PROCESS: &str = "INSERT INTO processes(path) VALUES (?1) \
     ON CONFLICT(path) DO UPDATE SET path = excluded.path RETURNING id";
const INTERN_HOST: &str = "INSERT INTO hosts(name) VALUES (?1) \
     ON CONFLICT(name) DO UPDATE SET name = excluded.name RETURNING id";
const INSERT_EVENT: &str = "INSERT INTO events \
     (ts, verdict, decided_by, process_id, host_id, ip, port, proto, uid, rule_name, incoming) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)";
const BUMP_RULE_HIT: &str = "INSERT INTO rule_hits(rule_name, count, last_hit) VALUES (?1, 1, ?2) \
     ON CONFLICT(rule_name) DO UPDATE SET count = count + 1, last_hit = max(last_hit, excluded.last_hit)";

/// Write `pending` in one transaction, including rule-hit upserts, then clear
/// it. On error nothing is committed and `pending` is left intact, so a retry
/// cannot double count.
pub(super) fn flush(conn: &mut Connection, pending: &mut Vec<NewEvent>) -> Result<(), StoreError> {
    if pending.is_empty() {
        return Ok(());
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db)?;
    {
        let mut intern_process = tx.prepare_cached(INTERN_PROCESS).map_err(db)?;
        let mut intern_host = tx.prepare_cached(INTERN_HOST).map_err(db)?;
        let mut insert = tx.prepare_cached(INSERT_EVENT).map_err(db)?;
        let mut bump = tx.prepare_cached(BUMP_RULE_HIT).map_err(db)?;
        for event in pending.iter() {
            let process_id: Option<i64> = match &event.row.process {
                Some(p) => Some(
                    intern_process
                        .query_row(params![p.as_str()], |r| r.get(0))
                        .map_err(db)?,
                ),
                None => None,
            };
            let host_id: Option<i64> = match &event.row.host {
                Some(h) => Some(
                    intern_host
                        .query_row(params![h.as_str()], |r| r.get(0))
                        .map_err(db)?,
                ),
                None => None,
            };
            let rule = event.rule.as_ref().map(RuleName::as_str);
            insert
                .execute(params![
                    event.row.timestamp_nanos,
                    event.row.verdict.as_str(),
                    decided_by_code(event.decided_by),
                    process_id,
                    host_id,
                    event.row.ip.to_string(),
                    i64::from(event.row.port.0),
                    event.row.protocol.as_str(),
                    i64::from(event.uid.0),
                    rule,
                    event.incoming,
                ])
                .map_err(db)?;
            if let Some(name) = rule {
                bump.execute(params![name, event.row.timestamp_nanos])
                    .map_err(db)?;
            }
        }
    }
    tx.commit().map_err(db)?;
    pending.clear();
    Ok(())
}
