//! The settings view, mounted in the monitor's Settings tab.
//!
//! It runs inside the monitor process, which never starts an async runtime:
//! the snapshot is fetched with [`fetch_snapshot`] on GPUI's background
//! executor, and every update runs a blocking `AgentClient` call there too.

mod client;
mod view;
mod window;

pub(in crate::adapters::primary::gui) use client::{SnapshotOutcome, fetch_snapshot};
pub(in crate::adapters::primary::gui) use window::{SettingsWindow, embed};

use super::theme::ThemeError;

#[cfg(test)]
mod tests;

/// Why the settings view could not be built.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    /// The palette could not be read from `theme.css`.
    #[error("theme: {0}")]
    Theme(#[from] ThemeError),
    /// The document engine rejected the settings page.
    #[error("the settings page did not load: {0}")]
    Page(String),
}
