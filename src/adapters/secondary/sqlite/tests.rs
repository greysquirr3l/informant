//! Behaviour tests for the `SQLite` history store.

use std::collections::HashSet;
use std::error::Error;
use std::net::{IpAddr, Ipv4Addr};
use std::os::unix::fs::PermissionsExt;
use std::str::FromStr;

use super::{Mode, SqliteStore, migrate, retention, schema};
use crate::application::query_events::{EventFilter, EventQuery};
use crate::application::record_event::{EventSink, NewEvent, StoreError};
use crate::domain::connection::EventRow;
use crate::domain::search::DecidedBy;
use crate::domain::value::{Host, Port, ProcessPath, Protocol, RuleName, Uid, Verdict};

type TestResult = Result<(), Box<dyn Error>>;

fn event(
    ts: i64,
    process: &str,
    host: &str,
    rule: Option<&str>,
) -> Result<NewEvent, Box<dyn Error>> {
    Ok(NewEvent {
        row: EventRow {
            process: Some(ProcessPath::from_str(process)?),
            host: Some(Host::from_str(host)?),
            ip: IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
            port: Port(443),
            protocol: Protocol::Tcp,
            verdict: Verdict::Allow,
            timestamp_nanos: ts,
        },
        decided_by: DecidedBy::Rule,
        rule: rule.map(RuleName::from_str).transpose()?,
        uid: Uid(1000),
        incoming: false,
    })
}

fn count(store: &SqliteStore, table: &str) -> Result<i64, Box<dyn Error>> {
    // Table names here are test literals, never input.
    Ok(store
        .conn
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?)
}

fn fill(store: &mut SqliteStore, n: i64) -> TestResult {
    for ts in 1..=n {
        store.record(event(ts, "/usr/bin/curl", "example.com", None)?)?;
    }
    store.flush()?;
    Ok(())
}

#[test]
fn sqlite_migrations_are_idempotent() -> TestResult {
    let mut store = SqliteStore::open_in_memory()?;
    assert_eq!(
        migrate::current_version(&store.conn)?,
        schema::latest_version()
    );
    migrate::run(&mut store.conn)?;
    migrate::run(&mut store.conn)?;
    assert_eq!(
        migrate::current_version(&store.conn)?,
        schema::latest_version()
    );
    Ok(())
}

#[test]
fn sqlite_no_env_column_anywhere() -> TestResult {
    let store = SqliteStore::open_in_memory()?;
    let mut stmt = store.conn.prepare(
        "SELECT m.name, p.name FROM sqlite_master m, pragma_table_info(m.name) p WHERE m.type = 'table'",
    )?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    assert_ne!(cols.len(), 0);
    assert!(cols.iter().all(|c| !c.to_ascii_lowercase().contains("env")));
    Ok(())
}

#[test]
fn sqlite_batch_flushes_at_cap() -> TestResult {
    let mut store = SqliteStore::open_in_memory()?;
    for ts in 0..499 {
        store.record(event(ts, "/usr/bin/curl", "example.com", None)?)?;
    }
    assert_eq!(count(&store, "events")?, 0);
    store.record(event(499, "/usr/bin/curl", "example.com", None)?)?;
    assert_eq!(count(&store, "events")?, 500);
    assert_eq!(store.pending.len(), 0);
    Ok(())
}

#[test]
fn sqlite_explicit_flush_writes_partial_batch() -> TestResult {
    let mut store = SqliteStore::open_in_memory()?;
    store.record(event(1, "/usr/bin/curl", "example.com", None)?)?;
    assert_eq!(count(&store, "events")?, 0);
    store.flush()?;
    assert_eq!(count(&store, "events")?, 1);
    store.flush()?;
    assert_eq!(count(&store, "events")?, 1);
    Ok(())
}

#[test]
fn sqlite_row_cap_trims_oldest() -> TestResult {
    let mut store = SqliteStore::open_in_memory()?;
    fill(&mut store, 250)?;
    let stats = retention::prune(&store.conn, 100, i64::MAX / 2, 1000, 7)?;
    assert_eq!(stats.events, 150);
    assert_eq!(count(&store, "events")?, 100);
    let oldest: i64 = store
        .conn
        .query_row("SELECT min(ts) FROM events", [], |r| r.get(0))?;
    assert_eq!(oldest, 151);
    Ok(())
}

#[test]
fn sqlite_age_cap_trims_old_rows() -> TestResult {
    let mut store = SqliteStore::open_in_memory()?;
    fill(&mut store, 50)?;
    // now=60, max age 20: rows with ts < 40 go.
    let stats = store.prune(1000, 20, 60)?;
    assert_eq!(stats.events, 39);
    assert_eq!(count(&store, "events")?, 11);
    Ok(())
}

#[test]
fn sqlite_prune_removes_orphans_and_stale_hits() -> TestResult {
    let mut store = SqliteStore::open_in_memory()?;
    store.record(event(1, "/old/app", "old.example", Some("old-rule"))?)?;
    store.record(event(100, "/new/app", "new.example", Some("new-rule"))?)?;
    store.flush()?;
    assert_eq!(count(&store, "processes")?, 2);
    let stats = store.prune(1000, 50, 120)?;
    assert_eq!((stats.processes, stats.hosts, stats.rule_hits), (1, 1, 1));
    assert_eq!(count(&store, "processes")?, 1);
    assert_eq!(count(&store, "hosts")?, 1);
    assert_eq!(store.rule_hits()?.len(), 1);
    Ok(())
}

#[test]
fn sqlite_default_caps() {
    assert_eq!(retention::DEFAULT_MAX_ROWS, 500_000);
    assert_eq!(retention::DEFAULT_MAX_AGE_NANOS, 2_592_000_000_000_000);
}

#[test]
fn sqlite_paging_visits_each_row_once_and_survives_head_inserts() -> TestResult {
    let mut store = SqliteStore::open_in_memory()?;
    // Equal timestamps exercise the id tie-break.
    for i in 0..95 {
        store.record(event(i / 5, "/usr/bin/curl", "example.com", None)?)?;
    }
    store.flush()?;
    let filter = EventFilter::default();
    let mut seen = HashSet::new();
    let mut cursor = None;
    let mut pages = 0;
    let mut last_key = (i64::MAX, i64::MAX);
    loop {
        let page = store.page(&filter, cursor, 10)?;
        for row in &page.rows {
            let key = (row.row.timestamp_nanos, row.id);
            assert!(key < last_key, "ordering must be strictly descending");
            last_key = key;
            assert!(seen.insert(row.id), "row seen twice");
        }
        pages += 1;
        if pages == 2 {
            // New rows at the head must not shift later pages.
            store.record(event(10_000, "/usr/bin/curl", "example.com", None)?)?;
            store.flush()?;
        }
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(seen.len(), 95);
    assert_eq!(pages, 10);
    Ok(())
}

#[test]
fn sqlite_page_limit_is_clamped() -> TestResult {
    let mut store = SqliteStore::open_in_memory()?;
    fill(&mut store, 600)?;
    let page = store.page(&EventFilter::default(), None, 100_000)?;
    assert_eq!(page.rows.len(), 500);
    assert!(page.next.is_some());
    let zero = store.page(&EventFilter::default(), None, 0)?;
    assert_eq!(zero.rows.len(), 1);
    Ok(())
}

#[test]
fn sqlite_filters_apply() -> TestResult {
    let mut store = SqliteStore::open_in_memory()?;
    store.record(event(10, "/usr/bin/Firefox", "mozilla.org", None)?)?;
    store.record(event(20, "/usr/bin/curl", "example.com", None)?)?;
    let mut deny = event(30, "/usr/bin/curl", "evil.test", None)?;
    deny.row.verdict = Verdict::Deny;
    store.record(deny)?;
    store.flush()?;
    let ask = |f: EventFilter| -> Result<usize, Box<dyn Error>> {
        Ok(store.page(&f, None, 50)?.rows.len())
    };
    assert_eq!(ask(EventFilter::default())?, 3);
    assert_eq!(
        ask(EventFilter {
            since_nanos: Some(20),
            ..Default::default()
        })?,
        2
    );
    assert_eq!(
        ask(EventFilter {
            until_nanos: Some(20),
            ..Default::default()
        })?,
        1
    );
    assert_eq!(
        ask(EventFilter {
            verdict: Some(Verdict::Deny),
            ..Default::default()
        })?,
        1
    );
    assert_eq!(
        ask(EventFilter {
            process_contains: Some("FIREFOX".into()),
            ..Default::default()
        })?,
        1
    );
    assert_eq!(
        ask(EventFilter {
            host_contains: Some("example".into()),
            ..Default::default()
        })?,
        1
    );
    // Quote and wildcard characters are plain text, not SQL.
    assert_eq!(
        ask(EventFilter {
            host_contains: Some("'; DROP TABLE events; --".into()),
            ..Default::default()
        })?,
        0
    );
    assert_eq!(count(&store, "events")?, 3);
    Ok(())
}

#[test]
fn sqlite_roundtrip_keeps_fields() -> TestResult {
    let mut store = SqliteStore::open_in_memory()?;
    let mut ev = event(5, "/usr/bin/curl", "example.com", Some("allow-curl"))?;
    ev.incoming = true;
    ev.decided_by = DecidedBy::User;
    store.record(ev.clone())?;
    store.flush()?;
    let page = store.page(&EventFilter::default(), None, 10)?;
    let got = page.rows.first().ok_or("no row")?;
    assert_eq!(got.row, ev.row);
    assert_eq!(got.rule, ev.rule);
    assert!(got.facts.incoming);
    assert_eq!(got.facts.decided_by, DecidedBy::User);
    Ok(())
}

#[test]
fn sqlite_rule_hits_count_once_per_event() -> TestResult {
    let mut store = SqliteStore::open_in_memory()?;
    for ts in 0..3 {
        store.record(event(
            ts,
            "/usr/bin/curl",
            "example.com",
            Some("allow-curl"),
        )?)?;
    }
    store.record(event(9, "/usr/bin/curl", "example.com", Some("other"))?)?;
    store.record(event(10, "/usr/bin/curl", "example.com", None)?)?;
    store.flush()?;
    store.flush()?;
    let hits = store.rule_hits()?;
    assert_eq!(
        hits,
        vec![
            (RuleName::from_str("allow-curl")?, 3),
            (RuleName::from_str("other")?, 1)
        ]
    );
    Ok(())
}

#[test]
fn sqlite_file_modes_and_read_only_sharing() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state").join("history.db");
    let mut rw = SqliteStore::open(&path, Mode::ReadWrite)?;
    let dir_mode = std::fs::metadata(path.parent().ok_or("no parent")?)?
        .permissions()
        .mode();
    let file_mode = std::fs::metadata(&path)?.permissions().mode();
    assert_eq!(dir_mode & 0o777, 0o700);
    assert_eq!(file_mode & 0o777, 0o600);

    rw.record(event(1, "/usr/bin/curl", "example.com", Some("r"))?)?;
    rw.flush()?;

    let mut ro = SqliteStore::open(&path, Mode::ReadOnly)?;
    assert_eq!(ro.page(&EventFilter::default(), None, 10)?.rows.len(), 1);
    assert_eq!(
        ro.record(event(2, "/usr/bin/curl", "example.com", None)?),
        Err(StoreError::ReadOnly)
    );
    assert!(ro.conn.execute("DELETE FROM events", []).is_err());
    assert_eq!(ro.prune(1, 1, 1).err(), Some(StoreError::ReadOnly));

    rw.record(event(3, "/usr/bin/curl", "example.com", None)?)?;
    rw.flush()?;
    assert_eq!(ro.page(&EventFilter::default(), None, 10)?.rows.len(), 2);
    Ok(())
}

#[test]
fn sqlite_read_only_never_migrates() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("empty.db");
    std::fs::write(&path, b"")?;
    assert_eq!(
        SqliteStore::open(&path, Mode::ReadOnly).err(),
        Some(StoreError::NotMigrated)
    );
    assert!(SqliteStore::open(&dir.path().join("missing.db"), Mode::ReadOnly).is_err());
    Ok(())
}

#[test]
fn sqlite_wal_checkpoint_runs() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut store = SqliteStore::open(&dir.path().join("h.db"), Mode::ReadWrite)?;
    fill(&mut store, 10)?;
    store.wal_checkpoint_truncate()?;
    Ok(())
}

#[test]
fn sqlite_handlers_drive_the_store() -> TestResult {
    use crate::application::query_events::QueryEvents;
    use crate::application::record_event::RecordEvent;

    let store = SqliteStore::open_in_memory()?;
    let mut record = RecordEvent::new(store);
    record.handle(event(1, "/usr/bin/curl", "example.com", Some("r"))?)?;
    record.flush()?;
    let query = QueryEvents::new(record.into_inner());
    assert_eq!(query.page(&EventFilter::default(), None, 10)?.rows.len(), 1);
    assert_eq!(query.rule_hits()?.len(), 1);
    Ok(())
}
