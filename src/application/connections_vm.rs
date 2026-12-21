//! View-model types for the monitor's Connections screen.
//!
//! Pure data: every label, relative time, group count and rule explanation the
//! rows and inspector paint is built here (or in `connections_model`) and the
//! GPUI/HTML adapters only lay the strings out. Nothing here reads a clock,
//! touches I/O or knows about GPUI.

use std::net::IpAddr;

use crate::application::ipc::{OperatorDto, RuleDto};
use crate::application::query_events::StoredEvent;
use crate::domain::connection::{Connection, EventRow};
use crate::domain::rule::{Operator, Rule};
use crate::domain::search::{DecidedBy, GroupBy, RowFacts};
use crate::domain::value::{
    Host, Pid, Port, ProcessPath, Protocol, RuleDuration, RuleName, Uid, Verdict,
};

/// Largest number of events the window keeps. Older events are dropped from
/// the front; the SQLite history remains the durable copy.
pub const MAX_WINDOW_EVENTS: usize = 50_000;
/// Most child groups listed in one group heading before `N more…`.
pub const MAX_CHILD_GROUPS: usize = 6;

/// Which verdict filter chip is active or being toggled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterKey {
    /// No verdict token.
    All,
    /// `denied`.
    Denied,
    /// `allowed`.
    Allowed,
    /// `silent`.
    Silent,
}

impl FilterKey {
    /// Stable `data-filter` value used by the document layer.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Denied => "denied",
            Self::Allowed => "allowed",
            Self::Silent => "silent",
        }
    }

    /// Inverse of [`FilterKey::key`].
    #[must_use]
    pub fn from_key(text: &str) -> Option<Self> {
        match text {
            "all" => Some(Self::All),
            "denied" => Some(Self::Denied),
            "allowed" => Some(Self::Allowed),
            "silent" => Some(Self::Silent),
            _ => None,
        }
    }
}

/// What a focus target narrows to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusKind {
    /// One exact process path.
    Process,
    /// A domain and its subdomains.
    Domain,
    /// One host name.
    Host,
    /// One destination address.
    Ip,
}

/// A focus narrowing applied on top of the search query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusTarget {
    /// What is being focused.
    pub kind: FocusKind,
    /// The compared value (exact process path, lower-case host/domain, IP text).
    pub value: String,
    /// Query-shaped token shown in the breadcrumb (`app:`, `domain:`, ...).
    pub token: String,
    /// Short human label for the breadcrumb.
    pub label: String,
}

impl FocusTarget {
    /// Focus one process path.
    #[must_use]
    pub fn process(path: &str) -> Self {
        Self {
            kind: FocusKind::Process,
            value: path.to_owned(),
            token: format!("app:{path}"),
            label: app_name(path).to_owned(),
        }
    }

    /// Focus a domain and its subdomains.
    #[must_use]
    pub fn domain(domain: &str) -> Self {
        let value = domain.to_ascii_lowercase();
        Self {
            kind: FocusKind::Domain,
            value: value.clone(),
            token: format!("domain:{value}"),
            label: value,
        }
    }

    /// Focus one destination host.
    #[must_use]
    pub fn host(host: &str) -> Self {
        let value = host.to_ascii_lowercase();
        Self {
            kind: FocusKind::Host,
            value: value.clone(),
            token: format!("host:{value}"),
            label: value,
        }
    }

    /// Focus one destination IP address.
    #[must_use]
    pub fn ip(ip: IpAddr) -> Self {
        let value = ip.to_string();
        Self {
            kind: FocusKind::Ip,
            value: value.clone(),
            token: format!("ip:{value}"),
            label: value,
        }
    }

    /// Whether `row` passes this focus.
    #[must_use]
    pub fn matches(&self, row: &EventRow) -> bool {
        match self.kind {
            FocusKind::Process => row
                .process
                .as_ref()
                .is_some_and(|p| p.as_str() == self.value),
            FocusKind::Domain => row.host.as_ref().is_some_and(|h| {
                let host = h.as_str().to_ascii_lowercase();
                host == self.value
                    || host
                        .strip_suffix(&self.value)
                        .is_some_and(|rest| rest.ends_with('.'))
            }),
            FocusKind::Host => row
                .host
                .as_ref()
                .is_some_and(|h| h.as_str().eq_ignore_ascii_case(&self.value)),
            FocusKind::Ip => parse_ip(&self.value).is_some_and(|ip| row.ip == ip),
        }
    }
}

fn parse_ip(text: &str) -> Option<IpAddr> {
    text.parse::<IpAddr>().ok()
}

/// One connection event in the window, parsed at the boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionEvent {
    /// Stable id assigned at ingest (also the selection key).
    pub seq: u64,
    /// The compact row.
    pub row: EventRow,
    /// Decider, direction and country.
    pub facts: RowFacts,
    /// Rule attached to the event, if any.
    pub rule: Option<RuleName>,
}

impl ConnectionEvent {
    /// Convert a stored history row.
    #[must_use]
    pub fn from_stored(seq: u64, stored: StoredEvent) -> Self {
        Self {
            seq,
            row: stored.row,
            facts: stored.facts,
            rule: stored.rule,
        }
    }

    /// Parse one live wire event.
    ///
    /// # Errors
    ///
    /// Returns the domain error of the first unparseable field (protocol,
    /// verdict, process path, destination or rule name).
    pub fn try_from_dto(
        seq: u64,
        dto: &crate::application::ipc::EventDto,
    ) -> Result<Self, crate::domain::value::DomainError> {
        let verdict = dto.verdict.parse::<Verdict>()?;
        let protocol = dto.protocol.parse::<Protocol>()?;
        let process = if dto.process.is_empty() {
            None
        } else {
            Some(dto.process.parse::<ProcessPath>()?)
        };
        let (ip, host) = split_destination(&dto.destination)?;
        let rule = match dto.rule.as_deref() {
            Some(name) if !name.is_empty() => Some(name.parse::<RuleName>()?),
            _ => None,
        };
        let decided_by = if rule.is_some() {
            DecidedBy::Rule
        } else {
            DecidedBy::Default
        };
        Ok(Self {
            seq,
            row: EventRow {
                process,
                host,
                ip,
                port: Port(dto.port),
                protocol,
                verdict,
                timestamp_nanos: dto.time_nanos,
            },
            facts: RowFacts {
                decided_by,
                incoming: false,
                country: None,
            },
            rule,
        })
    }
}

/// Split a wire destination into an address and an optional host name.
///
/// A bare IP lands in `ip`; a host name fills `host` and leaves the address
/// unspecified (`0.0.0.0`) because the wire event carries no resolved address.
///
/// # Errors
///
/// Returns a domain error when `destination` is empty or not a valid host.
pub fn split_destination(
    destination: &str,
) -> Result<(IpAddr, Option<Host>), crate::domain::value::DomainError> {
    if destination.is_empty() {
        return Err(crate::domain::value::DomainError::Invalid {
            kind: "destination",
            reason: "empty",
        });
    }
    if let Ok(ip) = destination.parse::<IpAddr>() {
        return Ok((ip, None));
    }
    let host = destination.parse::<Host>()?;
    let ip = host
        .as_ip()
        .unwrap_or(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
    Ok((ip, Some(host)))
}

/// The file name of a process path, or the whole text when it has no slash.
#[must_use]
pub fn app_name(path: &str) -> &str {
    path.rsplit('/')
        .find(|segment| !segment.is_empty())
        .unwrap_or(path)
}

/// Pieces of a relative-time label, computed without reading a clock.
#[must_use]
pub fn relative_time_label(time_nanos: i64, now_nanos: i64) -> String {
    const NANOS: i64 = 1_000_000_000;
    let ago = now_nanos.saturating_sub(time_nanos).max(0) / NANOS;
    if ago < 10 {
        return "Just now".to_owned();
    }
    if ago < 60 {
        return format!("{ago} seconds ago");
    }
    let minutes = ago / 60;
    if minutes < 60 {
        return plural_ago(minutes, "minute");
    }
    let hours = minutes / 60;
    if hours < 24 {
        return plural_ago(hours, "hour");
    }
    plural_ago(hours / 24, "day")
}

fn plural_ago(count: i64, unit: &str) -> String {
    if count == 1 {
        format!("1 {unit} ago")
    } else {
        format!("{count} {unit}s ago")
    }
}

/// Decimal number with thousands separators: 1234567 -> "1,234,567".
#[must_use]
pub fn count_label(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The pre-formatted badge text for a verdict and decider.
#[must_use]
pub fn decision_badge(verdict: Verdict, decided_by: DecidedBy, rule: Option<&RuleName>) -> String {
    let mut text = match verdict {
        Verdict::Allow => "allowed".to_owned(),
        Verdict::Deny => "denied".to_owned(),
        Verdict::Reject => "rejected".to_owned(),
    };
    if decided_by == DecidedBy::Silent {
        text.push_str(" · silent");
    } else if decided_by == DecidedBy::Rule && rule.is_some() {
        text.push_str(" · rule");
    }
    text
}

/// Visual tone of a row badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeTone {
    /// Green allow.
    Allow,
    /// Red deny/reject.
    Deny,
    /// Amber silent-mode decision.
    Silent,
    /// Neutral group heading.
    Neutral,
}

/// The badge tone for an event.
#[must_use]
pub const fn badge_tone(verdict: Verdict, decided_by: DecidedBy) -> BadgeTone {
    if matches!(decided_by, DecidedBy::Silent) {
        return BadgeTone::Silent;
    }
    match verdict {
        Verdict::Allow => BadgeTone::Allow,
        Verdict::Deny | Verdict::Reject => BadgeTone::Deny,
    }
}

/// A focus button on a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusActionVm {
    /// Query-shaped token, also used as the click payload.
    pub token: String,
    /// Accessible label and tooltip.
    pub aria: String,
}

/// One group heading in the flat list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupVm {
    /// Stable group key.
    pub key: String,
    /// Text shown to the user.
    pub label: String,
    /// "12 connections · 10 allowed · 2 denied".
    pub counts_label: String,
    /// "example.com 2, Local Network 1" for the child groups, or empty.
    pub children_label: String,
    /// Focus narrowing for this group when one applies.
    pub focus: Option<FocusActionVm>,
}

/// Whether a flat list row is a group heading or one event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    /// A group heading.
    Group,
    /// One connection event.
    Event,
}

/// What one flat list slot refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowRef {
    /// Index into [`ConnectionsVm::groups`].
    Group {
        /// Group index.
        index: usize,
    },
    /// Index into the model's event window at the time the VM was built.
    Event {
        /// Event index (newest first).
        index: usize,
    },
}

/// A fully formatted list row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListRowVm {
    /// Element id (unique in the list).
    pub id: String,
    /// Group heading or event row.
    pub kind: RowKind,
    /// Main text (app name or group label).
    pub primary: String,
    /// Secondary text (destination or child-group summary).
    pub secondary: String,
    /// Detail text ("tcp · 443" or group counts).
    pub detail: String,
    /// Relative time or empty on a group heading.
    pub meta: String,
    /// Verdict badge or empty on a group heading.
    pub badge: String,
    /// Badge colour tone.
    pub tone: BadgeTone,
    /// Whether this event is selected.
    pub selected: bool,
    /// Focus narrowing offered by this row.
    pub focus: Option<FocusActionVm>,
    /// Process path to copy (event rows only).
    pub copy_process: Option<String>,
    /// Host name to copy (event rows only).
    pub copy_host: Option<String>,
    /// IP address to copy (event rows only).
    pub copy_ip: Option<String>,
    /// Event id for actions (event rows only).
    pub seq: Option<u64>,
}

/// Optional columns painted on one event row, chosen from the window width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowColumns {
    /// Show the transport and port detail (`tcp · 443`).
    pub detail: bool,
    /// Show the relative timestamp.
    pub meta: bool,
    /// Show the verdict badge.
    pub badge: bool,
}

/// Monitor sidebar width in logical pixels, matching `assets/css/monitor.css`.
const SIDEBAR_WIDTH: f32 = 196.0;
/// Monitor inspector width in logical pixels, matching `assets/css/monitor.css`.
const INSPECTOR_WIDTH: f32 = 336.0;
/// Window width above which the inspector keeps its third grid column.
const INSPECTOR_SIDE_MIN_WINDOW: f32 = 1000.0;
/// Horizontal padding of one native row (`px_3` on both sides).
const ROW_PADDING: f32 = 24.0;
/// Minimum row content width that still fits app, destination, detail, time and badge.
const ROW_FULL_MIN: f32 = 430.0;
/// Minimum row content width that still fits app, destination, detail and badge.
const ROW_COMPACT_MIN: f32 = 260.0;

/// Choose the columns an event row can paint at `window_width` logical pixels
/// without squeezing the application and destination out of view.
///
/// `inspector` is true when a connection is selected, because the inspector
/// keeps its side column only on wide windows and otherwise stacks below.
#[must_use]
pub const fn row_columns(window_width: f32, inspector: bool) -> RowColumns {
    let side_inspector = inspector && window_width > INSPECTOR_SIDE_MIN_WINDOW;
    let main = window_width - SIDEBAR_WIDTH - if side_inspector { INSPECTOR_WIDTH } else { 0.0 };
    let content = main - ROW_PADDING;
    if content >= ROW_FULL_MIN {
        RowColumns {
            detail: true,
            meta: true,
            badge: true,
        }
    } else if content >= ROW_COMPACT_MIN {
        RowColumns {
            detail: true,
            meta: false,
            badge: true,
        }
    } else {
        RowColumns {
            detail: false,
            meta: false,
            badge: true,
        }
    }
}

/// Counts shown on the filter chips, over the events passing the focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FilterCounts {
    /// Every event in focus.
    pub all: u64,
    /// Allowed events in focus.
    pub allowed: u64,
    /// Denied or rejected events in focus.
    pub denied: u64,
    /// Silent-mode events in focus.
    pub silent: u64,
}

/// One filter chip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterChipVm {
    /// Stable key for the click handler.
    pub key: &'static str,
    /// Label text.
    pub label: &'static str,
    /// Pre-formatted count badge.
    pub count_label: String,
    /// Whether the chip is pressed.
    pub pressed: bool,
}

/// One removable search chip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChipVm {
    /// Token text (without the negation dash).
    pub text: String,
    /// Whether the token is negated.
    pub negated: bool,
    /// Position in the query, used by the remove handler.
    pub index: usize,
}

/// The built view model of the whole Connections screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionsVm {
    /// Flat list rows (group headings interleaved with events).
    pub rows: Vec<RowRef>,
    /// Top-level group headings.
    pub groups: Vec<GroupVm>,
    /// Filter chip counts.
    pub counts: FilterCounts,
    /// Filter chips in display order.
    pub chips: Vec<FilterChipVm>,
    /// Search token chips (uncapped; the HTML layer caps the visible ones).
    pub search_chips: Vec<ChipVm>,
    /// Number of active search tokens.
    pub active_filters: usize,
    /// "3 filters" or empty.
    pub active_filters_label: String,
    /// Focus breadcrumb, if a focus is active.
    pub focus: Option<FocusActionVm>,
    /// Short focus label for the breadcrumb (`firefox`, `example.com`), if any.
    pub focus_label: Option<String>,
    /// Currently selected group-by.
    pub group_by: GroupBy,
    /// Events kept in the window.
    pub total_events: usize,
    /// Events passing search and focus.
    pub filtered_events: usize,
    /// "4,812 connections · 212 denied · 3 silent".
    pub summary: String,
}

impl Default for ConnectionsVm {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            groups: Vec::new(),
            counts: FilterCounts::default(),
            chips: Vec::new(),
            search_chips: Vec::new(),
            active_filters: 0,
            active_filters_label: String::new(),
            focus: None,
            focus_label: None,
            group_by: GroupBy::App,
            total_events: 0,
            filtered_events: 0,
            summary: String::new(),
        }
    }
}

/// Parse a focus token emitted by a row button.
#[must_use]
pub fn focus_from_token(token: &str) -> Option<FocusTarget> {
    if let Some(path) = token.strip_prefix("app:") {
        return (!path.is_empty()).then(|| FocusTarget::process(path));
    }
    if let Some(domain) = token.strip_prefix("domain:") {
        return (!domain.is_empty()).then(|| FocusTarget::domain(domain));
    }
    if let Some(host) = token.strip_prefix("host:") {
        return (!host.is_empty()).then(|| FocusTarget::host(host));
    }
    let ip = token.strip_prefix("ip:")?.parse::<IpAddr>().ok()?;
    Some(FocusTarget::ip(ip))
}

/// Why the rule list could not be shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RulesStatusVm {
    /// The agent has not answered yet.
    Loading,
    /// The agent could not answer; the text explains why.
    Unavailable(String),
    /// Rules were loaded.
    Loaded,
}

/// One rule row in the inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleRowVm {
    /// Rule name (wire identifier for toggle/delete).
    pub name: String,
    /// Free-text description the rule editor starts from.
    pub description: String,
    /// Plain-language summary (`allow domain spotify.com`).
    pub summary: String,
    /// Verdict for the dot colour.
    pub verdict: Verdict,
    /// Whether the rule is enabled.
    pub enabled: bool,
    /// Whether this rule decides the connection.
    pub active: bool,
    /// Why the rule is inactive, pre-formatted; empty when active.
    pub inactive_reason: String,
}

/// The Rules section of the inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RulesSectionVm {
    /// Loading / unavailable / loaded.
    pub status: RulesStatusVm,
    /// Matching rules in evaluation order.
    pub rows: Vec<RuleRowVm>,
    /// Note shown when loaded with no matching rule.
    pub empty_note: Option<String>,
}

/// The inspector pane for one selected event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectorVm {
    /// Event id the inspector describes.
    pub seq: u64,
    /// Heading (app name).
    pub title: String,
    /// Sub-heading (destination).
    pub subtitle: String,
    /// Label/value detail rows.
    pub details: Vec<(String, String)>,
    /// Rules matching the connection.
    pub rules: RulesSectionVm,
}

/// Human-readable group-by name.
#[must_use]
pub const fn group_by_label(by: GroupBy) -> &'static str {
    match by {
        GroupBy::App => "App",
        GroupBy::Domain => "Domain",
        GroupBy::Country => "Country",
    }
}

/// Build the inspector detail rows for one event at `now_nanos`.
#[must_use]
pub fn inspector_details(event: &ConnectionEvent, now_nanos: i64) -> Vec<(String, String)> {
    let row = &event.row;
    let process = row
        .process
        .as_ref()
        .map_or_else(|| "Unknown".to_owned(), |p| p.as_str().to_owned());
    let destination = destination_label(row);
    let mut details = vec![
        ("Process".to_owned(), process),
        ("Destination".to_owned(), destination),
        ("Address".to_owned(), format!("{}:{}", row.ip, row.port.0)),
        ("Protocol".to_owned(), row.protocol.to_string()),
        (
            "Verdict".to_owned(),
            decision_badge(row.verdict, event.facts.decided_by, event.rule.as_ref()),
        ),
        (
            "Time".to_owned(),
            relative_time_label(row.timestamp_nanos, now_nanos),
        ),
    ];
    if let Some(rule) = &event.rule {
        details.push(("Rule".to_owned(), rule.to_string()));
    }
    details
}

/// Destination text shown for a row or the inspector.
#[must_use]
pub fn destination_label(row: &EventRow) -> String {
    match &row.host {
        Some(host) if host.as_ip().is_none() => host.to_string(),
        _ => row.ip.to_string(),
    }
}

/// A partial connection aggregate reconstructed from an event row so the pure
/// rule-matching domain functions can run on it.
///
/// An event carries no source address, owner or pid; those fields are filled
/// with unspecified values, which only matters for operators that test them.
#[must_use]
pub fn connection_from_event(event: &ConnectionEvent) -> Connection {
    Connection {
        protocol: event.row.protocol,
        src_ip: IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
        src_port: Port(0),
        dst_ip: event.row.ip,
        dst_host: event.row.host.clone(),
        dst_port: event.row.port,
        uid: Uid(u32::MAX),
        pid: Pid(u32::MAX),
        process_path: event.row.process.clone(),
        detail: None,
    }
}

/// Convert a domain rule back into the wire shape for `Request::SaveRule`.
#[must_use]
pub fn rule_to_dto(rule: &Rule) -> RuleDto {
    RuleDto {
        name: rule.name.to_string(),
        description: rule.description.clone(),
        enabled: rule.enabled,
        precedence: rule.precedence,
        nolog: rule.nolog,
        action: rule.verdict.as_str().to_owned(),
        duration: rule.duration.to_string(),
        operator: operator_to_dto(&rule.operator),
        created: rule.created,
    }
}

fn operator_to_dto(op: &Operator) -> OperatorDto {
    OperatorDto {
        kind: op.kind().as_str().to_owned(),
        operand: op.operand().as_wire().into_owned(),
        data: op.data().to_owned(),
        sensitive: op.sensitive(),
        list: op.children().iter().map(operator_to_dto).collect(),
    }
}

/// Build the rule a context-menu Allow/Deny would create for one event.
///
/// Prefers process + destination host, then process-only, then host-only, so
/// an event with an unknown process or unresolved host still yields the
/// narrowest rule it can.
///
/// # Errors
///
/// Fails with the domain error of the last attempted scope when the event has
/// neither a process path nor a destination host.
pub fn rule_for_event(
    event: &ConnectionEvent,
    verdict: Verdict,
    duration: RuleDuration,
    now: i64,
) -> Result<Rule, crate::domain::value::DomainError> {
    use crate::domain::rule::{RuleScope, build_rule};
    let conn = connection_from_event(event);
    let mut last = None;
    for scope in [
        RuleScope::ProcessAndHost,
        RuleScope::ProcessAny,
        RuleScope::HostAnyProcess,
    ] {
        match build_rule(&conn, scope, verdict, duration, now) {
            Ok(rule) => return Ok(rule),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or(crate::domain::value::DomainError::Invalid {
        kind: "rule",
        reason: "no usable scope",
    }))
}

/// Format the inactive reason of a rule applicability, or empty when active.
#[must_use]
pub fn inactive_reason_label(reason: Option<&crate::domain::tidy::InactiveReason>) -> String {
    use crate::domain::tidy::InactiveReason;
    match reason {
        None => String::new(),
        Some(InactiveReason::Disabled) => "Disabled".to_owned(),
        Some(InactiveReason::Expired) => "Expired".to_owned(),
        Some(InactiveReason::ShadowedBy(name)) => format!("Shadowed by {name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{RowColumns, row_columns};

    const FULL: RowColumns = RowColumns {
        detail: true,
        meta: true,
        badge: true,
    };
    const COMPACT: RowColumns = RowColumns {
        detail: true,
        meta: false,
        badge: true,
    };
    const MINIMAL: RowColumns = RowColumns {
        detail: false,
        meta: false,
        badge: true,
    };

    #[test]
    fn narrow_monitor_rows_drop_meta_before_app_and_destination() {
        assert_eq!(
            row_columns(731.0, false),
            FULL,
            "audit window fits all columns"
        );
        assert_eq!(
            row_columns(1100.0, true),
            FULL,
            "default window with inspector"
        );
        assert_eq!(
            row_columns(1001.0, true),
            FULL,
            "just above sidebar inspector"
        );
        assert_eq!(row_columns(600.0, false), COMPACT, "meta goes first");
        assert_eq!(row_columns(420.0, true), MINIMAL, "detail goes last");
        assert_eq!(row_columns(360.0, false), MINIMAL, "badge alone survives");
        assert!(row_columns(0.0, false).badge, "badge never disappears");
    }

    #[test]
    fn selected_compact_window_does_not_reserve_the_side_inspector() {
        // Below the CSS breakpoint the inspector stacks under the list, so the
        // row keeps the width of the full main column.
        assert_eq!(row_columns(900.0, true), FULL);
        assert_eq!(row_columns(1000.0, true), FULL);
    }
}
