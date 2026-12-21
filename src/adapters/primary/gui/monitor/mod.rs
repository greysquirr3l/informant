//! The monitor window (`informant monitor`): the CSS-grid shell, the native
//! connection list in a `<gpui-view>` slot, and the inspector.
//!
//! Window class `io.github.greysquirr3l.informant.monitor`, title `Informant`,
//! 1100x900 (see `docs/hyprland.md`). The window process never starts tokio.

mod chart;
mod client;
mod html;
mod list;
mod live;
mod map;
#[cfg(test)]
mod probe;
mod shell;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{App, AppContext as _, Bounds, WindowBounds, WindowOptions, px, size};
use gpui_platform::application;
use sparklemotion::adapters::primary::document::HtmlDocument;

use self::shell::ShellState;
use super::theme::{Theme, ThemeError, ThemeMode, detect_reduced_motion, detect_system};

/// Compositor class of the monitor window.
pub const APP_ID: &str = "io.github.greysquirr3l.informant.monitor";
/// Window title.
pub const WINDOW_TITLE: &str = "Informant";
/// Window width in logical pixels (matches `docs/hyprland.md`).
pub const WINDOW_WIDTH: f32 = 1100.0;
/// Window height in logical pixels (matches `docs/hyprland.md`).
pub const WINDOW_HEIGHT: f32 = 900.0;
/// Why the monitor window could not be shown.
#[derive(Debug, thiserror::Error)]
pub enum MonitorError {
    /// The palette could not be read from `theme.css`.
    #[error("theme: {0}")]
    Theme(#[from] ThemeError),
    /// The monitor page did not load.
    #[error("the monitor page did not load: {0}")]
    Page(String),
    /// The window could not be opened.
    #[error("could not open the monitor window: {0}")]
    Window(String),
}

fn open(
    socket: PathBuf,
    tab: Option<&str>,
    mode: ThemeMode,
    reduce_motion: bool,
    theme: &Theme,
    cx: &mut App,
) -> Result<(), MonitorError> {
    let initial = html::initial_document(mode, reduce_motion);
    let page =
        HtmlDocument::new(&initial, "", cx).map_err(|e| MonitorError::Page(e.to_string()))?;
    let page = cx.new(|_| page);
    let bounds = Bounds::centered(None, size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)), cx);
    let theme = *theme;
    let initial_tab = tab
        .and_then(html::Tab::from_attr)
        .unwrap_or(html::Tab::Connections);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some(APP_ID.to_owned()),
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title(WINDOW_TITLE);
            cx.new(|cx| ShellState::new(page, socket, mode, reduce_motion, &theme, initial_tab, cx))
        },
    )
    .map(drop)
    .map_err(|error| MonitorError::Window(error.to_string()))
}

/// Opens the monitor window and blocks until it closes.
///
/// `socket` is the agent socket the window talks to. The palette and motion
/// preference start from the environment.
///
/// # Errors
///
/// Returns [`MonitorError`] when the theme cannot be read, the document does
/// not load, or no window can be opened (for example without a display).
pub fn run_monitor(socket: PathBuf) -> Result<(), MonitorError> {
    run_monitor_at(socket, None)
}

/// Opens the monitor window on `tab` (one of the transferable tab attribute
/// names, e.g. `rules`) and blocks until it closes.
///
/// # Errors
///
/// Returns [`MonitorError`] when the theme cannot be read, the document does
/// not load, or no window can be opened (for example without a display).
pub fn run_monitor_at(socket: PathBuf, tab: Option<&str>) -> Result<(), MonitorError> {
    let mode = detect_system(|key| std::env::var(key).ok());
    let theme = Theme::load(mode)?;
    let reduce_motion = detect_reduced_motion(|key| std::env::var(key).ok());
    let failure: Rc<RefCell<Option<MonitorError>>> = Rc::new(RefCell::new(None));
    let tab = tab.map(str::to_owned);
    application().run({
        let failure = Rc::clone(&failure);
        move |cx: &mut App| {
            cx.on_window_closed(|cx, _window| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            if let Err(error) = open(socket, tab.as_deref(), mode, reduce_motion, &theme, cx) {
                *failure.borrow_mut() = Some(error);
                cx.quit();
                return;
            }
            cx.activate(true);
        }
    });
    failure.borrow_mut().take().map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_identity_matches_the_desktop_file_convention() {
        assert_eq!(APP_ID, "io.github.greysquirr3l.informant.monitor");
        assert_eq!(WINDOW_TITLE, "Informant");
        assert!((WINDOW_WIDTH - 1100.0).abs() < f32::EPSILON);
        assert!((WINDOW_HEIGHT - 900.0).abs() < f32::EPSILON);
        let entry: fn(PathBuf) -> Result<(), MonitorError> = run_monitor;
        let _ = entry;
    }
}
