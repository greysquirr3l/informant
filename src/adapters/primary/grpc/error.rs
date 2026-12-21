//! Errors raised while converting wire messages into domain values.

use thiserror::Error;

use crate::domain::value::DomainError;

/// A wire message could not be parsed; the variant names the offending field.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ConvertError {
    /// `protocol` was not one of the ten protocol strings.
    #[error("protocol: {0}")]
    Protocol(DomainError),
    /// `src_ip` was not an IP address.
    #[error("src_ip: not an IP address")]
    SrcIp,
    /// `dst_ip` was not an IP address.
    #[error("dst_ip: not an IP address")]
    DstIp,
    /// A port exceeded 65535.
    #[error("{field}: port {value} out of range")]
    Port {
        /// Wire field name.
        field: &'static str,
        /// The rejected value.
        value: u32,
    },
    /// `dst_host` was non-empty but malformed.
    #[error("dst_host: {0}")]
    DstHost(DomainError),
    /// `process_path` was non-empty but not an absolute path.
    #[error("process_path: {0}")]
    ProcessPath(DomainError),
    /// A `process_tree` entry carried a bad path.
    #[error("process_tree: {0}")]
    ProcessTree(DomainError),
    /// The rule carried no operator (the daemon panics on those).
    #[error("operator: missing")]
    OperatorMissing,
    /// The operator type string was unknown.
    #[error("operator.type: {0}")]
    OperatorType(DomainError),
    /// The operand string was unknown.
    #[error("operator.operand: {0}")]
    Operand(DomainError),
    /// The operator failed domain validation.
    #[error("operator: {0}")]
    Operator(DomainError),
    /// A non-`list` operator carried sub-operators.
    #[error("operator.list: only list operators may have sub-operators")]
    UnexpectedChildren,
    /// The rule name was invalid.
    #[error("name: {0}")]
    Name(DomainError),
    /// `action` was not allow, deny or reject.
    #[error("action: {0}")]
    Action(DomainError),
    /// `duration` was not a known duration string.
    #[error("duration: {0}")]
    Duration(DomainError),
}

impl From<ConvertError> for tonic::Status {
    fn from(e: ConvertError) -> Self {
        Self::invalid_argument(e.to_string())
    }
}
