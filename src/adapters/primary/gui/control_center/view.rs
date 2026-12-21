//! Pure HTML for the Control Center popover.
//!
//! Every label, count and bar width comes from the application view model or
//! the agent DTOs; this module only escapes strings and places them in the
//! document. Nothing here reads a clock or touches I/O.

use std::fmt::Write as _;

use crate::application::activity_chart::{ActivityData, ActivityVm, Bucket, SelectionVm};
use crate::application::control_center::{
    AppRowVm, DayTotals, active_profile_label, blocklist_toggle, denied_badge_label, filter_toggle,
    profile_rows, sound_toggle, tiles_vm, version_label,
};
use crate::application::ipc::{BlocklistDto, DeniedDto, ProfileDto, SnapshotDto, mode};

use super::super::assets::control_center_document;
use super::super::theme::ThemeMode;

/// Width of the SVG view box; heights share the same logical units.
const VIEW_W: u64 = 1000;
/// Height of the SVG view box.
const VIEW_H: u64 = 140;
/// Y of the centre axis: allowed and silent stack above, denied below.
const AXIS_Y: u64 = 70;
/// Tallest a bar stack may grow from the axis.
const HALF_H: u64 = 62;
/// Widest a single bar may be drawn.
const MAX_BAR_W: u64 = 64;

const SYMBOLS: &str = "<svg width=\"0\" height=\"0\" style=\"position:absolute\" aria-hidden=\"true\">\
<symbol id=\"cc-filter\" viewBox=\"0 0 24 24\"><path d=\"M4 5h16l-6 8v6l-4-2v-4z\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/></symbol>\
<symbol id=\"cc-block\" viewBox=\"0 0 24 24\"><path d=\"M12 3l7 3v5c0 4.5-3 8-7 10-4-2-7-5.5-7-10V6z\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linejoin=\"round\"/><path d=\"M9 12h6\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\"/></symbol>\
<symbol id=\"cc-chev\" viewBox=\"0 0 24 24\"><path d=\"M6 9l6 6 6-6\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/></symbol>\
<symbol id=\"cc-sound\" viewBox=\"0 0 24 24\"><path d=\"M4 9v6h4l5 4V5l-5 4H4z\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linejoin=\"round\"/><path d=\"M16 9a4.5 4.5 0 010 6M19 6a8.5 8.5 0 010 12\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\"/></symbol>\
</svg>";

/// Everything the popover paints, independent of GPUI and I/O.
#[derive(Debug)]
pub(super) struct UiState {
    /// Agent snapshot; `None` before the first load or while the agent is down.
    pub snapshot: Option<SnapshotDto>,
    /// Every stored profile, in menu order.
    pub profiles: Vec<ProfileDto>,
    /// Stored blocklist subscriptions.
    pub blocklists: Vec<BlocklistDto>,
    /// Recently denied entries, already filtered for locally allowed ids.
    pub denied: Vec<DeniedDto>,
    /// Whether the denied list is expanded.
    pub denied_open: bool,
    /// Chart state.
    pub activity: ActivityVm,
    /// Per-app rows for the selected span.
    pub apps: Vec<AppRowVm>,
    /// A note shown under the app rows when reading the span failed.
    pub apps_note: Option<String>,
    /// Selected bucket span.
    pub span: Option<(usize, usize)>,
    /// Last-24-hour totals, when history was readable.
    pub day: Option<DayTotals>,
    /// Transient agent or document error shown above the footer.
    pub notice: Option<String>,
}

impl UiState {
    /// The state before anything has loaded: controls disabled, chart loading.
    pub(super) const fn initial() -> Self {
        Self {
            snapshot: None,
            profiles: Vec::new(),
            blocklists: Vec::new(),
            denied: Vec::new(),
            denied_open: false,
            activity: ActivityVm::Loading,
            apps: Vec::new(),
            apps_note: None,
            span: None,
            day: None,
            notice: None,
        }
    }
}

/// Escapes text for an HTML text node or a double-quoted attribute.
fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

const fn bool_attr(on: bool) -> &'static str {
    if on { "true" } else { "false" }
}

const fn disabled_attr(on: bool) -> &'static str {
    if on { " disabled" } else { "" }
}

fn snapshot_mode(snapshot: Option<&SnapshotDto>) -> &str {
    snapshot.map_or(mode::ALERT, |s| s.mode.as_str())
}

fn active_profile(ui: &UiState) -> Option<&str> {
    ui.snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.profile.as_deref())
        .or_else(|| {
            ui.profiles
                .iter()
                .find(|profile| profile.active)
                .map(|profile| profile.name.as_str())
        })
}

fn top_row(ui: &UiState) -> String {
    let offline = ui.snapshot.is_none();
    let filter = filter_toggle(snapshot_mode(ui.snapshot.as_ref()));
    let filter_class = if filter.on {
        "cc-toggle is-on"
    } else {
        "cc-toggle"
    };
    let filter_title = if offline {
        "Agent state unavailable"
    } else {
        filter.title.as_str()
    };
    let profile_label = escape_html(&active_profile_label(active_profile(ui)));
    let profiles = profile_rows(&ui.profiles);
    let profile_title = if offline {
        "Agent state unavailable"
    } else if profiles.is_empty() {
        "No profiles configured"
    } else {
        "Switch active profile"
    };
    let sound = sound_toggle(
        ui.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.settings.sound_alerts),
    );
    let sound_class = if sound.on {
        "cc-toggle is-on"
    } else {
        "cc-toggle"
    };
    let sound_title = if offline {
        "Agent state unavailable"
    } else {
        sound.title.as_str()
    };
    let blocklists = blocklist_toggle(&ui.blocklists);
    let block_class = if blocklists.on {
        "cc-toggle is-on"
    } else {
        "cc-toggle"
    };
    let block_state = if blocklists.disabled {
        "None"
    } else if blocklists.on {
        "On"
    } else {
        "Off"
    };
    let block_title = if offline {
        "Agent state unavailable"
    } else {
        blocklists.title.as_str()
    };
    format!(
        "<div class=\"cc-top\">\
<button id=\"cc-filter\" class=\"{filter_class}\" type=\"button\" aria-pressed=\"{}\"{} title=\"{}\"><svg viewBox=\"0 0 24 24\" aria-hidden=\"true\"><use href=\"#cc-filter\"/></svg><span>{}</span></button>\
<button id=\"cc-sound\" class=\"{sound_class}\" type=\"button\" aria-pressed=\"{}\"{} title=\"{}\"><svg viewBox=\"0 0 24 24\" aria-hidden=\"true\"><use href=\"#cc-sound\"/></svg><span>Sound</span></button>\
<div class=\"cc-profile-wrap\"><button id=\"cc-profile\" class=\"cc-profile\" type=\"button\" popovertarget=\"cc-profile-menu\" style=\"anchor-name: --cc-profile\" aria-label=\"Active Profile\"{} title=\"{}\"><span class=\"cc-profile-k\">Active Profile</span><span class=\"cc-profile-v\">{profile_label}</span></button></div>\
<button id=\"cc-blocklists\" class=\"{block_class}\" type=\"button\" aria-pressed=\"{}\"{} title=\"{}\"><svg viewBox=\"0 0 24 24\" aria-hidden=\"true\"><use href=\"#cc-block\"/></svg><span>Blocklists</span><span class=\"cc-toggle-state\">{block_state}</span></button>\
</div>",
        bool_attr(filter.on),
        disabled_attr(offline),
        escape_html(filter_title),
        filter.label,
        bool_attr(sound.on),
        disabled_attr(offline),
        escape_html(sound_title),
        disabled_attr(offline || profiles.is_empty()),
        escape_html(profile_title),
        bool_attr(blocklists.on),
        disabled_attr(offline || blocklists.disabled),
        escape_html(block_title),
    )
}

fn profile_menu(ui: &UiState) -> String {
    let mut items = String::new();
    for profile in profile_rows(&ui.profiles) {
        let name = escape_html(&profile.name);
        let _ = write!(
            items,
            "<button class=\"menu-item cc-profile-item\" type=\"button\" data-profile=\"{name}\" aria-selected=\"{}\">{name}</button>",
            bool_attr(profile.active)
        );
    }
    format!(
        "<div id=\"cc-profile-menu\" popover class=\"menu cc-menu\" style=\"position-anchor: --cc-profile\">{items}</div>"
    )
}

fn slot_x(index: usize, slots: u64) -> u64 {
    u64::try_from(index).unwrap_or(0).saturating_mul(VIEW_W) / slots.max(1)
}

fn scale_h(count: u64, max: u64) -> u64 {
    if count == 0 {
        return 0;
    }
    (count.saturating_mul(HALF_H) / max.max(1)).clamp(1, HALF_H)
}

fn bars(out: &mut String, index: usize, slots: u64, bucket: &Bucket, max_total: u64) {
    let max = max_total.max(1);
    let i = u64::try_from(index).unwrap_or(0);
    let x0 = i.saturating_mul(VIEW_W) / slots.max(1);
    let x1 = i.saturating_add(1).saturating_mul(VIEW_W) / slots.max(1);
    let slot_w = x1.saturating_sub(x0).max(1);
    let raw_w = slot_w.saturating_sub(2).max(1);
    let width = raw_w.min(MAX_BAR_W);
    let x = x0.saturating_add(slot_w.saturating_sub(width) / 2);
    if bucket.allowed > 0 {
        let height = scale_h(bucket.allowed, max);
        let y = AXIS_Y.saturating_sub(height);
        let _ = write!(
            out,
            "<rect class=\"bar allow\" x=\"{x}\" y=\"{y}\" width=\"{width}\" height=\"{height}\"/>"
        );
    }
    if bucket.silent > 0 {
        let height = scale_h(bucket.silent, max);
        let allow_h = scale_h(bucket.allowed, max);
        let y = AXIS_Y.saturating_sub(allow_h).saturating_sub(height);
        let _ = write!(
            out,
            "<rect class=\"bar silent\" x=\"{x}\" y=\"{y}\" width=\"{width}\" height=\"{height}\"/>"
        );
    }
    if bucket.denied > 0 {
        let height = scale_h(bucket.denied, max);
        let _ = write!(
            out,
            "<rect class=\"bar deny\" x=\"{x}\" y=\"{AXIS_Y}\" width=\"{width}\" height=\"{height}\"/>"
        );
    }
}

fn plot(data: &ActivityData, selection: Option<&SelectionVm>) -> String {
    let count = data.buckets.len();
    if count == 0 {
        return "<p class=\"cc-note\">No activity in this window.</p>".to_owned();
    }
    let slots = u64::try_from(count).unwrap_or(1);
    let mut out = String::with_capacity(2048);
    out.push_str("<div class=\"act-plot cc-plot\" id=\"cc-plot\">");
    let _ = write!(
        out,
        "<svg class=\"act-svg\" viewBox=\"0 0 {VIEW_W} {VIEW_H}\" preserveAspectRatio=\"none\" role=\"img\" aria-label=\"Allowed and denied connections per minute\"><line class=\"axis\" x1=\"0\" y1=\"{AXIS_Y}\" x2=\"{VIEW_W}\" y2=\"{AXIS_Y}\"/>"
    );
    if let Some(selection) = selection {
        let x0 = slot_x(selection.first, slots);
        let x1 = slot_x(selection.last.saturating_add(1), slots);
        let width = x1.saturating_sub(x0);
        let _ = write!(
            out,
            "<rect class=\"sel-span\" x=\"{x0}\" y=\"0\" width=\"{width}\" height=\"{VIEW_H}\"/>"
        );
    }
    for (index, bucket) in data.buckets.iter().enumerate() {
        bars(&mut out, index, slots, bucket, data.max_total);
    }
    out.push_str("</svg>");
    out.push_str("<div class=\"chart-hits\">");
    for (index, bucket) in data.buckets.iter().enumerate() {
        let _ = write!(
            out,
            "<div class=\"chart-hit\" data-index=\"{index}\" draggable=\"true\"><span class=\"chart-tip\">{}</span></div>",
            escape_html(&bucket.tip)
        );
    }
    out.push_str("</div></div>");
    out.push_str("<div class=\"chart-axis\">");
    for tick in &data.axis {
        let permille = (2 * tick.index + 1) * 1000 / (2 * count);
        let whole = permille / 10;
        let frac = permille % 10;
        let mut class = String::from("axis-tick");
        if tick.index == 0 {
            class.push_str(" first");
        }
        if tick.index.saturating_add(1) == count {
            class.push_str(" last");
        }
        let _ = write!(
            out,
            "<span class=\"{class}\" style=\"left:{whole}.{frac}%\">{}</span>",
            escape_html(&tick.label)
        );
    }
    out.push_str("</div>");
    out
}

fn chart_card(ui: &UiState) -> String {
    let (caption, body) = match &ui.activity {
        ActivityVm::Loading => (
            "Reading history…".to_owned(),
            "<p class=\"cc-note\">Reading history…</p>".to_owned(),
        ),
        ActivityVm::Unavailable(reason) => (
            "History unavailable".to_owned(),
            format!("<p class=\"cc-note\">{}</p>", escape_html(reason)),
        ),
        ActivityVm::Ready(data) => {
            let selection = ui
                .span
                .and_then(|(first, last)| data.selection_vm(first, last));
            let caption = selection.as_ref().map_or_else(
                || "Drag across the chart to select a span".to_owned(),
                |selection| selection.span_label.clone(),
            );
            (caption, plot(data, selection.as_ref()))
        }
    };
    let caption_html = escape_html(&caption);
    format!(
        "<div class=\"cc-card cc-chart\">\
<div class=\"cc-chart-head\"><span class=\"cc-chart-title\">Activity</span><span class=\"cc-span\" id=\"cc-span\" title=\"{caption_html}\">{caption_html}</span></div>\
{body}\
</div>"
    )
}

fn app_row(row: &AppRowVm) -> String {
    let name = escape_html(&row.name);
    let label = escape_html(&row.connections_label);
    let title = escape_html(&row.title);
    let fill_class = if row.denied {
        "cc-bar-fill is-deny"
    } else {
        "cc-bar-fill"
    };
    format!(
        "<div class=\"cc-app\" title=\"{title}\"><span class=\"cc-app-name\">{name}</span><span class=\"cc-bar\"><span class=\"{fill_class}\" style=\"width:{}%\"></span></span><span class=\"cc-app-count\">{label}</span></div>",
        row.bar_percent
    )
}

fn apps_section(ui: &UiState) -> String {
    if !matches!(ui.activity, ActivityVm::Ready(_)) {
        return String::new();
    }
    if let Some(note) = &ui.apps_note {
        return format!("<p class=\"cc-note\">{}</p>", escape_html(note));
    }
    if ui.apps.is_empty() {
        return "<p class=\"cc-note\">No app activity in this span.</p>".to_owned();
    }
    let mut out = String::from(
        "<div class=\"cc-apps\" id=\"cc-apps\" aria-label=\"Apps active in the selected span\">",
    );
    for row in &ui.apps {
        out.push_str(&app_row(row));
    }
    out.push_str("</div>");
    out
}

fn denied_item(item: &DeniedDto) -> String {
    let label = escape_html(&item.label);
    format!(
        "<div class=\"cc-denied-item\"><span class=\"cc-denied-text\">{label}</span><div class=\"cc-denied-actions\"><button class=\"btn neutral cc-allow-once\" type=\"button\" data-id=\"{}\">Allow once</button><button class=\"btn primary cc-allow-always\" type=\"button\" data-id=\"{}\">Allow always</button></div></div>",
        item.id, item.id
    )
}

fn denied_section(ui: &UiState) -> String {
    let badge = escape_html(&denied_badge_label(ui.denied.len()));
    let mut out = format!(
        "<button id=\"cc-denied-row\" class=\"cc-denied-row\" type=\"button\" aria-expanded=\"{}\" aria-controls=\"cc-denied-list\"><span class=\"cc-denied-badge\">{badge}</span><span class=\"cc-denied-title\">Recently Denied</span><svg class=\"cc-chev\" viewBox=\"0 0 24 24\" aria-hidden=\"true\"><use href=\"#cc-chev\"/></svg></button>",
        bool_attr(ui.denied_open)
    );
    if ui.denied_open {
        out.push_str("<div id=\"cc-denied-list\" class=\"cc-denied-list is-open\">");
        if ui.denied.is_empty() {
            out.push_str("<p class=\"cc-note\">No recent denials.</p>");
        } else {
            for item in &ui.denied {
                out.push_str(&denied_item(item));
            }
        }
        out.push_str("</div>");
    }
    out
}

fn tiles_section(ui: &UiState) -> String {
    let counts = ui.snapshot.as_ref().map(|snapshot| &snapshot.counts);
    let tiles = tiles_vm(ui.day.as_ref(), counts);
    format!(
        "<div class=\"cc-tiles\">\
<div class=\"stat deny\" data-stat=\"denied\"><div class=\"value\" id=\"cc-stat-denied\">{}</div><div class=\"label\">Denied · 24h</div></div>\
<div class=\"stat\" data-stat=\"connections\"><div class=\"value\" id=\"cc-stat-connections\">{}</div><div class=\"label\">Connections</div></div>\
<div class=\"stat\" data-stat=\"rule-hits\"><div class=\"value\" id=\"cc-stat-rule-hits\">{}</div><div class=\"label\">Rule hits</div></div>\
</div>",
        escape_html(&tiles.denied_24h),
        escape_html(&tiles.connections),
        escape_html(&tiles.rule_hits),
    )
}

fn footer(version: &str, offline: bool) -> String {
    let retry_label = if offline { "Retry" } else { "Refresh" };
    format!(
        "<footer class=\"cc-foot\"><span class=\"cc-version\">{}</span><div class=\"cc-links\"><button id=\"cc-retry\" class=\"cc-link\" type=\"button\" title=\"Reload agent state\">{}</button><button class=\"cc-link\" type=\"button\" data-target=\"monitor\">Monitor</button><button class=\"cc-link\" type=\"button\" data-target=\"rules\">Rules</button><button class=\"cc-link\" type=\"button\" data-target=\"settings\">Settings</button></div></footer>",
        escape_html(&version_label(version)),
        retry_label
    )
}

/// The body fragment of the Control Center popover.
#[must_use]
pub(super) fn render_body(ui: &UiState, version: &str) -> String {
    let mut out = String::with_capacity(4096);
    out.push_str(SYMBOLS);
    out.push_str("<div id=\"cc-root\" class=\"cc\">");
    out.push_str(&top_row(ui));
    out.push_str(&profile_menu(ui));
    out.push_str(&chart_card(ui));
    out.push_str(&apps_section(ui));
    out.push_str(&denied_section(ui));
    out.push_str(&tiles_section(ui));
    if let Some(notice) = &ui.notice {
        let _ = write!(
            out,
            "<div class=\"cc-notice\" role=\"alert\">{}</div>",
            escape_html(notice)
        );
    }
    out.push_str(&footer(version, ui.snapshot.is_none()));
    out.push_str("</div>");
    out
}

/// The full document for the Control Center popover.
#[must_use]
pub(super) fn document(
    ui: &UiState,
    version: &str,
    mode: ThemeMode,
    reduce_motion: bool,
) -> String {
    control_center_document(&render_body(ui, version), mode, reduce_motion)
}
