//! Offscreen gallery rendering for tests and visual review. Uses gpui's
//! test-support headless renderer, so it exists only in test builds.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyWindowHandle, AppContext as _, Context, Entity, HeadlessAppContext, IntoElement, Render,
    Window, div, prelude::*, px, size,
};
use sparklemotion::adapters::primary::document::HtmlDocument;

use super::assets::gallery_document;
use super::gallery::GalleryError;
use super::theme::ThemeMode;

struct Shell {
    page: Entity<HtmlDocument>,
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size_full().child(self.page.clone())
    }
}

fn render_error(what: &str, error: impl std::fmt::Display) -> GalleryError {
    GalleryError::Render(format!("{what}: {error}"))
}

/// Renders the gallery offscreen at `size` (logical px) and writes a PNG to `path`.
///
/// The first split-button menu is opened so the popover surface shows up.
///
/// # Errors
///
/// Returns [`GalleryError::Render`] when the page, window, screenshot or file
/// write fails.
pub(super) fn render_gallery_png(
    path: &Path,
    (width, height): (f32, f32),
    mode: ThemeMode,
    reduce_motion: bool,
) -> Result<(), GalleryError> {
    let text_system: Arc<dyn gpui::PlatformTextSystem> =
        Arc::new(gpui_wgpu::CosmicTextSystem::new("IBM Plex Sans"));
    let mut cx = HeadlessAppContext::with_platform(
        text_system,
        Arc::new(()),
        gpui_platform::current_headless_renderer,
    );
    let html = gallery_document(mode, reduce_motion);
    let page = cx
        .update(|cx| HtmlDocument::new(&html, "", cx))
        .map_err(|e| render_error("page", e))?;
    let page = cx.update(|cx| cx.new(|_| page));
    let shell_page = page.clone();
    let window = cx
        .open_window(size(px(width), px(height)), move |_, cx| {
            cx.new(|_| Shell { page: shell_page })
        })
        .map_err(|e| render_error("window", e))?;
    let handle: AnyWindowHandle = window.into();
    cx.simulate_window_scale_factor_change(handle, 1.0);
    let frame = |cx: &mut HeadlessAppContext| -> Result<(), GalleryError> {
        cx.update_window(handle, |_, w, _| w.refresh())
            .map_err(|e| render_error("refresh", e))?;
        cx.run_until_parked();
        Ok(())
    };
    for _ in 0..3 {
        frame(&mut cx)?;
    }
    let opened = cx.update(|c| {
        let doc = page.read(c).handle();
        let node = doc
            .read(c, |d| d.query_selector("#menu-allow"))
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "no #menu-allow".to_owned())?;
        page.update(c, |p, c| p.show_popover(node, c))
            .map_err(|e| e.to_string())
    });
    opened.map_err(|e| render_error("popover", e))?;
    // Run past every transition (the longest is 0.4 s plus stagger) so the shot is settled.
    for _ in 0..40 {
        cx.advance_clock(Duration::from_millis(16));
        frame(&mut cx)?;
    }
    let image = cx
        .capture_screenshot(handle)
        .map_err(|e| render_error("screenshot", e))?;
    image.save(path).map_err(|e| render_error("png", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn luma_stats(path: &Path) -> Result<(f64, f64), Box<dyn std::error::Error>> {
        let image = image::open(path)?.to_luma8();
        let count = f64::from(u32::try_from(image.as_raw().len())?);
        let mean = image.as_raw().iter().map(|&v| f64::from(v)).sum::<f64>() / count;
        let variance = image
            .as_raw()
            .iter()
            .map(|&v| (f64::from(v) - mean).powi(2))
            .sum::<f64>()
            / count;
        Ok((mean, variance))
    }

    #[test]
    fn light_and_dark_galleries_render_and_differ() -> R {
        // One directory per process: two concurrent test runs (or two
        // feature configurations) must never read each other's PNGs.
        let dir = std::env::var_os("INFORMANT_GALLERY_OUT").map_or_else(
            || std::env::temp_dir().join(format!("informant-gallery-{}", std::process::id())),
            Into::into,
        );
        std::fs::create_dir_all(&dir)?;
        let dark = dir.join("gallery-dark.png");
        let light = dir.join("gallery-light.png");
        render_gallery_png(&dark, (1100.0, 2300.0), ThemeMode::Dark, false)?;
        render_gallery_png(&light, (1100.0, 2300.0), ThemeMode::Light, true)?;
        let (dark_mean, dark_var) = luma_stats(&dark)?;
        let (light_mean, light_var) = luma_stats(&light)?;
        assert!(
            dark_var > 50.0,
            "dark gallery looks blank (variance {dark_var})"
        );
        assert!(
            light_var > 50.0,
            "light gallery looks blank (variance {light_var})"
        );
        assert!(
            light_mean > dark_mean + 40.0,
            "light ({light_mean}) should be much brighter than dark ({dark_mean})"
        );
        Ok(())
    }
}
