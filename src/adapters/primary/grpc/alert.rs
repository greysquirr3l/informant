//! `PostAlert`: bound and parse what the daemon posts.
//!
//! The daemon gzips alerts on the wire. tonic inflates them and stops at the
//! server's decoding limit, so a compression bomb dies in the transport; the
//! checks here cap what is left after inflation and reject unknown enums.

use prost::Message;
use thiserror::Error;

use super::pb;
use crate::application::record_alert::{AlertLevel, AlertRecord};

/// Largest alert we accept once decoded (1 MiB).
pub(super) const MAX_ALERT_BYTES: usize = 1 << 20;
/// Longest message kept for display.
const MAX_MESSAGE_BYTES: usize = 512;

/// An alert that was refused.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AlertError {
    /// The decoded alert exceeds [`MAX_ALERT_BYTES`].
    #[error("alert of {len} bytes exceeds the {cap} byte cap")]
    TooLarge {
        /// Encoded size of the alert.
        len: usize,
        /// The cap.
        cap: usize,
    },
    /// A field held a value outside its enum.
    #[error("alert.{0}: unknown value")]
    Unknown(&'static str),
}

impl From<AlertError> for tonic::Status {
    fn from(e: AlertError) -> Self {
        match e {
            AlertError::TooLarge { .. } => Self::resource_exhausted(e.to_string()),
            AlertError::Unknown(_) => Self::invalid_argument(e.to_string()),
        }
    }
}

impl TryFrom<pb::Alert> for AlertRecord {
    type Error = AlertError;

    fn try_from(alert: pb::Alert) -> Result<Self, Self::Error> {
        let len = alert.encoded_len();
        if len > MAX_ALERT_BYTES {
            return Err(AlertError::TooLarge {
                len,
                cap: MAX_ALERT_BYTES,
            });
        }
        let level = match pb::alert::Type::try_from(alert.r#type) {
            Ok(pb::alert::Type::Error) => AlertLevel::Error,
            Ok(pb::alert::Type::Warning) => AlertLevel::Warning,
            Ok(pb::alert::Type::Info) => AlertLevel::Info,
            Err(_) => return Err(AlertError::Unknown("type")),
        };
        pb::alert::Priority::try_from(alert.priority)
            .map_err(|_| AlertError::Unknown("priority"))?;
        pb::alert::What::try_from(alert.what).map_err(|_| AlertError::Unknown("what"))?;
        let message = match alert.data {
            Some(pb::alert::Data::Text(text)) => truncated(text),
            Some(pb::alert::Data::Proc(_)) => "process event".to_owned(),
            Some(pb::alert::Data::Conn(_)) => "connection event".to_owned(),
            Some(pb::alert::Data::Rule(rule)) => truncated(rule.name),
            Some(pb::alert::Data::Fwrule(_)) => "firewall rule event".to_owned(),
            None => String::new(),
        };
        Ok(Self {
            id: alert.id,
            level,
            message,
        })
    }
}

fn truncated(mut text: String) -> String {
    if text.len() > MAX_MESSAGE_BYTES {
        let mut end = MAX_MESSAGE_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn long_text_is_cut_on_a_char_boundary() -> R {
        let alert = pb::Alert {
            id: 1,
            data: Some(pb::alert::Data::Text("é".repeat(1000))),
            ..pb::Alert::default()
        };
        let record = AlertRecord::try_from(alert)?;
        assert!(record.message.len() <= MAX_MESSAGE_BYTES);
        assert!(record.message.chars().all(|c| c == 'é'));
        Ok(())
    }

    #[test]
    fn oversized_and_unknown_alerts_are_refused() {
        let big = pb::Alert {
            data: Some(pb::alert::Data::Text("x".repeat(MAX_ALERT_BYTES + 1))),
            ..pb::Alert::default()
        };
        assert!(matches!(
            AlertRecord::try_from(big),
            Err(AlertError::TooLarge { .. })
        ));
        let odd = pb::Alert {
            r#type: 99,
            ..pb::Alert::default()
        };
        assert_eq!(AlertRecord::try_from(odd), Err(AlertError::Unknown("type")));
    }
}
