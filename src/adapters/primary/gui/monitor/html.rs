//! Pure HTML for the monitor shell: sidebar, header, connections tools,
//! list slot, inspector and the per-tab bodies.
//!
//! Nothing here reads the clock or touches the document: the shell hands in a
//! view model built by the application layer, and the resulting string is both
//! the live page and the snapshot fixture the tests compare against.

use std::fmt::Write as _;

use crate::application::connection_map::MapVm;
use crate::application::connections_vm::{
    ConnectionsVm, FilterChipVm, InspectorVm, RuleRowVm, RulesStatusVm,
};
use crate::application::country_lookup::{CountryAvailability, CountryUnavailable};
use crate::domain::search::GroupBy;
use crate::domain::value::Verdict;

use super::super::assets::{COMPONENTS_CSS, THEME_CSS};
use super::super::theme::ThemeMode;
use super::chart;
use super::map;

/// Stylesheet for the monitor shell (inlined after the shared sheets).
const MONITOR_CSS: &str = include_str!("../../../../../assets/css/monitor.css");

/// Maximum search chips drawn inline; the rest collapse into a `+N` chip
/// because the chip row never scrolls horizontally.
const MAX_VISIBLE_CHIPS: usize = 4;

/// The monitor's top-level tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    /// Live connections list and inspector.
    Connections,
    /// World connection map (T31).
    Map,
    /// Rules manager (T22).
    Rules,
    /// Profiles (T23).
    Profiles,
    /// Blocklist subscriptions (T24).
    Blocklists,
    /// Agent settings (embedded view).
    Settings,
}

impl Tab {
    /// Stable attribute value used by the sidebar buttons.
    pub(super) const fn attr(self) -> &'static str {
        match self {
            Self::Connections => "connections",
            Self::Map => "map",
            Self::Rules => "rules",
            Self::Profiles => "profiles",
            Self::Blocklists => "blocklists",
            Self::Settings => "settings",
        }
    }

    /// Parse a sidebar button's `data-tab` attribute.
    pub(super) fn from_attr(text: &str) -> Option<Self> {
        match text {
            "connections" => Some(Self::Connections),
            "map" => Some(Self::Map),
            "rules" => Some(Self::Rules),
            "profiles" => Some(Self::Profiles),
            "blocklists" => Some(Self::Blocklists),
            "settings" => Some(Self::Settings),
            _ => None,
        }
    }
}

/// Connection state of opensnitchd and the event subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DaemonState {
    /// The agent reports opensnitchd is offline.
    Offline,
    /// The agent is connected but the event subscription is not attached.
    Connected,
    /// The event subscription is established.
    Live,
}

/// Everything the shell paints that is not live-event data.
#[derive(Debug)]
pub(super) struct ShellRender<'a> {
    /// Selected tab.
    pub tab: Tab,
    /// Daemon stream state shown in the header.
    pub daemon: DaemonState,
    /// Events dropped by the bounded queue since startup.
    pub dropped_events: u64,
    /// Agent mode string (`alert`, `silent-allow`, ...).
    pub mode: &'a str,
    /// The connections view model.
    pub vm: &'a ConnectionsVm,
    /// The selected event's inspector, if any.
    pub inspector: Option<&'a InspectorVm>,
    /// Rule name currently open in the inline editor.
    pub editing_rule: Option<&'a str>,
    /// Text the inline editor starts from.
    pub editing_description: &'a str,
    /// Whether Country grouping is available, with the reason it is not.
    pub country: &'a CountryAvailability,
    /// Whether the SQLite history has an older page.
    pub history_more: bool,
    /// First load (shows the shimmer skeleton).
    pub loading: bool,
    /// Transient error shown above the list.
    pub note: Option<&'a str>,
    /// Activity chart state and range controls.
    pub activity: chart::ActivityRender<'a>,
    /// Connection map view model, built only while the Map tab is active.
    pub map: Option<&'a MapVm>,
}

/// Availability shown before the shell has opened the database: the feature
/// decides; the live shell replaces it with the real status on first render.
const fn initial_country() -> CountryAvailability {
    if cfg!(feature = "geoip") {
        CountryAvailability::Available
    } else {
        CountryAvailability::Disabled(CountryUnavailable::FeatureDisabled)
    }
}

/// The page shown before the first snapshot, rules and history arrive.
#[must_use]
pub(super) fn initial_document(mode: ThemeMode, reduce_motion: bool) -> String {
    let vm = ConnectionsVm::default();
    let country = initial_country();
    let view = ShellRender {
        tab: Tab::Connections,
        daemon: DaemonState::Offline,
        dropped_events: 0,
        mode: crate::application::ipc::mode::ALERT,
        vm: &vm,
        inspector: None,
        editing_rule: None,
        editing_description: "",
        country: &country,
        history_more: false,
        loading: true,
        note: None,
        activity: chart::loading_render(),
        map: None,
    };
    document(&view, mode, reduce_motion)
}

/// Compose the full HTML document around the shell body.
#[must_use]
pub(super) fn document(view: &ShellRender<'_>, mode: ThemeMode, reduce_motion: bool) -> String {
    let motion = if reduce_motion { " reduce-motion" } else { "" };
    let activity_css = chart::CSS;
    let map_css = if view.tab == Tab::Map {
        format!("\n{}", map::CSS)
    } else {
        String::new()
    };
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>Informant</title>\
         <style>\n{THEME_CSS}\n{COMPONENTS_CSS}\n{MONITOR_CSS}\n{activity_css}{map_css}\n</style></head>\
         <body class=\"{}{motion}\">\n{}</body></html>",
        mode.body_class(),
        body(view),
    )
}

/// The shell body: CSS grid with sidebar, header, active tab and inspector.
#[must_use]
pub(super) fn body(view: &ShellRender<'_>) -> String {
    let mut out = String::with_capacity(4096);
    let no_inspect = view.tab != Tab::Connections || view.inspector.is_none();
    out.push_str(if no_inspect {
        "<div class=\"mon no-inspect\">"
    } else {
        "<div class=\"mon\">"
    });
    nav(&mut out, view.tab);
    header(&mut out, view);
    match view.tab {
        Tab::Connections => {
            connections_main(&mut out, view);
            inspector(&mut out, view);
        }
        Tab::Map => {
            out.push_str(&map::section(view.map.unwrap_or(&map::EMPTY_MAP)));
        }
        Tab::Rules => {
            out.push_str(
                "<section class=\"mon-rules\" id=\"tab-rules\">                 <gpui-view name=\"rules\"></gpui-view></section>",
            );
        }
        Tab::Profiles => {
            out.push_str(
                "<section class=\"mon-profiles\" id=\"tab-profiles\">                 <gpui-view name=\"profiles\"></gpui-view></section>",
            );
        }
        Tab::Blocklists => {
            out.push_str(
                "<section class=\"mon-bl\" id=\"tab-blocklists\">                 <gpui-view name=\"blocklists\"></gpui-view></section>",
            );
        }
        Tab::Settings => {
            out.push_str(
                "<section class=\"mon-settings\" id=\"tab-settings\">                 <gpui-view name=\"settings\"></gpui-view></section>",
            );
        }
    }
    out.push_str("</div>");
    out
}

fn nav(out: &mut String, current: Tab) {
    out.push_str("<aside class=\"mon-side\"><div class=\"brand\">INFORMANT</div>");
    for (tab, label) in [
        (Tab::Connections, "Connections"),
        (Tab::Map, "Map"),
        (Tab::Rules, "Rules"),
        (Tab::Profiles, "Profiles"),
        (Tab::Blocklists, "Blocklists"),
        (Tab::Settings, "Settings"),
    ] {
        let pressed = if tab == current {
            " aria-current=\"page\""
        } else {
            ""
        };
        let _ = write!(
            out,
            "<button type=\"button\" class=\"nav-item\" data-tab=\"{}\"{pressed}>{label}</button>",
            tab.attr()
        );
    }
    out.push_str("<div class=\"nav-hint\">Network Monitor</div></aside>");
}

fn header(out: &mut String, view: &ShellRender<'_>) {
    let (dot_class, label, title) = match view.daemon {
        DaemonState::Live => ("dot live", "Live", "opensnitchd is connected"),
        DaemonState::Connected => ("dot", "Connected", "opensnitchd is connected"),
        DaemonState::Offline => ("dot idle", "Daemon offline", "opensnitchd is not connected"),
    };
    let _ = write!(
        out,
        "<header class=\"mon-head\"><div class=\"daemon\" title=\"{title}\">\
         <span id=\"daemon-dot\" class=\"{dot_class}\" aria-hidden=\"true\"></span>\
         <span id=\"daemon-label\" class=\"daemon-label\">{label}</span></div>",
    );
    out.push_str("<div class=\"btn-group mon-mode\" role=\"group\" aria-label=\"Filtering mode\">");
    for (value, label, hint) in MODE_OPTIONS {
        let checked = if view.mode == value { " checked" } else { "" };
        let _ = write!(
            out,
            "<label class=\"mode-opt\" data-mode=\"{value}\" title=\"{hint}\">\
             <input type=\"radio\" name=\"mode\" value=\"{value}\"{checked}>{label}</label>"
        );
    }
    out.push_str("</div>");
    let _ = write!(
        out,
        "<span id=\"mon-summary\" class=\"mon-summary\">{}</span></header>",
        escape(&view.vm.summary)
    );
}

const MODE_OPTIONS: [(&str, &str, &str); 4] = [
    (
        crate::application::ipc::mode::ALERT,
        "Alert",
        "Ask before allowing a connection",
    ),
    (
        crate::application::ipc::mode::SILENT_ALLOW,
        "Allow all",
        "Allow connections without asking",
    ),
    (
        crate::application::ipc::mode::SILENT_DENY,
        "Deny all",
        "Deny connections without asking",
    ),
    (
        crate::application::ipc::mode::SILENT_REJECT,
        "Reject all",
        "Reject connections without asking",
    ),
];

fn connections_main(out: &mut String, view: &ShellRender<'_>) {
    out.push_str("<section class=\"mon-main\" id=\"tab-connections\">");
    tools(out, view);
    filters(out, view);
    if let Some(focus) = &view.vm.focus_label {
        let _ = write!(
            out,
            "<div class=\"mon-filters\"><div class=\"crumb\">\
             <span>Focus: {}</span><button type=\"button\" id=\"crumb-clear\" class=\"linkbtn\"\
             aria-label=\"Clear focus\">Clear</button></div></div>",
            escape(focus)
        );
    }
    if let Some(note) = view.note {
        let _ = write!(out, "<p class=\"status-line\">{}</p>", escape(note));
    }
    out.push_str(&chart::section(&view.activity));
    out.push_str("<div class=\"conn-list\"><gpui-view name=\"conn-list\"></gpui-view>");
    if view.loading {
        skeleton(out);
    } else if view.vm.rows.is_empty() {
        out.push_str("<p class=\"conn-empty\">No connections match the current filters.</p>");
    }
    out.push_str("</div>");
    let _ = write!(
        out,
        "<nav class=\"conn-pager\" aria-label=\"Pagination\">\
         <p class=\"pager-label\">{}</p><span class=\"grow\"></span>",
        escape(&view.vm.summary)
    );
    if view.history_more {
        out.push_str(
            "<button type=\"button\" id=\"history-more\" class=\"btn neutral\">Load older</button>",
        );
    } else {
        out.push_str("<span class=\"pager-label\">No older history</span>");
    }
    out.push_str("</nav></section>");
}

fn tools(out: &mut String, view: &ShellRender<'_>) {
    out.push_str("<div class=\"mon-tools\"><form id=\"search-form\" class=\"mon-search-form\">");
    out.push_str("<search class=\"sb mon-search\">");
    out.push_str(
        "<svg viewBox=\"0 0 24 24\" aria-hidden=\"true\"><circle cx=\"11\" cy=\"11\" r=\"7\" \
         fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\"/>\
         <path d=\"m20 20-3.5-3.5\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\"/></svg>",
    );
    search_chips(out, view);
    out.push_str(
        "<input id=\"search-input\" name=\"q\" type=\"text\" autocomplete=\"off\"\
         placeholder=\"Search connections\" aria-label=\"Search connections\">\
         <button type=\"button\" id=\"search-clear\" class=\"clear\" aria-label=\"Clear search\">\u{00d7}</button>",
    );
    out.push_str("</search></form>");
    group_by(out, view.vm.group_by, view.country);
    out.push_str("</div>");
}

fn search_chips(out: &mut String, view: &ShellRender<'_>) {
    if view.vm.search_chips.is_empty() {
        return;
    }
    out.push_str("<div class=\"chips\">");
    let total = view.vm.search_chips.len();
    for chip in view.vm.search_chips.iter().take(MAX_VISIBLE_CHIPS) {
        let prefix = if chip.negated { "-" } else { "" };
        let label = format!("{prefix}{}", chip.text);
        let _ = write!(
            out,
            "<span class=\"chip\"><span class=\"chip-text\">{}</span>\
             <button type=\"button\" class=\"chip-x\" data-index=\"{}\" aria-label=\"Remove {}\">\
             \u{00d7}</button></span>",
            escape(&label),
            chip.index,
            escape(&label)
        );
    }
    out.push_str("</div>");
    if let Some(extra) = total.checked_sub(MAX_VISIBLE_CHIPS).filter(|n| *n > 0) {
        let _ = write!(out, "<span class=\"chip\">+{extra}</span>");
    }
}

fn group_by(out: &mut String, current: GroupBy, country: &CountryAvailability) {
    let geoip = country.is_available();
    let explanation = country.explanation();
    out.push_str(
        "<div class=\"btn-group mon-groupby\" role=\"group\" aria-label=\"Group connections by\">",
    );
    for (by, label) in [
        (GroupBy::App, "App"),
        (GroupBy::Domain, "Domain"),
        (GroupBy::Country, "Country"),
    ] {
        let disabled = by == GroupBy::Country && !geoip;
        let class = if disabled {
            "group-opt is-disabled"
        } else {
            "group-opt"
        };
        let checked = if by == current { " checked" } else { "" };
        let input_disabled = if disabled { " disabled" } else { "" };
        let title = match (disabled, explanation.as_deref()) {
            (true, Some(text)) => format!(" title=\"{}\"", escape(text)),
            _ => String::new(),
        };
        let _ = write!(
            out,
            "<label class=\"{class}\" data-group=\"{}\" data-disabled=\"{disabled}\"{title}>\
             <input type=\"radio\" name=\"groupby\" value=\"{}\"{checked}{input_disabled}>{label}</label>",
            group_attr(by),
            group_attr(by),
        );
    }
    out.push_str("</div>");
}

/// Stable attribute value for a group-by choice.
pub(super) const fn group_attr(by: GroupBy) -> &'static str {
    match by {
        GroupBy::App => "app",
        GroupBy::Domain => "domain",
        GroupBy::Country => "country",
    }
}

/// Parse a group-by choice attribute.
pub(super) const fn group_from_attr(text: &str) -> Option<GroupBy> {
    match text.as_bytes() {
        b"app" => Some(GroupBy::App),
        b"domain" => Some(GroupBy::Domain),
        b"country" => Some(GroupBy::Country),
        _ => None,
    }
}

fn filters(out: &mut String, view: &ShellRender<'_>) {
    out.push_str("<div class=\"mon-bar\"><div class=\"filters\" role=\"group\" aria-label=\"Filter connections\">");
    for chip in &view.vm.chips {
        filter_chip(out, chip);
    }
    out.push_str("</div>");
    if view.vm.active_filters > 0 {
        let _ = write!(
            out,
            "<div class=\"active-filters\"><span>{}</span><span class=\"grow\"></span>\
             <button type=\"button\" id=\"clear-all\" class=\"linkbtn\">Clear all</button></div>",
            escape(&view.vm.active_filters_label)
        );
    }
    out.push_str("</div>");
}

fn filter_chip(out: &mut String, chip: &FilterChipVm) {
    let pressed = if chip.pressed { "true" } else { "false" };
    let _ = write!(
        out,
        "<button type=\"button\" class=\"fc filter-chip\" data-key=\"{}\" aria-pressed=\"{pressed}\">\
         <span class=\"ck\" aria-hidden=\"true\">\u{2713}</span>{} <span class=\"n\">{}</span></button>",
        chip.key,
        chip.label,
        escape(&chip.count_label),
    );
}

fn skeleton(out: &mut String) {
    out.push_str("<div class=\"conn-skeleton\" aria-hidden=\"true\">");
    for _ in 0..8 {
        out.push_str("<div class=\"skeleton\"></div>");
    }
    out.push_str("</div>");
}

fn inspector(out: &mut String, view: &ShellRender<'_>) {
    out.push_str("<aside class=\"mon-inspect\" aria-label=\"Inspector\">");
    match view.inspector {
        Some(insp) => inspector_selected(out, view, insp),
        None => inspector_summary(out, view),
    }
    out.push_str("</aside>");
}

fn inspector_summary(out: &mut String, view: &ShellRender<'_>) {
    let counts = view.vm.counts;
    out.push_str(
        "<section class=\"insp-section\"><h2>Summary</h2>\
         <p class=\"insp-sub\">Select a connection to see its details and rules.</p></section>\
         <div class=\"tally\">",
    );
    for (value, label, tone) in [
        (view.vm.total_events as u64, "Connections", ""),
        (counts.allowed, "Allowed", " allow"),
        (counts.denied, "Denied", " deny"),
        (view.vm.filtered_events as u64, "Filtered", ""),
    ] {
        let _ = write!(
            out,
            "<div class=\"stat{tone}\"><div class=\"value\">{}</div><div class=\"label\">{label}</div></div>",
            count_label(value)
        );
    }
    out.push_str("</div>");
    if view.dropped_events > 0 {
        let _ = write!(
            out,
            "<section class=\"insp-section\"><h3>Live queue</h3>\
             <p class=\"insp-note\">{} events were dropped because the live queue was full.</p></section>",
            count_label(view.dropped_events)
        );
    }
}

fn inspector_selected(out: &mut String, view: &ShellRender<'_>, insp: &InspectorVm) {
    let _ = write!(
        out,
        "<div class=\"insp-head\"><div class=\"insp-titles\"><h2>{}</h2><p class=\"insp-sub\">{}</p></div>\
         <button type=\"button\" id=\"insp-close\" class=\"insp-close\" aria-label=\"Close details\">\u{00d7}</button></div>",
        escape(&insp.title),
        escape(&insp.subtitle)
    );
    out.push_str("<section class=\"insp-section\"><h3>Connection Details</h3>");
    for (key, value) in &insp.details {
        let _ = write!(
            out,
            "<div class=\"detail-row\"><span class=\"detail-k\">{}</span>\
             <span class=\"detail-v\">{}</span></div>",
            escape(key),
            escape(value)
        );
    }
    out.push_str("</section><section class=\"insp-section\"><h3>Rules</h3>");
    match &insp.rules.status {
        RulesStatusVm::Loading => {
            out.push_str("<p class=\"insp-note\">Loading rules\u{2026}</p>");
        }
        RulesStatusVm::Unavailable(reason) => {
            let _ = write!(
                out,
                "<p class=\"insp-note\">Rules unavailable: {}</p>\
                 <button type=\"button\" id=\"rules-retry\" class=\"btn neutral\">Retry</button>",
                escape(reason)
            );
        }
        RulesStatusVm::Loaded => {
            for row in &insp.rules.rows {
                rule_row(out, view, row);
            }
            if let Some(note) = &insp.rules.empty_note {
                let _ = write!(out, "<p class=\"insp-note\">{}</p>", escape(note));
            }
        }
    }
    out.push_str("</section>");
}

fn rule_row(out: &mut String, view: &ShellRender<'_>, row: &RuleRowVm) {
    let dot = match row.verdict {
        Verdict::Allow => "dot",
        Verdict::Deny | Verdict::Reject => "dot deny",
    };
    let state = if row.enabled { "true" } else { "false" };
    let toggle_label = if row.enabled { "Enabled" } else { "Disabled" };
    let _ = write!(
        out,
        "<div class=\"rule-row\"><div class=\"rule-head\">\
         <span class=\"{dot}\" aria-hidden=\"true\"></span>\
         <span class=\"rule-text\">{}</span><div class=\"rule-actions\">\
         <button type=\"button\" class=\"btn neutral rule-toggle\" aria-pressed=\"{state}\" \
         data-rule=\"{}\" data-enabled=\"{state}\">{toggle_label}</button>\
         <button type=\"button\" class=\"btn neutral rule-edit\" data-rule=\"{}\">Edit</button>\
         <button type=\"button\" class=\"btn neutral rule-delete\" data-rule=\"{}\">Delete</button>\
         </div></div>",
        escape(&row.summary),
        escape(&row.name),
        escape(&row.name),
        escape(&row.name),
    );
    if !row.inactive_reason.is_empty() {
        let _ = write!(
            out,
            "<p class=\"rule-note\">Inactive: {}</p>",
            escape(&row.inactive_reason)
        );
    }
    let editing = view.editing_rule == Some(row.name.as_str());
    if editing {
        let _ = write!(
            out,
            "<form id=\"rule-edit-form\" class=\"rule-edit\">\
             <input type=\"text\" name=\"description\" value=\"{}\" aria-label=\"Rule description\">\
             <button type=\"submit\" class=\"btn\">Save</button>\
             <button type=\"button\" class=\"btn neutral rule-cancel\">Cancel</button></form>",
            escape(view.editing_description)
        );
    }
    out.push_str("</div>");
}

fn count_label(value: u64) -> String {
    crate::application::connections_vm::count_label(value)
}

/// Escape text for HTML text and double-quoted attribute values.
pub(super) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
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

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::*;
    use crate::application::connections_model::ConnectionsModel;
    use crate::application::connections_vm::rule_for_event;
    use crate::domain::connection::EventRow;
    use crate::domain::search::{DecidedBy, Query, RowFacts};
    use crate::domain::value::{Port, ProcessPath, Protocol, RuleDuration, Verdict};

    type R = Result<(), Box<dyn std::error::Error>>;

    fn part(
        app: &str,
        host: Option<&str>,
        ip: &str,
        port: u16,
        verdict: Verdict,
        decided_by: DecidedBy,
        timestamp_nanos: i64,
    ) -> Result<
        (EventRow, RowFacts, Option<crate::domain::value::RuleName>),
        Box<dyn std::error::Error>,
    > {
        let row = EventRow {
            process: Some(app.parse::<ProcessPath>()?),
            host: host.map(str::parse).transpose()?,
            ip: ip.parse::<IpAddr>()?,
            port: Port(port),
            protocol: Protocol::Tcp,
            verdict,
            timestamp_nanos,
        };
        Ok((
            row,
            RowFacts {
                decided_by,
                incoming: false,
                country: None,
            },
            None,
        ))
    }

    #[derive(Debug)]
    struct ChartHistory {
        samples: Vec<crate::application::activity_chart::ChartEvent>,
        totals: crate::application::activity_chart::WindowTotals,
    }

    impl crate::application::activity_chart::ActivityHistory for ChartHistory {
        fn samples(
            &self,
            _since_nanos: i64,
            _until_nanos: i64,
            _step_nanos: i64,
        ) -> Result<
            Vec<crate::application::activity_chart::ChartEvent>,
            crate::application::record_event::StoreError,
        > {
            Ok(self.samples.clone())
        }

        fn totals(
            &self,
            _since_nanos: i64,
            _until_nanos: i64,
        ) -> Result<
            crate::application::activity_chart::WindowTotals,
            crate::application::record_event::StoreError,
        > {
            Ok(self.totals)
        }
    }

    fn activity_fixture()
    -> Result<crate::application::activity_chart::ActivityData, Box<dyn std::error::Error>> {
        use crate::application::activity_chart::{
            ActivityChart, ChartEvent, ChartNow, Range, WindowTotals,
        };
        let sec = 1_000_000_000_i64;
        let now = 1_000_000 * sec;
        let history = ChartHistory {
            samples: vec![
                ChartEvent {
                    at_nanos: now - 900 * sec,
                    allowed: 2,
                    denied: 0,
                    silent: 1,
                },
                ChartEvent {
                    at_nanos: now - 600 * sec,
                    allowed: 1,
                    denied: 2,
                    silent: 0,
                },
                ChartEvent {
                    at_nanos: now - 60 * sec,
                    allowed: 3,
                    denied: 1,
                    silent: 0,
                },
            ],
            totals: WindowTotals {
                connections: 10,
                denied: 3,
                dns: 2,
                rule_hits: 4,
            },
        };
        let now = ChartNow::fixed(now, 0);
        Ok(ActivityChart::new(history).load(Range::Hour, &now)?)
    }

    fn grouped_view(
        model: &ConnectionsModel,
        editing_rule: Option<&str>,
        editing_description: &str,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let vm = model.vm();
        let inspector = model.inspector_vm();
        let country = initial_country();
        let activity_vm =
            crate::application::activity_chart::ActivityVm::Ready(Box::new(activity_fixture()?));
        let view = ShellRender {
            tab: Tab::Connections,
            daemon: DaemonState::Live,
            dropped_events: 0,
            mode: crate::application::ipc::mode::ALERT,
            vm: vm.as_ref(),
            inspector: inspector.as_ref(),
            editing_rule,
            editing_description,
            country: &country,
            history_more: true,
            loading: false,
            note: None,
            activity: chart::ActivityRender {
                vm: &activity_vm,
                range: crate::application::activity_chart::Range::Hour,
                bumps: [false; 4],
                span: Some((6, 10)),
            },
            map: None,
        };
        Ok(body(&view))
    }

    fn grouped_fixture() -> Result<ConnectionsModel, Box<dyn std::error::Error>> {
        let sec = 1_000_000_000_i64;
        let now = 1_000_000 * sec;
        let mut model = ConnectionsModel::new();
        let parts = vec![
            part(
                "/usr/bin/curl",
                Some("example.com"),
                "93.184.216.34",
                443,
                Verdict::Allow,
                DecidedBy::Rule,
                now - 30 * sec,
            )?,
            part(
                "/usr/bin/curl",
                Some("example.org"),
                "93.184.216.35",
                443,
                Verdict::Deny,
                DecidedBy::Silent,
                now - 90 * sec,
            )?,
            part(
                "/usr/bin/firefox",
                Some("example.com"),
                "93.184.216.34",
                443,
                Verdict::Allow,
                DecidedBy::User,
                now - 300 * sec,
            )?,
            part(
                "/usr/bin/firefox",
                None,
                "10.0.0.5",
                80,
                Verdict::Deny,
                DecidedBy::Default,
                now - 900 * sec,
            )?,
        ];
        model.ingest_parts(parts);
        model.set_query(Query::parse("port:443"));
        let event = model.event(1).cloned().ok_or("the fixture's first event")?;
        let mut rule = rule_for_event(&event, Verdict::Allow, RuleDuration::Always, now / sec)?;
        rule.description = "Allow curl to example.com".to_owned();
        model.set_rules_loaded(vec![rule]);
        model.select(Some(1));
        model.refresh(now, 0);
        Ok(model)
    }

    #[test]
    fn grouped_fixture_matches_the_snapshot() -> R {
        let model = grouped_fixture()?;
        let html = grouped_view(&model, Some("allow-curl-example-com"), "Edited note")?;
        // Country grouping differs with the geoip feature, so each build
        // asserts its own golden.
        let golden_path = if cfg!(feature = "geoip") {
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/adapters/primary/gui/monitor/testdata/grouped-geoip.html"
            )
        } else {
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/adapters/primary/gui/monitor/testdata/grouped.html"
            )
        };
        if std::env::var_os("UPDATE_SNAPSHOT").is_some() {
            if let Some(parent) = std::path::Path::new(golden_path).parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(golden_path, &html)?;
        }
        let golden = if cfg!(feature = "geoip") {
            include_str!("testdata/grouped-geoip.html")
        } else {
            include_str!("testdata/grouped.html")
        };
        assert_eq!(html, golden);
        Ok(())
    }

    #[test]
    fn grouped_fixture_renders_groups_chips_inspector_and_rules() -> R {
        let model = grouped_fixture()?;
        let html = grouped_view(&model, None, "")?;
        assert!(
            html.contains("data-tab=\"connections\" aria-current=\"page\""),
            "{html}"
        );
        assert!(html.contains("class=\"dot live\""), "{html}");
        assert!(html.contains("class=\"chip\""), "search chip");
        assert!(html.contains("data-key=\"all\""), "filter chip");
        assert!(html.contains("data-group=\"app\""), "group-by");
        if cfg!(feature = "geoip") {
            assert!(
                html.contains("data-group=\"country\""),
                "country enabled with geoip"
            );
            assert!(!html.contains("Country grouping needs the geoip feature"));
        } else {
            assert!(
                html.contains("Country grouping needs the geoip feature"),
                "tooltip"
            );
            assert!(
                html.contains("data-group=\"country\" data-disabled=\"true\""),
                "country disabled"
            );
        }
        assert!(
            html.contains("allow curl to host example.com"),
            "rule summary comes from domain"
        );
        assert!(!html.contains("Rules unavailable"), "rules loaded");
        assert!(
            html.contains("<gpui-view name=\"conn-list\"></gpui-view>"),
            "{html}"
        );
        assert!(html.contains("id=\"mon-summary\""), "{html}");
        assert!(html.contains("id=\"activity\""), "{html}");
        assert!(html.contains("class=\"bar allow\""), "chart bars painted");
        assert!(html.contains("class=\"sel-span\""), "selected span painted");
        assert!(
            html.contains("id=\"stat-connections\">10<"),
            "stat tiles painted"
        );
        assert!(!html.contains("arrives in T21"), "old placeholder gone");
        Ok(())
    }

    #[test]
    fn document_honours_theme_and_reduced_motion() {
        let vm = ConnectionsVm::default();
        let country = initial_country();
        let view = ShellRender {
            tab: Tab::Connections,
            daemon: DaemonState::Offline,
            dropped_events: 0,
            mode: crate::application::ipc::mode::ALERT,
            vm: &vm,
            inspector: None,
            editing_rule: None,
            editing_description: "",
            country: &country,
            history_more: false,
            loading: true,
            note: None,
            activity: chart::loading_render(),
            map: None,
        };
        let dark = document(&view, ThemeMode::Dark, true);
        assert!(dark.contains("<body class=\"theme-dark reduce-motion\">"));
        assert!(dark.contains(".mon {"));
        assert!(dark.contains("conn-skeleton"), "skeleton on first load");
        let light = document(&view, ThemeMode::Light, false);
        assert!(light.contains("<body class=\"theme-light\">"));
    }

    #[test]
    fn non_connection_tabs_mount_their_views() {
        let vm = ConnectionsVm::default();
        let country = initial_country();
        let profiles = ShellRender {
            tab: Tab::Profiles,
            daemon: DaemonState::Connected,
            dropped_events: 0,
            mode: crate::application::ipc::mode::ALERT,
            vm: &vm,
            inspector: None,
            editing_rule: None,
            editing_description: "",
            country: &country,
            history_more: false,
            loading: false,
            note: None,
            activity: chart::loading_render(),
            map: None,
        };
        let html = body(&profiles);
        assert!(html.contains("mon-profiles"), "{html}");
        assert!(
            html.contains("<gpui-view name=\"profiles\"></gpui-view>"),
            "{html}"
        );
        assert!(!html.contains("mon-placeholder"), "{html}");
        let view = ShellRender {
            tab: Tab::Blocklists,
            daemon: DaemonState::Connected,
            dropped_events: 0,
            mode: crate::application::ipc::mode::ALERT,
            vm: &vm,
            inspector: None,
            editing_rule: None,
            editing_description: "",
            country: &country,
            history_more: false,
            loading: false,
            note: None,
            activity: chart::loading_render(),
            map: None,
        };
        assert!(body(&view).contains("<gpui-view name=\"blocklists\"></gpui-view>"));
        let rules = ShellRender {
            tab: Tab::Rules,
            daemon: DaemonState::Connected,
            dropped_events: 0,
            mode: crate::application::ipc::mode::ALERT,
            vm: &vm,
            inspector: None,
            editing_rule: None,
            editing_description: "",
            country: &country,
            history_more: false,
            loading: false,
            note: None,
            activity: chart::loading_render(),
            map: None,
        };
        assert!(body(&rules).contains("<gpui-view name=\"rules\"></gpui-view>"));
    }

    #[test]
    fn every_tab_slot_ships_its_layout_rules_with_the_monitor_document() {
        let vm = ConnectionsVm::default();
        let country = initial_country();
        for (tab, slot, name) in [
            (Tab::Rules, "mon-rules", "rules"),
            (Tab::Profiles, "mon-profiles", "profiles"),
            (Tab::Blocklists, "mon-bl", "blocklists"),
        ] {
            let view = ShellRender {
                tab,
                daemon: DaemonState::Connected,
                dropped_events: 0,
                mode: crate::application::ipc::mode::ALERT,
                vm: &vm,
                inspector: None,
                editing_rule: None,
                editing_description: "",
                country: &country,
                history_more: false,
                loading: false,
                note: None,
                activity: chart::loading_render(),
                map: None,
            };
            let html = document(&view, ThemeMode::Dark, false);
            assert!(
                html.contains("<div class=\"mon no-inspect\">"),
                "tab content sits in the two-column shell"
            );
            assert!(
                html.contains(&format!("<section class=\"{slot}\"")),
                "slot {slot} markup missing"
            );
            assert!(
                html.contains(&format!("<gpui-view name=\"{name}\"></gpui-view>")),
                "slot {slot} has no mounted view"
            );
            assert!(
                html.contains(&format!(".{slot} gpui-view")),
                "slot {slot} has no gpui-view selector in the monitor document"
            );
            assert!(
                html.contains("gpui-view { display: block; width: 100%; height: 100%; }"),
                "the monitor document sizes mounted slot views"
            );
        }
        let profiles = ShellRender {
            tab: Tab::Profiles,
            daemon: DaemonState::Connected,
            dropped_events: 0,
            mode: crate::application::ipc::mode::ALERT,
            vm: &vm,
            inspector: None,
            editing_rule: None,
            editing_description: "",
            country: &country,
            history_more: false,
            loading: false,
            note: None,
            activity: chart::loading_render(),
            map: None,
        };
        let html = document(&profiles, ThemeMode::Dark, false);
        assert!(
            html.contains(".mon-profiles {"),
            "the Profiles slot must carry its grid placement in the monitor document"
        );
    }

    #[test]
    fn disabled_country_control_carries_its_reason() {
        let vm = ConnectionsVm::default();
        let country = CountryAvailability::Disabled(CountryUnavailable::NotConfigured);
        let view = ShellRender {
            tab: Tab::Connections,
            daemon: DaemonState::Connected,
            dropped_events: 0,
            mode: crate::application::ipc::mode::ALERT,
            vm: &vm,
            inspector: None,
            editing_rule: None,
            editing_description: "",
            country: &country,
            history_more: false,
            loading: false,
            note: None,
            activity: chart::loading_render(),
            map: None,
        };
        let html = body(&view);
        assert!(
            html.contains("data-group=\"country\" data-disabled=\"true\""),
            "{html}"
        );
        let explanation = CountryUnavailable::NotConfigured.explanation();
        assert!(
            html.contains(&format!("title=\"{}\"", escape(&explanation))),
            "{html}"
        );
        let available = CountryAvailability::Available;
        let available_view = ShellRender {
            country: &available,
            ..view
        };
        let html = body(&available_view);
        assert!(
            html.contains("data-group=\"country\" data-disabled=\"false\""),
            "{html}"
        );
    }

    #[test]
    fn unavailable_rules_are_shown_not_emptied() -> R {
        let mut model = grouped_fixture()?;
        model.set_rules_unavailable("agent is not running".to_owned());
        model.refresh(1_000_000 * 1_000_000_000, 0);
        let html = grouped_view(&model, None, "")?;
        assert!(
            html.contains("Rules unavailable: agent is not running"),
            "{html}"
        );
        assert!(html.contains("id=\"rules-retry\""), "{html}");
        Ok(())
    }

    #[test]
    fn escape_covers_markup_characters() {
        assert_eq!(escape("a<b>&\"c\"'"), "a&lt;b&gt;&amp;&quot;c&quot;&#39;");
        assert_eq!(escape("plain"), "plain");
    }

    #[test]
    fn map_tab_paints_map_and_inlines_its_stylesheet_only_there() {
        let vm = ConnectionsVm::default();
        let country = initial_country();
        let map_vm = MapVm::empty();
        let view = ShellRender {
            tab: Tab::Map,
            daemon: DaemonState::Connected,
            dropped_events: 0,
            mode: crate::application::ipc::mode::ALERT,
            vm: &vm,
            inspector: None,
            editing_rule: None,
            editing_description: "",
            country: &country,
            history_more: false,
            loading: false,
            note: None,
            activity: chart::loading_render(),
            map: Some(&map_vm),
        };
        let html = document(&view, ThemeMode::Dark, false);
        assert!(
            html.contains(r#"data-tab="map" aria-current="page""#),
            "{html}"
        );
        assert!(
            html.contains(r#"<section class="mon-map" id="tab-map""#),
            "{html}"
        );
        assert!(
            html.contains(".mon-map {"),
            "map stylesheet is inlined on the Map tab"
        );
        let fallback = ShellRender { map: None, ..view };
        assert!(
            body(&fallback).contains(r#"<section class="mon-map" id="tab-map""#),
            "a missing view model still paints the empty map"
        );
        let connections = ShellRender {
            tab: Tab::Connections,
            map: None,
            ..view
        };
        let html = document(&connections, ThemeMode::Dark, false);
        assert!(
            !html.contains(".mon-map {"),
            "map stylesheet stays off other tabs"
        );
        assert!(!html.contains(r#"id="tab-map""#), "{html}");
    }

    #[test]
    fn tab_and_group_attrs_round_trip() {
        for tab in [
            Tab::Connections,
            Tab::Map,
            Tab::Rules,
            Tab::Profiles,
            Tab::Blocklists,
            Tab::Settings,
        ] {
            assert_eq!(Tab::from_attr(tab.attr()), Some(tab));
        }
        assert!(Tab::from_attr("nope").is_none());
        for by in [GroupBy::App, GroupBy::Domain, GroupBy::Country] {
            assert_eq!(group_from_attr(group_attr(by)), Some(by));
        }
        assert!(group_from_attr("other").is_none());
    }
}
