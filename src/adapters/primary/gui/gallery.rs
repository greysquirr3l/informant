//! The component gallery window, for visual review.
//!
//! Shows every component in every state. Dark/light and reduced-motion are
//! toggled from Rust through the `<body>` class, the same way the real windows
//! set them.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    App, Bounds, Context, Entity, Hsla, MouseButton, SharedString, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, size,
};
use sparklemotion::adapters::primary::document::{DocumentEvent, HtmlDocument};

use super::assets::gallery_document;
use super::theme::{Theme, ThemeError, ThemeMode, detect_reduced_motion, detect_system};

/// Compositor class of the gallery window (it is a monitor page).
pub const APP_ID: &str = "io.github.greysquirr3l.informant.monitor";
/// Window title.
pub const WINDOW_TITLE: &str = "Informant \u{2014} Component gallery";

/// Why the gallery could not be shown.
#[derive(Debug, thiserror::Error)]
pub enum GalleryError {
    /// The palette could not be read from `theme.css`.
    #[error("theme: {0}")]
    Theme(#[from] ThemeError),
    /// The document engine rejected the page.
    #[error("the gallery page did not load: {0}")]
    Page(String),
    /// The window could not be opened.
    #[error("could not open the gallery window: {0}")]
    Window(String),
    /// A headless render or its PNG output failed.
    #[error("render failed: {0}")]
    Render(String),
}

struct Gallery {
    page: Entity<HtmlDocument>,
    mode: ThemeMode,
    reduce_motion: bool,
    theme: Theme,
    status: SharedString,
}

impl Gallery {
    fn set_body_class(
        &self,
        class: &str,
        on: bool,
        cx: &mut Context<'_, Self>,
    ) -> Result<(), String> {
        let handle = self.page.read(cx).handle();
        handle
            .update(cx, |doc| {
                let Some(body) = doc.query_selector("body")? else {
                    return Ok(());
                };
                doc.toggle_class(body, class, Some(on)).map(drop)
            })
            .map_err(|error| error.to_string())
    }

    fn toggle_theme(&mut self, cx: &mut Context<'_, Self>) {
        let next = self.mode.toggled();
        let result = Theme::load(next)
            .map_err(|error| error.to_string())
            .and_then(|theme| {
                self.set_body_class(self.mode.body_class(), false, cx)?;
                self.set_body_class(next.body_class(), true, cx)?;
                self.theme = theme;
                Ok(())
            });
        self.status = match result {
            Ok(()) => {
                self.mode = next;
                format!("body.{}", next.body_class()).into()
            }
            Err(error) => format!("could not switch theme: {error}").into(),
        };
        cx.notify();
    }

    fn toggle_reduce_motion(&mut self, cx: &mut Context<'_, Self>) {
        let next = !self.reduce_motion;
        self.status = match self.set_body_class("reduce-motion", next, cx) {
            Ok(()) => {
                self.reduce_motion = next;
                if next {
                    "body.reduce-motion on"
                } else {
                    "body.reduce-motion off"
                }
                .into()
            }
            Err(error) => format!("could not change motion: {error}").into(),
        };
        cx.notify();
    }
}

fn button(label: SharedString, theme: &Theme) -> gpui::Div {
    div()
        .px_3()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(Hsla::from(theme.border))
        .bg(Hsla::from(theme.hover))
        .text_color(Hsla::from(theme.text))
        .cursor_pointer()
        .child(label)
}

impl Render for Gallery {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = self.theme;
        let theme_label: SharedString = match self.mode {
            ThemeMode::Dark => "Theme: dark".into(),
            ThemeMode::Light => "Theme: light".into(),
        };
        let motion_label: SharedString = if self.reduce_motion {
            "Reduced motion: on".into()
        } else {
            "Reduced motion: off".into()
        };
        let toolbar = div()
            .id("gallery-toolbar")
            .flex()
            .items_center()
            .gap_2()
            .p_2()
            .bg(Hsla::from(theme.panel))
            .border_b_1()
            .border_color(Hsla::from(theme.border))
            .child(
                button(theme_label, &theme)
                    .id("toggle-theme")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.toggle_theme(cx)),
                    ),
            )
            .child(
                button(motion_label, &theme)
                    .id("toggle-motion")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.toggle_reduce_motion(cx)),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(Hsla::from(theme.muted))
                    .child(self.status.clone()),
            );
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(Hsla::from(theme.surface))
            .child(toolbar)
            .child(div().flex_1().min_w_0().min_h_0().child(self.page.clone()))
    }
}

fn open(cx: &mut App, mode: ThemeMode, reduce_motion: bool) -> Result<(), GalleryError> {
    let theme = Theme::load(mode)?;
    let page = HtmlDocument::new(&gallery_document(mode, reduce_motion), "", cx)
        .map_err(|error| GalleryError::Page(error.to_string()))?;
    let bounds = Bounds::centered(None, size(px(1100.0), px(900.0)), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some(APP_ID.to_owned()),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title(WINDOW_TITLE);
            let page = cx.new(|_| page);
            cx.new(|cx| {
                cx.subscribe(
                    &page,
                    |gallery: &mut Gallery, _, event: &DocumentEvent, cx| {
                        let message = match event {
                            DocumentEvent::ResourceFailed(error) => error.to_string(),
                            DocumentEvent::Failed(error) | DocumentEvent::Warning(error) => {
                                error.clone()
                            }
                            _ => return,
                        };
                        gallery.status = message.into();
                        cx.notify();
                    },
                )
                .detach();
                Gallery {
                    page,
                    mode,
                    reduce_motion,
                    theme,
                    status: SharedString::default(),
                }
            })
        },
    )
    .map(drop)
    .map_err(|error| GalleryError::Window(error.to_string()))
}

/// Opens the component gallery in a native window and blocks until it closes.
///
/// The palette and reduced-motion preference start from the environment
/// (`INFORMANT_THEME`, `GTK_THEME`, `INFORMANT_REDUCE_MOTION`). Both toggles in
/// the toolbar flip a `<body>` class from Rust.
///
/// # Errors
///
/// Returns [`GalleryError`] when the theme cannot be read, the page does not
/// load, or no window can be opened (for example without a display).
pub fn run_gallery() -> Result<(), GalleryError> {
    let mode = detect_system(|key| std::env::var(key).ok());
    let reduce_motion = detect_reduced_motion(|key| std::env::var(key).ok());
    let failure: Rc<RefCell<Option<GalleryError>>> = Rc::new(RefCell::new(None));
    gpui_platform::application().run({
        let failure = Rc::clone(&failure);
        move |cx: &mut App| {
            if let Err(error) = open(cx, mode, reduce_motion) {
                *failure.borrow_mut() = Some(error);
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
        assert!(WINDOW_TITLE.starts_with("Informant"));
        // Opening a window needs a display; this pins the entry point's signature.
        let entry: fn() -> Result<(), GalleryError> = run_gallery;
        let _ = entry;
    }
}
