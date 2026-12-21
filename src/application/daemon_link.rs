//! Use case: send rule and config changes to the daemon over the
//! `Notifications` stream and wait for its verdict on them.

use std::future::Future;

use thiserror::Error;

use crate::domain::rule::Rule;
use crate::domain::value::RuleName;

/// A change request for the daemon.
///
/// Enable and disable carry the whole rule: the daemon dereferences the
/// operator and crashes when it is missing (protocol.md 5.4), so a bare name
/// is never enough for those two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigAction {
    /// Add or overwrite a rule by name (`CHANGE_RULE`).
    ChangeRule(Rule),
    /// Enable a rule (`ENABLE_RULE`).
    EnableRule(Rule),
    /// Disable a rule (`DISABLE_RULE`).
    DisableRule(Rule),
    /// Delete a rule; the daemon only reads the name (`DELETE_RULE`).
    DeleteRule(RuleName),
    /// Replace the daemon config with this JSON (`CHANGE_CONFIG`).
    ChangeConfig(String),
    /// Resume filtering (`ENABLE_INTERCEPTION`).
    EnableInterception,
    /// Stop filtering; the daemon lets everything through (`DISABLE_INTERCEPTION`).
    DisableInterception,
}

/// The daemon's positive answer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Reply {
    /// Free text the daemon attached (usually empty).
    pub data: String,
}

/// Why an action did not reach a successful answer.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LinkError {
    /// No daemon stream is attached.
    #[error("daemon offline")]
    Offline,
    /// The daemon did not answer in time (it ignores some actions silently).
    #[error("daemon did not answer in time")]
    Timeout,
    /// The daemon answered with an error.
    #[error("daemon rejected the action: {0}")]
    Rejected(String),
    /// The stream ended before an answer arrived.
    #[error("daemon stream closed")]
    Closed,
    /// Too many requests are already waiting for an answer.
    #[error("too many pending daemon requests")]
    Busy,
}

/// Sends actions to the daemon.
pub trait DaemonLink: Sync {
    /// Send `action` and wait for the matching reply.
    fn send(&self, action: ConfigAction) -> impl Future<Output = Result<Reply, LinkError>> + Send;
}

/// Handler for sending actions.
#[derive(Debug)]
pub struct SendAction<L: DaemonLink> {
    link: L,
}

impl<L: DaemonLink> SendAction<L> {
    /// Wrap a link.
    pub const fn new(link: L) -> Self {
        Self { link }
    }

    /// Send the action. Re-sending the same action is safe: `CHANGE_RULE`
    /// overwrites by name, enable/disable set a flag, and deleting an unknown
    /// name is a no-op on the daemon.
    ///
    /// # Errors
    /// Fails with the link's error.
    pub async fn handle(&self, action: ConfigAction) -> Result<Reply, LinkError> {
        self.link.send(action).await
    }
}
