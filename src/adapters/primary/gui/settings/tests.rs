//! Document and guard tests for the settings window.

use std::sync::Arc;

use gpui::{
    AnyWindowHandle, AppContext as _, Context, Entity, HeadlessAppContext, IntoElement, Render,
    Window, div, prelude::*, px, size,
};
use sparklemotion::adapters::primary::document::HtmlDocument;
use sparklemotion::domain::item::DisplayItem;

use super::view;
use crate::application::settings::Settings;
use crate::application::settings_view::Control;

type R = Result<(), Box<dyn std::error::Error>>;

struct Shell {
    page: Entity<HtmlDocument>,
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size_full().child(self.page.clone())
    }
}

fn painted_texts(
    cx: &mut HeadlessAppContext,
    handle: AnyWindowHandle,
    page: &Entity<HtmlDocument>,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    for _ in 0..3 {
        cx.update_window(handle, |_, window, _| window.refresh())
            .map_err(|error| error.to_string())?;
        cx.run_until_parked();
    }
    let texts = cx
        .update(|cx| {
            let doc = page.read(cx).handle();
            let frame = doc.frame(cx)?;
            let mut texts: Vec<String> = Vec::new();
            for item in frame.flat.items() {
                if let DisplayItem::GlyphRun(run) = item
                    && let Ok(text) = doc.read(cx, |doc| doc.text_content(run.node))
                {
                    let text = text.trim().to_owned();
                    if !text.is_empty() && !texts.contains(&text) {
                        texts.push(text);
                    }
                }
            }
            Some(texts)
        })
        .ok_or("no painted frame")?;
    Ok(texts)
}

/// Paint the settings document in a tall headless window so every card fits.
fn painted_text(html: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let text_system: Arc<dyn gpui::PlatformTextSystem> =
        Arc::new(gpui_wgpu::CosmicTextSystem::new("IBM Plex Sans"));
    let mut cx = HeadlessAppContext::with_platform(
        text_system,
        Arc::new(()),
        gpui_platform::current_headless_renderer,
    );
    let page = cx
        .update(|cx| HtmlDocument::new(html, "", cx))
        .map_err(|error| error.to_string())?;
    let page = cx.update(|cx| cx.new(|_| page));
    let shell_page = page.clone();
    let window = cx
        .open_window(size(px(760.0), px(2200.0)), move |_, cx| {
            cx.new(|_| Shell { page: shell_page })
        })
        .map_err(|error| error.to_string())?;
    let handle: AnyWindowHandle = window.into();
    cx.simulate_window_scale_factor_change(handle, 1.0);
    painted_texts(&mut cx, handle, &page)
}

#[test]
fn settings_document_paints_every_section_and_control_label() -> R {
    let html = view::document(
        &Settings::default(),
        true,
        None,
        1_700_000_000,
        crate::adapters::primary::gui::theme::ThemeMode::Dark,
        false,
    );
    let texts = painted_text(&html)?;
    let joined = texts.join("\n");
    for label in [
        "Settings",
        "Filtering",
        "Mode",
        "Alert",
        "Silent allow",
        "Silent deny",
        "Deny all",
        "Pause filtering",
        "Prompts",
        "Prompt timeout",
        "Sounds",
        "Sound alerts",
        "Sound events",
        "Tone",
        "Chime",
        "Blip",
        "History",
        "Maximum rows",
        "Maximum age",
        "Blocklists",
        "Default refresh cadence",
        "GeoIP",
        "Database path",
        "Map",
        "Home latitude",
        "Home longitude",
        "Appearance",
        "Theme",
        "Reduce motion",
        "Start-up splash",
        "Save",
    ] {
        assert!(
            joined.contains(label),
            "missing painted label {label:?} in {joined}"
        );
    }
    Ok(())
}

#[test]
fn render_body_covers_every_control() {
    let body = view::render_body(&Settings::default(), false, None, 0);
    // One selector per Control variant; adding a Control must extend this list
    // and its markup in view.rs.
    let selectors = [
        "data-mode=",
        "data-minutes=",
        "name=\"geoip_database\"",
        "name=\"map_home_lat\"",
        "name=\"map_home_lon\"",
        "data-splash=",
        "data-theme=",
        "data-reduce-motion=",
        "name=\"prompt_timeout_secs\"",
        "name=\"history_max_rows\"",
        "name=\"history_max_age_days\"",
        "data-refresh=",
        "data-sound-alerts=",
        "data-sound-event=",
        "data-tone=",
    ];
    assert_eq!(selectors.len(), Control::ALL.len());
    for selector in selectors {
        assert!(body.contains(selector), "missing control {selector}");
    }
    assert!(
        body.contains("built without GeoIP support"),
        "the geoip-off build must say the path is unused"
    );
    let with_geoip = view::render_body(&Settings::default(), true, None, 0);
    assert!(!with_geoip.contains("built without GeoIP support"));
}

#[test]
fn notice_is_escaped_and_pause_status_reads_the_resume_time() {
    let body = view::render_body(&Settings::default(), true, Some("<bad>"), 0);
    assert!(body.contains("&lt;bad&gt;"));
    assert!(!body.contains("<bad>"));
    let active = view::pause_status(&Settings::default(), 100);
    assert_eq!(active, "Filtering is active.");
    let paused = Settings {
        resume_filtering_at: Some(100 + 3_600),
        ..Settings::default()
    };
    assert!(view::pause_status(&paused, 100).contains("resumes in 60 min"));
    let due = Settings {
        resume_filtering_at: Some(50),
        ..Settings::default()
    };
    assert!(view::pause_status(&due, 100).contains("resume time has passed"));
}

#[test]
fn window_sources_never_reference_tokio() {
    for (name, source) in [
        ("mod.rs", include_str!("mod.rs")),
        ("window.rs", include_str!("window.rs")),
        ("client.rs", include_str!("client.rs")),
        ("view.rs", include_str!("view.rs")),
    ] {
        assert!(
            !source.contains("tokio"),
            "{name} must stay free of an async runtime; updates run on the GPUI executor"
        );
    }
}
