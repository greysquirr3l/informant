//! Offline connection map tab: the bundled Natural Earth land paths,
//! destination markers, home-to-destination arcs and country labels built
//! from the pure map view model.
//!
//! Pure string building: nothing here reads the clock, touches the document
//! or makes a network request.

use std::fmt::Write as _;

use crate::application::connection_map::{
    MAP_HEIGHT, MAP_WIDTH, MapStatus, MapVm, bundled_basemap,
};
use crate::application::connections_vm::count_label;

use super::html::escape;

/// Stylesheet for the map tab (inlined only while the Map tab is active).
pub(super) const CSS: &str = include_str!("../../../../../assets/css/map.css");

/// Placeholder handed to `section` when a render carries no map view model.
pub(super) static EMPTY_MAP: MapVm = MapVm::empty();

/// Past this x the label switches to the left of its marker so long country
/// names are not clipped by the right edge of the map.
const LEFT_LABEL_X: f64 = MAP_WIDTH * 0.72;

/// Render the map tab section.
#[must_use]
pub(super) fn section(vm: &MapVm) -> String {
    let mut out = String::with_capacity(8192);
    out.push_str(r#"<section class="mon-map" id="tab-map" aria-label="Connection map">"#);
    head(&mut out, vm);
    if let Some(banner) = vm.banner() {
        let _ = write!(
            out,
            r#"<p class="map-banner" role="status">{}</p>"#,
            escape(&banner)
        );
    }
    if let Some(hint) = &vm.arcs_hint {
        let _ = write!(out, r#"<p class="map-hint">{}</p>"#, escape(hint));
    }
    canvas(&mut out, vm);
    legend(&mut out);
    if let Some(note) = vm.unmapped_note() {
        let _ = write!(
            out,
            r#"<p class="map-foot map-unmapped">{}</p>"#,
            escape(&note)
        );
    }
    out.push_str(
        r#"<p class="map-foot">Offline basemap: Natural Earth 1:110m Admin 0 Countries (public domain). The map makes no network requests.</p>"#,
    );
    out.push_str("</section>");
    out
}

fn legend(out: &mut String) {
    out.push_str(
        r#"<ul class="map-legend" aria-label="Map legend"><li class="map-legend-item allow"><span class="map-legend-swatch allow" aria-hidden="true"></span>Allowed</li><li class="map-legend-item deny"><span class="map-legend-swatch deny" aria-hidden="true"></span>Denied</li></ul>"#,
    );
}

fn head(out: &mut String, vm: &MapVm) {
    let sub = match &vm.status {
        MapStatus::Loading => "Loading connections",
        MapStatus::CountryUnavailable(_) => "GeoIP unavailable",
        MapStatus::Empty => "No located destinations",
        MapStatus::Ready => "Located destinations",
    };
    let _ = write!(
        out,
        r#"<div class="map-head"><div class="map-head-text"><h2 class="map-title">Connection map</h2><p class="map-sub">{sub}</p></div><p class="map-tally" id="map-tally">{} located · {} denied</p></div>"#,
        count_label(vm.total_located),
        count_label(vm.denied_located)
    );
}

fn canvas(out: &mut String, vm: &MapVm) {
    out.push_str(r#"<div class="map-canvas">"#);
    let _ = write!(
        out,
        r#"<svg class="map-svg" viewBox="0 0 {MAP_WIDTH:.0} {MAP_HEIGHT:.0}" preserveAspectRatio="xMidYMid meet" role="img" aria-label="World map of located connection destinations">"#
    );
    out.push_str(r#"<g class="map-land" aria-hidden="true">"#);
    for shape in bundled_basemap().countries() {
        let _ = write!(out, r#"<path d="{}"/>"#, shape.path);
    }
    out.push_str("</g>");
    arcs(out, vm);
    home(out, vm);
    destinations(out, vm);
    out.push_str("</svg>");
    labels(out, vm);
    out.push_str("</div>");
}

fn arcs(out: &mut String, vm: &MapVm) {
    if vm.arcs.is_empty() {
        return;
    }
    out.push_str(r#"<g class="map-arcs">"#);
    for arc in &vm.arcs {
        let class = if arc.denied {
            "map-arc deny"
        } else {
            "map-arc allow"
        };
        let _ = write!(
            out,
            r#"<path class="{class}" data-code="{}" d="{}" stroke-width="{:.1}"/>"#,
            escape(&arc.code),
            arc.path,
            arc.width
        );
    }
    out.push_str("</g>");
}

fn home(out: &mut String, vm: &MapVm) {
    let Some(home) = vm.home else {
        return;
    };
    let _ = write!(
        out,
        r#"<g class="map-home-mark"><circle class="map-home-ring" cx="{:.1}" cy="{:.1}" r="9"/><circle class="map-home" cx="{:.1}" cy="{:.1}" r="5"/></g>"#,
        home.x, home.y, home.x, home.y
    );
}

fn destinations(out: &mut String, vm: &MapVm) {
    if vm.destinations.is_empty() {
        return;
    }
    out.push_str(r#"<g class="map-dests">"#);
    for dest in &vm.destinations {
        let class = if dest.denied > 0 {
            "map-dot deny"
        } else {
            "map-dot"
        };
        let _ = write!(
            out,
            r#"<circle class="{class}" data-code="{}" cx="{:.1}" cy="{:.1}" r="{:.1}"/>"#,
            escape(&dest.code),
            dest.x,
            dest.y,
            dest.radius
        );
    }
    out.push_str("</g>");
}

fn labels(out: &mut String, vm: &MapVm) {
    if vm.destinations.is_empty() && vm.home.is_none() {
        return;
    }
    out.push_str(r#"<div class="map-labels">"#);
    if let Some(home) = vm.home {
        label(out, home.x, home.y, "Home", "map-label home");
    }
    for dest in &vm.destinations {
        label(out, dest.x, dest.y, &dest.label, "map-label");
    }
    out.push_str("</div>");
}

fn label(out: &mut String, x: f64, y: f64, text: &str, class: &str) {
    let x_pct = (x / MAP_WIDTH * 100.0).clamp(0.0, 100.0);
    let y_pct = (y / MAP_HEIGHT * 100.0).clamp(0.0, 100.0);
    let text = escape(text);
    if x > LEFT_LABEL_X {
        let right = 100.0 - x_pct;
        let _ = write!(
            out,
            r#"<span class="{class} left" style="right:{right:.1}%;top:{y_pct:.1}%">{text}</span>"#
        );
    } else {
        let _ = write!(
            out,
            r#"<span class="{class}" style="left:{x_pct:.1}%;top:{y_pct:.1}%">{text}</span>"#
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use gpui::{
        AnyWindowHandle, AppContext as _, Context, Entity, HeadlessAppContext, IntoElement, Render,
        Window, div, prelude::*, px, size,
    };
    use sparklemotion::adapters::primary::document::HtmlDocument;
    use sparklemotion::domain::item::DisplayItem;

    use super::super::chart;
    use super::super::html::{self, DaemonState, ShellRender, Tab};
    use super::*;
    use crate::adapters::primary::gui::theme::ThemeMode;
    use crate::application::connection_map::{BASEMAP_DATA, MapArcVm, MapDestinationVm, MapHomeVm};
    use crate::application::connections_vm::ConnectionsVm;
    use crate::application::country_lookup::CountryAvailability;

    type R<T = ()> = Result<T, Box<dyn std::error::Error>>;

    struct TestShell {
        page: Entity<HtmlDocument>,
    }

    impl Render for TestShell {
        fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
            div().size_full().child(self.page.clone())
        }
    }

    fn sample_vm() -> MapVm {
        MapVm {
            status: MapStatus::Ready,
            home: Some(MapHomeVm { x: 540.0, y: 120.0 }),
            destinations: vec![
                MapDestinationVm {
                    code: "DE".to_owned(),
                    name: "Germany".to_owned(),
                    label: "Germany · 1,200".to_owned(),
                    x: 528.0,
                    y: 108.0,
                    total: 1200,
                    denied: 0,
                    radius: 7.0,
                },
                MapDestinationVm {
                    code: "JP".to_owned(),
                    name: "Japan".to_owned(),
                    label: "Japan <&> · 3".to_owned(),
                    x: 880.0,
                    y: 150.0,
                    total: 3,
                    denied: 2,
                    radius: 3.0,
                },
            ],
            arcs: vec![
                MapArcVm {
                    code: "DE".to_owned(),
                    path: "M 540.0 120.0 Q 534.0 80.0 528.0 108.0".to_owned(),
                    width: 6.0,
                    denied: false,
                },
                MapArcVm {
                    code: "JP".to_owned(),
                    path: "M 540.0 120.0 Q 710.0 50.0 880.0 150.0".to_owned(),
                    width: 1.2,
                    denied: true,
                },
            ],
            total_located: 1203,
            denied_located: 2,
            unmapped: 0,
            arcs_hint: None,
        }
    }

    fn connections_view<'a>(
        connections: &'a ConnectionsVm,
        country: &'a CountryAvailability,
    ) -> ShellRender<'a> {
        ShellRender {
            tab: Tab::Connections,
            daemon: DaemonState::Live,
            dropped_events: 0,
            mode: crate::application::ipc::mode::ALERT,
            vm: connections,
            inspector: None,
            editing_rule: None,
            editing_description: "",
            country,
            history_more: false,
            loading: false,
            note: None,
            activity: chart::loading_render(),
            map: None,
        }
    }

    fn map_view<'a>(
        vm: &'a MapVm,
        connections: &'a ConnectionsVm,
        country: &'a CountryAvailability,
    ) -> ShellRender<'a> {
        ShellRender {
            tab: Tab::Map,
            map: Some(vm),
            ..connections_view(connections, country)
        }
    }

    fn headless_cx() -> HeadlessAppContext {
        let text_system: Arc<dyn gpui::PlatformTextSystem> =
            Arc::new(gpui_wgpu::CosmicTextSystem::new("IBM Plex Sans"));
        HeadlessAppContext::with_platform(
            text_system,
            Arc::new(()),
            gpui_platform::current_headless_renderer,
        )
    }

    fn open_page(
        cx: &mut HeadlessAppContext,
        html: &str,
        width: f32,
        height: f32,
    ) -> R<(Entity<HtmlDocument>, AnyWindowHandle)> {
        let page = cx
            .update(|cx| HtmlDocument::new(html, "", cx))
            .map_err(|error| error.to_string())?;
        let page = cx.update(|cx| cx.new(|_| page));
        let shell_page = page.clone();
        let window = cx
            .open_window(size(px(width), px(height)), move |_, cx| {
                cx.new(|_| TestShell { page: shell_page })
            })
            .map_err(|error| error.to_string())?;
        let handle: AnyWindowHandle = window.into();
        cx.simulate_window_scale_factor_change(handle, 1.0);
        Ok((page, handle))
    }

    fn refresh_until_parked(cx: &mut HeadlessAppContext, handle: AnyWindowHandle) -> R {
        cx.update_window(handle, |_, window, _| window.refresh())
            .map_err(|error| error.to_string())?;
        cx.run_until_parked();
        Ok(())
    }

    fn refresh_frames(cx: &mut HeadlessAppContext, handle: AnyWindowHandle, frames: u32) -> R<f64> {
        let start = Instant::now();
        for _ in 0..frames {
            refresh_until_parked(cx, handle)?;
        }
        Ok(start.elapsed().as_secs_f64() * 1000.0 / f64::from(frames))
    }

    fn painted_texts(cx: &mut HeadlessAppContext, page: &Entity<HtmlDocument>) -> R<Vec<String>> {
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
    fn section_paints_basemap_markers_arcs_and_labels() {
        let vm = sample_vm();
        let html = section(&vm);
        assert!(
            html.starts_with(r#"<section class="mon-map" id="tab-map""#),
            "{html}"
        );
        assert_eq!(
            html.matches(r#"<path d=""#).count(),
            bundled_basemap().len(),
            "one land path per basemap country"
        );
        assert!(
            bundled_basemap().len() > 100,
            "bundled basemap is populated"
        );
        assert!(
            html.contains(r#"<path class="map-arc allow" data-code="DE""#),
            "{html}"
        );
        assert!(html.contains(r#"stroke-width="6.0""#), "{html}");
        assert!(
            html.contains(r#"<path class="map-arc deny" data-code="JP""#),
            "{html}"
        );
        assert!(html.contains(r#"stroke-width="1.2""#), "{html}");
        assert!(
            html.contains(r#"<circle class="map-dot" data-code="DE""#),
            "{html}"
        );
        assert!(
            html.contains(r#"<circle class="map-dot deny" data-code="JP""#),
            "{html}"
        );
        assert!(html.contains(r#"<circle class="map-home""#), "{html}");
        assert!(
            html.contains(
                r#"<span class="map-label home" style="left:54.0%;top:24.0%">Home</span>"#
            ),
            "{html}"
        );
        assert!(
            html.contains(
                r#"<span class="map-label" style="left:52.8%;top:21.6%">Germany · 1,200</span>"#
            ),
            "{html}"
        );
        assert!(
            html.contains("Japan &lt;&amp;&gt; · 3"),
            "labels are escaped: {html}"
        );
        assert!(
            html.contains(r#"style="right:12.0%;top:30.0%""#),
            "labels near the right edge sit left of the marker: {html}"
        );
        assert!(html.contains("1,203 located · 2 denied"), "{html}");
        assert!(html.contains("no network requests"), "{html}");
        assert!(!html.contains("map-unmapped"), "{html}");
    }

    #[test]
    fn map_section_has_a_text_legend_for_allowed_and_denied() {
        let html = section(&sample_vm());
        assert!(
            html.contains(r#"<ul class="map-legend" aria-label="Map legend">"#),
            "{html}"
        );
        assert!(
            html.contains(
                r#"<li class="map-legend-item allow"><span class="map-legend-swatch allow" aria-hidden="true"></span>Allowed</li>"#
            ),
            "allowed category is named in text: {html}"
        );
        assert!(
            html.contains(
                r#"<li class="map-legend-item deny"><span class="map-legend-swatch deny" aria-hidden="true"></span>Denied</li>"#
            ),
            "denied category is named in text: {html}"
        );
        assert!(!html.contains("<button"), "legend is static: {html}");
        assert!(
            CSS.contains(".map-legend-swatch.allow { background: var(--accent); }"),
            "legend swatch uses the allowed arc token"
        );
        assert!(
            CSS.contains(".map-legend-swatch.deny { background: var(--deny); }"),
            "legend swatch uses the denied arc token"
        );
    }

    #[test]
    fn section_reports_connections_that_could_not_be_placed() {
        let mut vm = sample_vm();
        vm.unmapped = 2;
        let html = section(&vm);
        assert!(
            html.contains(
                r#"<p class="map-foot map-unmapped">2 connections could not be placed: unknown or unmapped country (no basemap shape for the GeoIP code).</p>"#
            ),
            "{html}"
        );
        assert!(html.contains("no network requests"), "{html}");
        let placed = section(&sample_vm());
        assert!(
            !placed.contains("map-unmapped"),
            "no unplaced note when every connection is placed: {placed}"
        );
    }

    #[test]
    fn unavailable_and_empty_states_explain_what_is_missing() {
        let unavailable = MapVm {
            status: MapStatus::CountryUnavailable(
                "Map markers need a GeoIP country database. Set the database path in Settings."
                    .to_owned(),
            ),
            ..MapVm::empty()
        };
        let html = section(&unavailable);
        assert!(
            html.contains(
                r#"<p class="map-banner" role="status">Map markers need a GeoIP country database. Set the database path in Settings.</p>"#
            ),
            "{html}"
        );
        assert!(html.contains("GeoIP unavailable"), "{html}");
        assert!(
            !html.contains(r#"class="map-dot"#),
            "no markers without geoip: {html}"
        );
        assert!(
            !html.contains(r#"class="map-arc"#),
            "no arcs without geoip: {html}"
        );
        assert_eq!(
            html.matches(r#"<path d=""#).count(),
            bundled_basemap().len(),
            "the basemap is still painted"
        );

        let empty = MapVm {
            status: MapStatus::Empty,
            arcs_hint: Some("Set a home location in Settings.".to_owned()),
            ..MapVm::empty()
        };
        let html = section(&empty);
        assert!(html.contains("No located connections yet."), "{html}");
        assert!(
            html.contains(r#"<p class="map-hint">Set a home location in Settings.</p>"#),
            "{html}"
        );
        assert!(
            !html.contains("map-labels"),
            "no labels without places: {html}"
        );

        let empty_with_home = MapVm {
            status: MapStatus::Empty,
            home: Some(MapHomeVm { x: 540.0, y: 120.0 }),
            arcs_hint: None,
            ..MapVm::empty()
        };
        let html = section(&empty_with_home);
        assert!(
            !html.contains(r#"<p class="map-hint">"#),
            "no home hint when a home pin exists: {html}"
        );
    }

    #[test]
    fn markers_without_home_paint_no_arcs() {
        let mut vm = sample_vm();
        vm.home = None;
        vm.arcs.clear();
        vm.arcs_hint = Some("Set a home location in Settings.".to_owned());
        let html = section(&vm);
        assert!(!html.contains("map-arc"), "{html}");
        assert!(html.contains(r#"<circle class="map-dot""#), "{html}");
        assert!(html.contains(r#"<p class="map-hint">"#), "{html}");
        assert!(!html.contains("map-home"), "{html}");
    }

    #[test]
    fn map_tab_document_paints_labels_headless() -> R {
        let vm = sample_vm();
        let connections = ConnectionsVm::default();
        let country = CountryAvailability::Available;
        let view = map_view(&vm, &connections, &country);
        let html = html::document(&view, ThemeMode::Dark, false);
        assert!(
            html.contains(".mon-map {"),
            "map CSS is inlined for the Map tab"
        );
        assert!(html.contains("map-arc deny"), "{html}");

        let mut cx = headless_cx();
        let (page, handle) = open_page(&mut cx, &html, 1100.0, 900.0)?;
        for _ in 0..3 {
            refresh_until_parked(&mut cx, handle)?;
        }
        let texts = painted_texts(&mut cx, &page)?;
        let joined = texts.join("\n");
        for needle in [
            "Connection map",
            "Located destinations",
            "1,203 located · 2 denied",
            "Germany · 1,200",
            "Japan <&> · 3",
            "Home",
        ] {
            assert!(
                joined.contains(needle),
                "painted text missing {needle:?}: {joined}"
            );
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "measurement probe; run with --ignored --nocapture"]
    fn map_tab_cost_probe() -> R {
        fn rss_kb() -> Option<u64> {
            let status = std::fs::read_to_string("/proc/self/status").ok()?;
            status
                .lines()
                .find_map(|line| line.strip_prefix("VmRSS:"))
                .and_then(|rest| rest.trim().trim_end_matches(" kB").parse::<u64>().ok())
        }

        let rss_start = rss_kb();
        let basemap = bundled_basemap();
        let rss_parsed = rss_kb();
        let vm = sample_vm();
        let connections = ConnectionsVm::default();
        let country = CountryAvailability::Available;
        let connections_render = connections_view(&connections, &country);
        let docs = 20_u32;
        let base_start = Instant::now();
        let mut base_html = String::new();
        for _ in 0..docs {
            base_html = html::document(&connections_render, ThemeMode::Dark, false);
        }
        let base_doc_avg_ms = base_start.elapsed().as_secs_f64() * 1000.0 / f64::from(docs);
        let base_html_bytes = base_html.len();
        let map_render = map_view(&vm, &connections, &country);
        let map_start = Instant::now();
        let mut map_html = String::new();
        for _ in 0..docs {
            map_html = html::document(&map_render, ThemeMode::Dark, false);
        }
        let map_doc_avg_ms = map_start.elapsed().as_secs_f64() * 1000.0 / f64::from(docs);
        let map_html_bytes = map_html.len();
        assert!(map_html.contains(".mon-map {"));

        let mut cx = headless_cx();
        let parse_start = Instant::now();
        let (page, handle) = open_page(&mut cx, &base_html, 1100.0, 900.0)?;
        let base_parse_ms = parse_start.elapsed().as_secs_f64() * 1000.0;
        for _ in 0..2 {
            refresh_until_parked(&mut cx, handle)?;
        }
        let rss_baseline = rss_kb();
        let frames = 30_u32;
        let base_frame_avg_ms = refresh_frames(&mut cx, handle, frames)?;
        let swap_start = Instant::now();
        cx.update(|cx| page.update(cx, |doc, cx| doc.set_html(&map_html, cx)))
            .map_err(|error| error.to_string())?;
        let map_set_html_ms = swap_start.elapsed().as_secs_f64() * 1000.0;
        refresh_until_parked(&mut cx, handle)?;
        let rss_map_painted = rss_kb();
        let map_frame_avg_ms = refresh_frames(&mut cx, handle, frames)?;
        println!(
            "map probe: basemap_bytes={} countries={} html_bytes base={} map={} document_build_avg_ms base={base_doc_avg_ms:.3} map={map_doc_avg_ms:.3} html_parse_ms base={base_parse_ms:.3} map_set_html={map_set_html_ms:.3} refresh_frame_avg_ms base={base_frame_avg_ms:.3} map={map_frame_avg_ms:.3} frames={frames}",
            BASEMAP_DATA.len(),
            basemap.len(),
            base_html_bytes,
            map_html_bytes,
        );
        println!(
            "map probe rss_kb: start={rss_start:?} after_basemap_parse={rss_parsed:?} after_baseline_paint={rss_baseline:?} after_map_paint={rss_map_painted:?}"
        );
        Ok(())
    }
}
