//! Formatting for agent error replies shown in window status lines.

/// Formats an error reply's code and message once. The agent's error
/// message already carries the code for some variants (thiserror renders
/// `Unavailable` as `unavailable: <reason>`), so the code is not repeated.
pub(super) fn describe_error(code: &str, message: &str) -> String {
    let prefix = format!("{code}: ");
    if message.starts_with(&prefix) {
        message.to_owned()
    } else {
        format!("{prefix}{message}")
    }
}
