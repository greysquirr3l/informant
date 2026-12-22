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
use super::splash::{self, SplashPreference};
use super::theme::{Theme, ThemeError, ThemeMode, detect_reduced_motion, detect_system};
use crate::adapters::secondary::config_file::{self, ConfigFile};
use crate::application::settings::SettingsStore;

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
    show_splash: bool,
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
            cx.new(|cx| {
                ShellState::new(
                    page,
                    socket,
                    mode,
                    reduce_motion,
                    show_splash,
                    &theme,
                    initial_tab,
                    cx,
                )
            })
        },
    )
    .map(drop)
    .map_err(|error| MonitorError::Window(error.to_string()))
}

/// Whether the shared settings allow the launch splash (on by default).
///
/// Reads the single boolean through the T33 settings surface
/// (`ConfigFile::load_settings` -> `Settings.splash`). A missing or unreadable
/// settings file keeps the default so a config error never blocks the monitor
/// from opening.
fn splash_enabled(lookup: &impl Fn(&str) -> Option<String>) -> bool {
    let Some(path) = config_file::default_path(|key| lookup(key)) else {
        return true;
    };
    match ConfigFile::new(path).and_then(|file| file.load_settings()) {
        Ok(settings) => settings.splash,
        Err(error) => {
            tracing::debug!(%error, "could not read the splash setting; using the default");
            true
        }
    }
}

/// Opens the monitor window and blocks until it closes.
///
/// # Errors
///
/// Returns [`MonitorError`] when the theme cannot be read, the document does
/// not load, or no window can be opened (for example without a display).
pub fn run_monitor(socket: PathBuf) -> Result<(), MonitorError> {
    run_monitor_at(socket, None, false)
}

/// Opens the monitor window on `tab` (one of the transferable tab attribute
/// names, e.g. `rules`) and blocks until it closes.
///
/// `deep_link` is true when the window was opened from a notification or tray
/// deep link, which skips the launch splash. The palette and motion preference
/// start from the shared settings (environment fallback).
///
/// # Errors
///
/// Returns [`MonitorError`] when the theme cannot be read, the document does
/// not load, or no window can be opened (for example without a display).
pub fn run_monitor_at(
    socket: PathBuf,
    tab: Option<&str>,
    deep_link: bool,
) -> Result<(), MonitorError> {
    let lookup = |key: &str| std::env::var(key).ok();
    let mode = detect_system(lookup);
    let theme = Theme::load(mode)?;
    let reduce_motion = detect_reduced_motion(lookup);
    let show_splash = splash::should_show_splash(SplashPreference {
        reduced_motion: reduce_motion,
        splash_enabled: splash_enabled(&lookup),
        deep_link,
    });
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
            if let Err(error) = open(
                socket,
                tab.as_deref(),
                mode,
                reduce_motion,
                show_splash,
                &theme,
                cx,
            ) {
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

    #[test]
    fn splash_setting_comes_from_the_shared_settings() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let file = ConfigFile::new(tmp.path().join("informant").join("config.toml"))?;
        file.save_settings(&crate::application::settings::Settings {
            splash: false,
            ..crate::application::settings::Settings::default()
        })?;
        let base = tmp.path().to_string_lossy().into_owned();
        let lookup = |key: &str| (key == "XDG_CONFIG_HOME").then(|| base.clone());
        assert!(!splash_enabled(&lookup), "splash = false skips it");

        let empty = tempfile::tempdir()?;
        let empty_base = empty.path().to_string_lossy().into_owned();
        let missing = |key: &str| (key == "XDG_CONFIG_HOME").then(|| empty_base.clone());
        assert!(splash_enabled(&missing), "a missing file defaults to on");
        assert!(
            splash_enabled(&|_: &str| None),
            "no config path defaults to on"
        );
        Ok(())
    }
}
