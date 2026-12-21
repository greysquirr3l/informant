//! Use case: append a connection event to the capped history.

use thiserror::Error;

use crate::domain::connection::EventRow;
use crate::domain::search::DecidedBy;
use crate::domain::value::{RuleName, Uid};

/// Failure of the event history store, already mapped away from the driver.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StoreError {
    /// The database engine reported an error (message only).
    #[error("database error: {0}")]
    Sqlite(String),
    /// A write was attempted on a read-only store.
    #[error("store is read-only")]
    ReadOnly,
    /// The database schema has not been created by the agent yet.
    #[error("database schema is missing or outdated")]
    NotMigrated,
    /// A stored value could not be turned back into a domain value.
    #[error("corrupt stored value: {0}")]
    Corrupt(String),
    /// The database file or directory could not be prepared.
    #[error("storage error: {0}")]
    Io(String),
}

/// An event to append. `EventRow` has no room for the decider, rule or
/// direction, so they travel alongside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvent {
    /// The compact row shown in lists.
    pub row: EventRow,
    /// Who produced the verdict.
    pub decided_by: DecidedBy,
    /// The rule that matched or was created, if any. Counts one rule hit.
    pub rule: Option<RuleName>,
    /// Owning user of the connection.
    pub uid: Uid,
    /// Whether the connection was initiated from outside.
    pub incoming: bool,
}

/// Where events go. Implementations may buffer; the caller drives `flush`
/// from its own timer (the agent uses 250 ms), and `record` may flush early
/// when the buffer is full.
pub trait EventSink {
    /// Queue one event. Each event counts its rule hit exactly once.
    ///
    /// # Errors
    /// Fails when the store is read-only or an automatic flush fails.
    fn record(&mut self, event: NewEvent) -> Result<(), StoreError>;

    /// Persist everything queued in a single transaction.
    ///
    /// # Errors
    /// Fails when the store rejects the write; queued events stay queued.
    fn flush(&mut self) -> Result<(), StoreError>;
}

/// Handler for recording events.
#[derive(Debug)]
pub struct RecordEvent<S: EventSink> {
    sink: S,
}

impl<S: EventSink> RecordEvent<S> {
    /// Wrap a sink.
    pub const fn new(sink: S) -> Self {
        Self { sink }
    }

    /// Queue an event.
    ///
    /// # Errors
    /// Propagates the sink's error.
    pub fn handle(&mut self, event: NewEvent) -> Result<(), StoreError> {
        self.sink.record(event)
    }

    /// Give the sink back, for example to reuse it as a query port.
    #[must_use]
    pub fn into_inner(self) -> S {
        self.sink
    }

    /// Flush queued events (call from the agent's batching timer).
    ///
    /// # Errors
    /// Propagates the sink's error.
    pub fn flush(&mut self) -> Result<(), StoreError> {
        self.sink.flush()
    }
}
