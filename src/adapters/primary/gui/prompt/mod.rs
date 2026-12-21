//! The detailed connection alert window (`informant prompt <id>`).
//!
//! The window process never starts tokio: the view is fetched once by the CLI
//! entry point and kept fresh by blocking `AgentClient` calls on GPUI's
//! background executor. Every label, option and default painted comes from the
//! domain `PromptView`.
//!
//! Window class `io.github.greysquirr3l.informant.prompt`; Hyprland rule:
//! `windowrule float, class:^(io\.github\.greysquirr3l\.informant\.prompt)$`.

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
use crate::domain::prompt::PromptView;

/// Compositor class of the prompt window.
pub const APP_ID: &str = "io.github.greysquirr3l.informant.prompt";
/// Window width in logical pixels.
pub const WINDOW_WIDTH: f32 = 440.0;
/// Window height in logical pixels.
pub const WINDOW_HEIGHT: f32 = 300.0;

/// The window title for a prompt: `Informant — <app>`.
#[must_use]
pub fn window_title(view: &PromptView) -> String {
    format!("Informant \u{2014} {}", view.app_name)
}

/// Why the prompt window could not be shown.
#[derive(Debug, thiserror::Error)]
pub enum PromptError {
    /// The palette could not be read from `theme.css`.
    #[error("theme: {0}")]
    Theme(#[from] ThemeError),
    /// The document engine rejected the prompt page.
    #[error("the prompt page did not load: {0}")]
    Page(String),
    /// The window could not be opened.
    #[error("could not open the prompt window: {0}")]
    Window(String),
}

fn show(
    view: Box<PromptView>,
    socket: &Path,
    mode: ThemeMode,
    reduce_motion: bool,
    theme: &Theme,
    cx: &mut App,
) -> Result<(), PromptError> {
    window::open(view, socket, mode, reduce_motion, theme, cx)
}

/// Opens the prompt window for `view` and blocks until it closes.
///
/// `socket` is the agent socket the window talks to. The palette and the
/// reduced-motion preference start from the environment, the same way the
/// gallery does.
///
/// # Errors
///
/// Returns `PromptError` when the theme cannot be read, the document does not
/// load, or no window can be opened (for example without a display).
pub fn run_prompt(view: &PromptView, socket: &Path) -> Result<(), PromptError> {
    let mode = detect_system(|key| std::env::var(key).ok());
    let reduce_motion = detect_reduced_motion(|key| std::env::var(key).ok());
    let theme = Theme::load(mode)?;
    let owned = view.clone();
    let failure: Rc<RefCell<Option<PromptError>>> = Rc::new(RefCell::new(None));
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
            if let Err(error) = show(Box::new(owned), &socket, mode, reduce_motion, &theme, cx) {
                *failure.borrow_mut() = Some(error);
                cx.quit();
                return;
            }
            cx.activate(true);
        }
    });
    failure.borrow_mut().take().map_or(Ok(()), Err)
}
