use std::path::Path;
use std::sync::Arc;

use gpui::{
    AnyWindowHandle, AppContext as _, Context, Entity, HeadlessAppContext, IntoElement, Render,
    Window, div, prelude::*, px, size,
};
use sparklemotion::adapters::primary::document::HtmlDocument;
use sparklemotion::domain::item::DisplayItem;

use super::super::theme::ThemeMode;
use super::view::{self, UiState};
use super::*;
use crate::application::activity_chart::{
    ActivityChart, ActivityHistory, ActivityVm, ChartEvent, ChartNow, Range, WindowTotals,
};
use crate::application::control_center::{
    APP_ROW_CAP, AppUsage, DayTotals, app_rows, initial_span, span_bounds,
};
use crate::application::ipc::{
    BlocklistDto, CountsDto, DeniedDto, ProfileDto, SettingsDto, SnapshotDto, mode,
};
use crate::application::record_event::StoreError;

type R = Result<(), Box<dyn std::error::Error>>;

const NOON: i64 = 1_772_971_200;
const NANOS: i64 = 1_000_000_000;

#[derive(Debug)]
struct FakeHistory {
    samples: Vec<ChartEvent>,
    totals: WindowTotals,
}

impl ActivityHistory for FakeHistory {
    fn samples(
        &self,
        _since_nanos: i64,
        _until_nanos: i64,
        _step_nanos: i64,
    ) -> Result<Vec<ChartEvent>, StoreError> {
        Ok(self.samples.clone())
    }

    fn totals(&self, _since_nanos: i64, _until_nanos: i64) -> Result<WindowTotals, StoreError> {
        Ok(self.totals)
    }
}

fn fixture(denied_open: bool) -> Result<UiState, Box<dyn std::error::Error>> {
    let history = FakeHistory {
        samples: vec![
            ChartEvent {
                at_nanos: (NOON - 300) * NANOS,
                allowed: 2,
                denied: 0,
                silent: 1,
            },
            ChartEvent {
                at_nanos: (NOON - 60) * NANOS,
                allowed: 1,
                denied: 3,
                silent: 0,
            },
        ],
        totals: WindowTotals {
            connections: 7,
            denied: 3,
            dns: 1,
            rule_hits: 2,
        },
    };
    let now = ChartNow::fixed(NOON * NANOS, 0);
    let data = ActivityChart::new(history).load(Range::Hour, &now)?;
    let span = initial_span(data.buckets.len());
    let bounds = span
        .and_then(|(first, last)| span_bounds(&data, first, last))
        .ok_or("missing initial span bounds")?;
    assert!(bounds.1 > bounds.0);
    let apps = app_rows(
        &[
            AppUsage {
                process: "/usr/bin/firefox".to_owned(),
                connections: 12,
                denied: 2,
            },
            AppUsage {
                process: "/usr/bin/curl".to_owned(),
                connections: 3,
                denied: 0,
            },
        ],
        APP_ROW_CAP,
    );
    Ok(UiState {
        snapshot: Some(SnapshotDto {
            mode: mode::ALERT.to_owned(),
            daemon_online: true,
            profile: Some("Office".to_owned()),
            pending: Vec::new(),
            counts: counts(),
            rules: 3,
            settings: SettingsDto::default(),
        }),
        profiles: vec![
            ProfileDto {
                name: "Home".to_owned(),
                rules: Vec::new(),
                active: false,
            },
            ProfileDto {
                name: "Office".to_owned(),
                rules: Vec::new(),
                active: true,
            },
        ],
        blocklists: vec![BlocklistDto {
            name: "ads".to_owned(),
            url: "https://example.com/ads.txt".to_owned(),
            kind: "hosts".to_owned(),
            refresh: "daily".to_owned(),
            last_fetched: None,
            entry_count: 10,
            enabled: true,
        }],
        denied: vec![
            DeniedDto {
                id: 1,
                label: "firefox -> example.com:443".to_owned(),
            },
            DeniedDto {
                id: 2,
                label: "curl -> blocked.test:80".to_owned(),
            },
        ],
        denied_open,
        activity: ActivityVm::Ready(Box::new(data)),
        apps,
        apps_note: None,
        span,
        day: Some(DayTotals {
            connections: 120,
            denied: 7,
            rule_hits: 4,
        }),
        notice: None,
    })
}

fn counts() -> CountsDto {
    CountsDto {
        connections: 1_500,
        allowed: 1_460,
        denied: 40,
    }
}

struct Shell {
    page: Entity<HtmlDocument>,
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size_full().child(self.page.clone())
    }
}

fn painted_text(
    html: &str,
    (width, height): (f32, f32),
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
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
        .open_window(size(px(width), px(height)), move |_, cx| {
            cx.new(|_| Shell { page: shell_page })
        })
        .map_err(|error| error.to_string())?;
    let handle: AnyWindowHandle = window.into();
    cx.simulate_window_scale_factor_change(handle, 1.0);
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

#[test]
fn window_identity_matches_the_desktop_file_convention() {
    assert_eq!(APP_ID, "io.github.greysquirr3l.informant.control-center");
    assert_eq!(WINDOW_TITLE, "Informant Control Center");
    assert!((WINDOW_WIDTH - 360.0).abs() < f32::EPSILON);
    assert!((WINDOW_HEIGHT - 600.0).abs() < f32::EPSILON);
    let entry: fn(PathBuf) -> Result<(), ControlCenterError> = run_control_center;
    let _ = entry;
    let _ = Path::new("");
}

#[test]
fn headless_render_paints_controls_activity_and_denied_rows() -> R {
    let ui = fixture(true)?;
    let html = view::document(&ui, "0.1.0", ThemeMode::Dark, false);
    let painted = painted_text(&html, (360.0, 1200.0))?.join("\n");
    for expected in [
        "Filtering",
        "Sound",
        "Active Profile",
        "Office",
        "Blocklists",
        "On",
        "Activity",
        "firefox",
        "curl",
        "Recently Denied",
        "2",
        "firefox -> example.com:443",
        "curl -> blocked.test:80",
        "Allow once",
        "Allow always",
        "Denied · 24h",
        "Connections",
        "Rule hits",
        "Monitor",
        "Rules",
        "Informant 0.1.0",
    ] {
        assert!(
            painted.contains(expected),
            "missing painted text \"{expected}\" in:\n{painted}"
        );
    }
    assert!(
        painted.contains("11:51 – 12:00") || painted.contains("11:5"),
        "missing selected span label in:\n{painted}"
    );
    Ok(())
}

#[test]
fn closed_denied_list_hides_inline_actions() -> R {
    let ui = fixture(false)?;
    let html = view::document(&ui, "0.1.0", ThemeMode::Dark, true);
    assert!(html.contains("aria-expanded=\"false\""), "{html}");
    assert!(!html.contains("Allow once"), "{html}");
    assert!(!html.contains("Allow always"), "{html}");
    assert!(html.contains("reduce-motion"), "{html}");
    let open = view::render_body(&fixture(true)?, "0.1.0");
    assert!(open.contains("aria-expanded=\"true\""), "{open}");
    assert!(open.contains("data-id=\"1\""), "{open}");
    assert!(open.contains("data-id=\"2\""), "{open}");
    Ok(())
}

#[test]
fn labels_are_escaped_and_initial_controls_are_disabled() -> R {
    let mut ui = fixture(false)?;
    if let Some(profile) = ui.profiles.first_mut() {
        profile.name = "Home & <work>".to_owned();
    }
    if let Some(item) = ui.denied.first_mut() {
        item.label = "\"app\" <img src=x> -> host".to_owned();
    }
    ui.denied_open = true;
    let html = view::render_body(&ui, "0.1.0");
    assert!(html.contains("Home &amp; &lt;work&gt;"), "{html}");
    assert!(
        html.contains("&quot;app&quot; &lt;img src=x&gt; -&gt; host"),
        "{html}"
    );
    assert!(!html.contains("<img src=x>"), "{html}");

    let with_sound = view::render_body(&fixture(false)?, "0.1.0");
    assert!(with_sound.contains("id=\"cc-sound\""), "{with_sound}");
    assert!(
        with_sound.contains("aria-pressed=\"false\""),
        "{with_sound}"
    );
    let mut enabled = fixture(false)?;
    if let Some(snapshot) = enabled.snapshot.as_mut() {
        snapshot.settings.sound_alerts = true;
    }
    let on = view::render_body(&enabled, "0.1.0");
    assert!(
        on.contains("id=\"cc-sound\" class=\"cc-toggle is-on\""),
        "{on}"
    );

    let initial = view::render_body(&UiState::initial(), "0.1.0");
    assert!(initial.contains("Reading history…"), "{initial}");
    assert!(initial.contains("disabled"), "{initial}");
    assert!(initial.matches(" disabled").count() >= 2, "{initial}");
    assert!(initial.contains("Informant 0.1.0"), "{initial}");
    Ok(())
}

#[test]
fn footer_links_settings_and_offers_a_reload_path() -> R {
    let initial = view::render_body(&UiState::initial(), "0.1.0");
    assert!(initial.contains("id=\"cc-retry\""), "{initial}");
    assert!(initial.contains(">Retry</button>"), "{initial}");
    assert!(initial.contains("data-target=\"settings\""), "{initial}");

    let loaded = view::render_body(&fixture(false)?, "0.1.0");
    assert!(loaded.contains("data-target=\"monitor\""), "{loaded}");
    assert!(loaded.contains("data-target=\"rules\""), "{loaded}");
    assert!(loaded.contains("data-target=\"settings\""), "{loaded}");
    assert!(loaded.contains(">Refresh</button>"), "{loaded}");
    Ok(())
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

#[test]
fn close_decisions_follow_escape_and_focus_loss() {
    use crate::application::control_center::{deactivation_closes, key_closes};

    assert!(key_closes("escape"));
    assert!(key_closes("Escape"));
    assert!(!key_closes("enter"));
    assert!(!deactivation_closes(false, true));
    assert!(!deactivation_closes(true, true));
    assert!(deactivation_closes(true, false));
}
