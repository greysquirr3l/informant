//! Embedded schema migrations and the stored-value encoding.
//!
//! There is deliberately no column for process environments: they are never
//! persisted.

use crate::domain::search::DecidedBy;

/// Ordered migrations. Entry `n` upgrades `user_version` from `n` to `n + 1`.
/// Append only; never edit a shipped entry.
pub(super) const MIGRATIONS: &[&str] = &["
    CREATE TABLE processes (
        id   INTEGER PRIMARY KEY,
        path TEXT NOT NULL UNIQUE
    );
    CREATE TABLE hosts (
        id   INTEGER PRIMARY KEY,
        name TEXT NOT NULL UNIQUE
    );
    CREATE TABLE events (
        id         INTEGER PRIMARY KEY,
        ts         INTEGER NOT NULL,
        verdict    TEXT NOT NULL,
        decided_by TEXT NOT NULL,
        process_id INTEGER REFERENCES processes(id),
        host_id    INTEGER REFERENCES hosts(id),
        ip         TEXT NOT NULL,
        port       INTEGER NOT NULL,
        proto      TEXT NOT NULL,
        uid        INTEGER NOT NULL,
        rule_name  TEXT,
        incoming   INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX events_ts ON events(ts);
    CREATE INDEX events_process ON events(process_id);
    CREATE INDEX events_host ON events(host_id);
    CREATE TABLE rule_hits (
        rule_name TEXT PRIMARY KEY,
        count     INTEGER NOT NULL,
        last_hit  INTEGER NOT NULL
    ) WITHOUT ROWID;
    CREATE TABLE prompts (
        id         INTEGER PRIMARY KEY,
        key        TEXT NOT NULL UNIQUE,
        first_seen INTEGER NOT NULL,
        state      TEXT NOT NULL
    );
    "];

/// Schema version a fully migrated database reports in `user_version`.
pub(super) const fn latest_version() -> usize {
    MIGRATIONS.len()
}

/// Stored text for a decider.
pub(super) const fn decided_by_code(decided_by: DecidedBy) -> &'static str {
    match decided_by {
        DecidedBy::Rule => "rule",
        DecidedBy::User => "user",
        DecidedBy::Silent => "silent",
        DecidedBy::Default => "default",
    }
}

/// Inverse of [`decided_by_code`].
pub(super) fn parse_decided_by(code: &str) -> Option<DecidedBy> {
    Some(match code {
        "rule" => DecidedBy::Rule,
        "user" => DecidedBy::User,
        "silent" => DecidedBy::Silent,
        "default" => DecidedBy::Default,
        _ => return None,
    })
}
