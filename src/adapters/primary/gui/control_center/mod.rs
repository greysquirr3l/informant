//! The Control Center popover window (`informant control-center`).
//!
//! A compact on-demand window opened from the tray (SNI Activate or the menu
//! entry) or the CLI. The window process never starts an async runtime: state and history
//! are fetched once on open by blocking `AgentClient` and SQLite calls on
//! GPUI's background executor, and refreshed after each command.
//!
//! Window class `io.github.greysquirr3l.informant.control-center`; Hyprland
//! rules are documented in `docs/hyprland.md`. It closes on Escape or when it
//! loses focus after having been active.

mod client;
#[cfg(test)]
mod tests;
mod view;
mod window;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::App;
use gpui_platform::application;

use super::theme::{Theme, ThemeError, ThemeMode, detect_reduced_motion, detect_system};

/// Compositor class of the Control Center popover.
pub const APP_ID: &str = "io.github.greysquirr3l.informant.control-center";
/// Window title.
pub const WINDOW_TITLE: &str = "Informant Control Center";
/// Window width in logical pixels (matches `docs/hyprland.md`).
pub const WINDOW_WIDTH: f32 = 360.0;
/// Window height in logical pixels (matches `docs/hyprland.md`).
pub const WINDOW_HEIGHT: f32 = 600.0;

/// Package version painted in the footer.
pub(super) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Why the Control Center window could not be shown.
#[derive(Debug, thiserror::Error)]
pub enum ControlCenterError {
    /// The palette could not be read from `theme.css`.
    #[error("theme: {0}")]
    Theme(#[from] ThemeError),
    /// The document engine rejected the popover page.
    #[error("the control center page did not load: {0}")]
    Page(String),
    /// The window could not be opened.
    #[error("could not open the control center window: {0}")]
    Window(String),
}

fn show(
    socket: &std::path::Path,
    mode: ThemeMode,
    reduce_motion: bool,
    theme: &Theme,
    cx: &mut App,
) -> Result<(), ControlCenterError> {
    window::open(socket, mode, reduce_motion, theme, cx)
}

/// Opens the Control Center popover and blocks until it closes.
///
/// `socket` is the agent socket the window talks to. The palette and the
/// reduced-motion preference start from the environment, the same way the
/// monitor and gallery do.
///
/// # Errors
///
/// Returns `ControlCenterError` when the theme cannot be read, the document
/// does not load, or no window can be opened (for example without a display).
pub fn run_control_center(socket: PathBuf) -> Result<(), ControlCenterError> {
    let mode = detect_system(|key| std::env::var(key).ok());
    let reduce_motion = detect_reduced_motion(|key| std::env::var(key).ok());
    let theme = Theme::load(mode)?;
    let failure: Rc<RefCell<Option<ControlCenterError>>> = Rc::new(RefCell::new(None));
    application().run({
        let failure = Rc::clone(&failure);
        move |cx: &mut App| {
            cx.on_window_closed(|cx, _window| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            if let Err(error) = show(&socket, mode, reduce_motion, &theme, cx) {
                *failure.borrow_mut() = Some(error);
                cx.quit();
                return;
            }
            cx.activate(true);
        }
    });
    failure.borrow_mut().take().map_or(Ok(()), Err)
}
