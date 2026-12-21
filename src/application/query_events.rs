//! Use case: read the event history with keyset paging.

use crate::application::record_event::StoreError;
use crate::domain::connection::EventRow;
use crate::domain::search::RowFacts;
use crate::domain::value::{RuleName, Verdict};

/// Hard upper bound for one page.
pub const MAX_PAGE_SIZE: u32 = 500;

/// Optional restrictions; all `None` means everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventFilter {
    /// Only events at or after this unix-nanosecond time.
    pub since_nanos: Option<i64>,
    /// Only events strictly before this unix-nanosecond time.
    pub until_nanos: Option<i64>,
    /// Only this verdict.
    pub verdict: Option<Verdict>,
    /// Case-insensitive (ASCII) substring of the process path.
    pub process_contains: Option<String>,
    /// Case-insensitive (ASCII) substring of the host name.
    pub host_contains: Option<String>,
}

/// Keyset position: the last row of the previous page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    /// Timestamp of the last row seen.
    pub ts: i64,
    /// Row id of the last row seen.
    pub id: i64,
}

/// A stored event with the facts the domain search needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEvent {
    /// Store row id.
    pub id: i64,
    /// The compact row.
    pub row: EventRow,
    /// Decider, direction and country for `search::matches`.
    pub facts: RowFacts,
    /// Rule attached to the event.
    pub rule: Option<RuleName>,
}

/// One page, newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// Rows, ordered by (timestamp, id) descending.
    pub rows: Vec<StoredEvent>,
    /// Cursor for the next page; `None` on the last page.
    pub next: Option<Cursor>,
}

/// Per-rule usage recorded in the local event history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleUsage {
    /// Rule the recorded events decided with.
    pub name: RuleName,
    /// Number of recorded matches.
    pub hits: u64,
    /// Time of the most recent recorded match, unix nanoseconds (0 when unknown).
    pub last_hit_nanos: i64,
}

/// Read side of the history.
pub trait EventQuery {
    /// Fetch up to `limit` rows (clamped to `1..=MAX_PAGE_SIZE`) strictly
    /// after `after` in newest-first order.
    ///
    /// # Errors
    /// Fails when the store cannot be read or a stored value is corrupt.
    fn page(
        &self,
        filter: &EventFilter,
        after: Option<Cursor>,
        limit: u32,
    ) -> Result<Page, StoreError>;

    /// Hit counts per rule, most used first.
    ///
    /// # Errors
    /// Fails when the store cannot be read.
    fn rule_hits(&self) -> Result<Vec<(RuleName, u64)>, StoreError>;

    /// Recorded usage per rule with the most recent hit time, most used first.
    ///
    /// # Errors
    /// Fails when the store cannot be read.
    fn rule_usage(&self) -> Result<Vec<RuleUsage>, StoreError>;
}

/// Handler for history queries.
#[derive(Debug)]
pub struct QueryEvents<Q: EventQuery> {
    query: Q,
}

impl<Q: EventQuery> QueryEvents<Q> {
    /// Wrap a query port.
    pub const fn new(query: Q) -> Self {
        Self { query }
    }

    /// One page of events.
    ///
    /// # Errors
    /// Propagates the port's error.
    pub fn page(
        &self,
        filter: &EventFilter,
        after: Option<Cursor>,
        limit: u32,
    ) -> Result<Page, StoreError> {
        self.query
            .page(filter, after, limit.clamp(1, MAX_PAGE_SIZE))
    }

    /// Per-rule hit counts.
    ///
    /// # Errors
    /// Propagates the port's error.
    pub fn rule_hits(&self) -> Result<Vec<(RuleName, u64)>, StoreError> {
        self.query.rule_hits()
    }

    /// Per-rule usage with the most recent hit time.
    ///
    /// # Errors
    /// Propagates the port's error.
    pub fn rule_usage(&self) -> Result<Vec<RuleUsage>, StoreError> {
        self.query.rule_usage()
    }
}
