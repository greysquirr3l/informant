//! The settings window (`informant settings`).
//!
//! The window process never starts an async runtime: the first snapshot is
//! fetched by the CLI entry point, and every update runs a blocking
//! `AgentClient` call on GPUI's background executor.
//!
//! Window class `io.github.greysquirr3l.informant.settings`; Hyprland rule:
//! `windowrule float, class:^(io\.github\.greysquirr3l\.informant\.settings)$`.

mod client;
mod view;
mod window;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use gpui::App;
use gpui_platform::application;

use super::theme::{Theme, ThemeError, ThemeMode, detect_reduced_motion, detect_system};
use crate::application::ipc::SnapshotDto;
use crate::application::settings::ThemeSetting;
use crate::application::settings_view::settings_from_dto;

/// Compositor class of the settings window.
pub const APP_ID: &str = "io.github.greysquirr3l.informant.settings";
/// Window width in logical pixels.
pub const WINDOW_WIDTH: f32 = 760.0;
/// Window height in logical pixels.
pub const WINDOW_HEIGHT: f32 = 720.0;

/// The window title.
#[must_use]
pub fn window_title() -> String {
    "Informant \u{2014} Settings".to_owned()
}

/// Why the settings window could not be shown.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    /// The palette could not be read from `theme.css`.
    #[error("theme: {0}")]
    Theme(#[from] ThemeError),
    /// The document engine rejected the settings page.
    #[error("the settings page did not load: {0}")]
    Page(String),
    /// The window could not be opened.
    #[error("could not open the settings window: {0}")]
    Window(String),
}

/// Opens the settings window with the state `snapshot` carried and blocks
/// until it closes. `socket` is the agent socket the window updates through.
///
/// The palette and reduced-motion preference resolve from the stored settings
/// first, falling back to the environment, matching the other windows.
///
/// # Errors
///
/// Returns `SettingsError` when the theme cannot be read, the document does
/// not load, or no window can be opened (for example without a display).
pub fn run_settings(snapshot: &SnapshotDto, socket: &Path) -> Result<(), SettingsError> {
    let settings = settings_from_dto(&snapshot.settings);
    let mode = match settings.theme {
        ThemeSetting::Light => ThemeMode::Light,
        ThemeSetting::Dark => ThemeMode::Dark,
        ThemeSetting::System => detect_system(|key| std::env::var(key).ok()),
    };
    let reduce_motion = settings
        .reduce_motion
        .unwrap_or_else(|| detect_reduced_motion(|key| std::env::var(key).ok()));
    let theme = Theme::load(mode)?;
    let geoip_enabled = snapshot.settings.geoip_enabled;
    let failure: Rc<RefCell<Option<SettingsError>>> = Rc::new(RefCell::new(None));
    application().run({
        let failure = Rc::clone(&failure);
        let socket = socket.to_path_buf();
        move |cx: &mut App| {
            cx.on_window_closed(|cx, _window| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let initial = window::Initial {
                settings,
                geoip_enabled,
                mode,
                reduce_motion,
            };
            if let Err(error) = window::open(initial, &socket, &theme, cx) {
                *failure.borrow_mut() = Some(error);
                cx.quit();
                return;
            }
            cx.activate(true);
        }
    });
    failure.borrow_mut().take().map_or(Ok(()), Err)
}
