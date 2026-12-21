//! Shared value types for blocklist subscriptions: the stored record (the
//! subscription plus the HTTP cache validators) and the store error.

use thiserror::Error;

use crate::domain::blocklist::BlocklistSubscription;

/// Conditional-request validators remembered from the last fetch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Validators {
    /// `ETag` header value, sent back as `If-None-Match`.
    pub etag: Option<String>,
    /// `Last-Modified` header value, sent back as `If-Modified-Since`.
    pub last_modified: Option<String>,
}

/// A subscription as persisted by the store adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlocklistRecord {
    /// The subscription itself.
    pub subscription: BlocklistSubscription,
    /// Validators for conditional requests.
    pub validators: Validators,
}

/// Why the blocklist store failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StoreError {
    /// The file system refused.
    #[error("blocklist store i/o: {0}")]
    Io(String),
    /// A stored record could not be decoded.
    #[error("blocklist store parse: {0}")]
    Parse(String),
    /// The configured path is one the agent never uses.
    #[error("blocklist store path not allowed: {0}")]
    ForbiddenPath(String),
    /// The metadata file exceeds the size cap.
    #[error("blocklist store file larger than {0} bytes")]
    TooLarge(u64),
}
