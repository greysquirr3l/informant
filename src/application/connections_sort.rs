//! Column sorting for the connection list: which column, which direction, and
//! the pure comparison that orders events inside each group.

use std::cmp::Ordering;

use crate::application::connections_vm::{ConnectionEvent, app_name};
use crate::domain::value::Verdict;

/// A sortable column of the connection list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortColumn {
    /// The process name.
    App,
    /// The destination host or address.
    Destination,
    /// The destination port.
    Port,
    /// When the connection happened.
    Time,
    /// What was decided.
    Verdict,
}

/// Ascending or descending order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDirection {
    /// Smallest or alphabetically first at the top.
    Ascending,
    /// Largest or newest at the top.
    Descending,
}

/// The active sort: a column and a direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortSpec {
    /// Column being sorted.
    pub column: SortColumn,
    /// Direction of the sort.
    pub direction: SortDirection,
}

impl Default for SortSpec {
    /// Newest first, the order the list always had.
    fn default() -> Self {
        Self {
            column: SortColumn::Time,
            direction: SortDirection::Descending,
        }
    }
}

impl SortSpec {
    /// The spec after a click on `column`: the same column flips direction, a
    /// new one starts ascending (time starts newest first).
    #[must_use]
    pub const fn clicked(self, column: SortColumn) -> Self {
        if matches!(
            (self.column, column),
            (SortColumn::App, SortColumn::App)
                | (SortColumn::Destination, SortColumn::Destination)
                | (SortColumn::Port, SortColumn::Port)
                | (SortColumn::Time, SortColumn::Time)
                | (SortColumn::Verdict, SortColumn::Verdict)
        ) {
            let direction = match self.direction {
                SortDirection::Ascending => SortDirection::Descending,
                SortDirection::Descending => SortDirection::Ascending,
            };
            return Self { column, direction };
        }
        let direction = match column {
            SortColumn::Time => SortDirection::Descending,
            _ => SortDirection::Ascending,
        };
        Self { column, direction }
    }

    /// Whether this is the default newest-first order.
    #[must_use]
    pub fn is_default(self) -> bool {
        self == Self::default()
    }

    /// Order two events. Equal keys fall back to newest first, so the result
    /// never depends on arrival order.
    #[must_use]
    pub fn compare(self, a: &ConnectionEvent, b: &ConnectionEvent) -> Ordering {
        let key = match self.column {
            SortColumn::App => app_key(a).cmp(&app_key(b)),
            SortColumn::Destination => destination_key(a).cmp(&destination_key(b)),
            SortColumn::Port => a.row.port.cmp(&b.row.port),
            SortColumn::Time => a.row.timestamp_nanos.cmp(&b.row.timestamp_nanos),
            SortColumn::Verdict => verdict_rank(a.row.verdict).cmp(&verdict_rank(b.row.verdict)),
        };
        let key = match self.direction {
            SortDirection::Ascending => key,
            SortDirection::Descending => key.reverse(),
        };
        key.then_with(|| b.row.timestamp_nanos.cmp(&a.row.timestamp_nanos))
            .then_with(|| b.seq.cmp(&a.seq))
    }
}

fn app_key(event: &ConnectionEvent) -> String {
    event
        .row
        .process
        .as_ref()
        .map_or_default(|path| app_name(path.as_str()).to_lowercase())
}

fn destination_key(event: &ConnectionEvent) -> String {
    event.row.host.as_ref().map_or_else(
        || event.row.ip.to_string(),
        |host| host.as_str().to_lowercase(),
    )
}

const fn verdict_rank(verdict: Verdict) -> u8 {
    match verdict {
        Verdict::Allow => 0,
        Verdict::Deny => 1,
        Verdict::Reject => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::connection::EventRow;
    use crate::domain::search::{DecidedBy, RowFacts};
    use crate::domain::value::{Host, Port, Protocol};
    use std::net::{IpAddr, Ipv4Addr};

    fn event(seq: u64, host: &str, port: u16, time: i64, verdict: Verdict) -> ConnectionEvent {
        ConnectionEvent {
            seq,
            row: EventRow {
                process: None,
                host: host.parse::<Host>().ok(),
                ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                port: Port(port),
                protocol: Protocol::Tcp,
                verdict,
                timestamp_nanos: time,
            },
            facts: RowFacts {
                decided_by: DecidedBy::Rule,
                incoming: false,
                country: None,
            },
            rule: None,
        }
    }

    fn ordered(spec: SortSpec, mut events: Vec<ConnectionEvent>) -> Vec<u64> {
        events.sort_by(|a, b| spec.compare(a, b));
        events.iter().map(|e| e.seq).collect()
    }

    #[test]
    fn default_is_newest_first() {
        let events = vec![
            event(1, "a.test", 80, 10, Verdict::Allow),
            event(2, "b.test", 80, 30, Verdict::Allow),
            event(3, "c.test", 80, 20, Verdict::Allow),
        ];
        assert!(SortSpec::default().is_default());
        assert_eq!(ordered(SortSpec::default(), events), vec![2, 3, 1]);
    }

    #[test]
    fn destination_sorts_alphabetically_both_ways() {
        let events = || {
            vec![
                event(1, "b.test", 80, 10, Verdict::Allow),
                event(2, "A.test", 80, 20, Verdict::Allow),
                event(3, "c.test", 80, 30, Verdict::Allow),
            ]
        };
        let asc = SortSpec::default().clicked(SortColumn::Destination);
        assert_eq!(asc.direction, SortDirection::Ascending);
        assert_eq!(ordered(asc, events()), vec![2, 1, 3]);
        let desc = asc.clicked(SortColumn::Destination);
        assert_eq!(ordered(desc, events()), vec![3, 1, 2]);
    }

    #[test]
    fn port_sorts_numerically_and_ties_fall_back_to_newest() {
        let events = vec![
            event(1, "a.test", 443, 10, Verdict::Allow),
            event(2, "a.test", 53, 20, Verdict::Allow),
            event(3, "a.test", 443, 30, Verdict::Allow),
        ];
        let spec = SortSpec::default().clicked(SortColumn::Port);
        assert_eq!(ordered(spec, events), vec![2, 3, 1]);
    }

    #[test]
    fn clicking_time_twice_gives_oldest_first() {
        let events = vec![
            event(1, "a.test", 80, 10, Verdict::Allow),
            event(2, "a.test", 80, 20, Verdict::Allow),
        ];
        let spec = SortSpec::default().clicked(SortColumn::Time);
        assert_eq!(spec.direction, SortDirection::Ascending);
        assert_eq!(ordered(spec, events), vec![1, 2]);
    }

    #[test]
    fn verdict_puts_allowed_before_denied_when_ascending() {
        let events = vec![
            event(1, "a.test", 80, 10, Verdict::Deny),
            event(2, "a.test", 80, 20, Verdict::Allow),
        ];
        let spec = SortSpec::default().clicked(SortColumn::Verdict);
        assert_eq!(ordered(spec, events), vec![2, 1]);
    }
}
