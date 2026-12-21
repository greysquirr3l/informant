//! `Statistics` from `Ping` into counters and history events.

use super::pb;
use crate::application::ingest_stats::StatsSnapshot;
use crate::application::record_event::NewEvent;
use crate::domain::connection::{Connection, EventRow};
use crate::domain::search::DecidedBy;
use crate::domain::value::{RuleName, Verdict};

/// More events than the daemon ever sends (its cap is 250); anything beyond
/// this in one `Ping` is skipped and counted.
pub(super) const MAX_EVENTS_PER_PING: usize = 1024;

/// Split a `Statistics` message into the counter snapshot and parsed events.
pub(super) fn split(stats: pb::Statistics) -> (StatsSnapshot, Vec<NewEvent>) {
    let total = stats.events.len();
    let mut events = Vec::with_capacity(total.min(MAX_EVENTS_PER_PING));
    for event in stats.events.into_iter().take(MAX_EVENTS_PER_PING) {
        if let Some(parsed) = event_from(event) {
            events.push(parsed);
        }
    }
    let skipped = total - events.len();
    let snapshot = StatsSnapshot {
        daemon_version: stats.daemon_version,
        rules: stats.rules,
        uptime_secs: stats.uptime,
        dns_responses: stats.dns_responses,
        connections: stats.connections,
        ignored: stats.ignored,
        accepted: stats.accepted,
        dropped: stats.dropped,
        rule_hits: stats.rule_hits,
        rule_misses: stats.rule_misses,
        skipped_events: u32::try_from(skipped).unwrap_or(u32::MAX),
    };
    (snapshot, events)
}

/// A rule-matched connection. Events without a usable connection or verdict
/// are dropped: there is nothing sensible to record for them.
fn event_from(event: pb::Event) -> Option<NewEvent> {
    let conn = Connection::try_from(event.connection?).ok()?;
    let rule = event.rule?;
    let verdict = rule.action.parse::<Verdict>().ok()?;
    Some(NewEvent {
        row: EventRow::new(&conn, verdict, event.unixnano),
        decided_by: DecidedBy::Rule,
        rule: rule.name.parse::<RuleName>().ok(),
        uid: conn.uid,
        incoming: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    pub(super) fn wire_conn() -> pb::Connection {
        pb::Connection {
            protocol: "tcp".into(),
            src_ip: "192.168.1.5".into(),
            src_port: 41000,
            dst_ip: "93.184.216.34".into(),
            dst_host: "example.com".into(),
            dst_port: 443,
            user_id: 1000,
            process_id: 99,
            process_path: "/usr/bin/curl".into(),
            ..pb::Connection::default()
        }
    }

    #[test]
    fn matched_events_become_rule_decided_rows() -> R {
        let stats = pb::Statistics {
            rules: 3,
            events: vec![
                pb::Event {
                    connection: Some(wire_conn()),
                    rule: Some(pb::Rule {
                        name: "allow-curl".into(),
                        action: "allow".into(),
                        ..pb::Rule::default()
                    }),
                    unixnano: 5,
                    ..pb::Event::default()
                },
                pb::Event::default(),
            ],
            ..pb::Statistics::default()
        };
        let (snapshot, events) = split(stats);
        assert_eq!(snapshot.rules, 3);
        assert_eq!(snapshot.skipped_events, 1);
        let first = events.first().ok_or("one event")?;
        assert_eq!(first.decided_by, DecidedBy::Rule);
        assert_eq!(first.row.verdict, Verdict::Allow);
        assert_eq!(first.row.timestamp_nanos, 5);
        assert_eq!(
            first.rule.as_ref().map(RuleName::as_str),
            Some("allow-curl")
        );
        Ok(())
    }
}
