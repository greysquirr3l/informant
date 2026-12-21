//! Applies embedded migrations tracked by `PRAGMA user_version`.

use rusqlite::Connection;

use super::db;
use super::schema::{MIGRATIONS, latest_version};
use crate::application::record_event::StoreError;

/// Current `user_version`.
pub(super) fn current_version(conn: &Connection) -> Result<usize, StoreError> {
    let v: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(db)?;
    usize::try_from(v).map_err(|_| StoreError::Corrupt("negative user_version".into()))
}

/// Bring the database to the latest schema. Running it again is a no-op.
pub(super) fn run(conn: &mut Connection) -> Result<(), StoreError> {
    let from = current_version(conn)?;
    if from > latest_version() {
        return Err(StoreError::Corrupt(
            "database is newer than this build".into(),
        ));
    }
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(from) {
        let tx = conn.transaction().map_err(db)?;
        tx.execute_batch(sql).map_err(db)?;
        // The version is a code-owned integer, not user input.
        tx.pragma_update(
            None,
            "user_version",
            i64::try_from(index + 1).unwrap_or(i64::MAX),
        )
        .map_err(db)?;
        tx.commit().map_err(db)?;
    }
    Ok(())
}
