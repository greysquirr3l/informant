//! Connection event window and view state for the monitor.
//!
//! Pure application code: events are parsed into domain rows at the boundary,
//! the window is bounded to [`MAX_WINDOW_EVENTS`], and the view model is built
//! from the domain search/group/tidy functions. The adapter calls `refresh`
//! with an explicit clock after every mutation.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::application::connections_sort::{SortColumn, SortSpec};
use crate::application::connections_vm::{
    BadgeTone, ChipVm, ConnectionEvent, ConnectionsVm, FilterChipVm, FilterCounts, FilterKey,
    FocusActionVm, FocusTarget, GroupVm, InspectorVm, ListRowVm, MAX_CHILD_GROUPS,
    MAX_WINDOW_EVENTS, RowKind, RowRef, RuleRowVm, RulesSectionVm, RulesStatusVm, app_name,
    badge_tone, connection_from_event, count_label, decision_badge, destination_label,
    focus_from_token, inactive_reason_label, inspector_details, relative_time_label,
};
use crate::application::country_lookup::{Country, DynCountryLookup};
use crate::application::ipc::EventDto;
use crate::application::query_events::StoredEvent;
#[cfg(test)]
use crate::domain::connection::EventRow;
use crate::domain::rule::Rule;
#[cfg(test)]
use crate::domain::search::RowFacts;
use crate::domain::search::{self, DecidedBy, Group, GroupBy, Query, Term, Token};
use crate::domain::tidy::{rule_summary, rules_for_connection};
#[cfg(test)]
use crate::domain::value::RuleName;
use crate::domain::value::Verdict;

/// The loaded state of the rule list shown in the inspector.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum RulesState {
    #[default]
    Loading,
    Unavailable(String),
    Loaded(Vec<Rule>),
}

/// The Connections screen's state: event window, filters and selection.
#[derive(Debug)]
pub struct ConnectionsModel {
    events: Vec<ConnectionEvent>,
    next_seq: u64,
    query: Query,
    focus: Option<FocusTarget>,
    group_by: GroupBy,
    sort: SortSpec,
    selected: Option<u64>,
    rules: RulesState,
    country: Option<DynCountryLookup>,
    vm: Arc<ConnectionsVm>,
    dirty: bool,
    now_nanos: i64,
    utc_offset_secs: i32,
}

impl Default for ConnectionsModel {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectionsModel {
    /// An empty model grouped by app.
    #[must_use]
    pub fn new() -> Self {
        Self {
            events: Vec::new(),
            next_seq: 1,
            query: Query::default(),
            focus: None,
            group_by: GroupBy::App,
            sort: SortSpec::default(),
            selected: None,
            rules: RulesState::Loading,
            country: None,
            vm: Arc::new(ConnectionsVm::default()),
            dirty: true,
            now_nanos: 0,
            utc_offset_secs: 0,
        }
    }

    /// Number of events currently kept.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn event_count(&self) -> usize {
        self.events.len()
    }

    /// The active search query.
    #[must_use]
    pub const fn query(&self) -> &Query {
        &self.query
    }

    /// The active focus narrowing.
    #[must_use]
    pub const fn focus(&self) -> Option<&FocusTarget> {
        self.focus.as_ref()
    }

    /// The active grouping.
    #[must_use]
    pub const fn group_by(&self) -> GroupBy {
        self.group_by
    }

    /// The active column sort.
    #[must_use]
    pub const fn sort(&self) -> SortSpec {
        self.sort
    }

    /// Click on a column header: sort by it, or flip its direction.
    pub const fn click_sort(&mut self, column: SortColumn) {
        self.sort = self.sort.clicked(column);
        self.dirty = true;
    }

    /// The selected event id, if any.
    #[must_use]
    pub const fn selected(&self) -> Option<u64> {
        self.selected
    }

    /// The latest view model.
    #[must_use]
    pub fn vm(&self) -> Arc<ConnectionsVm> {
        Arc::clone(&self.vm)
    }

    /// Every kept event, newest first.
    #[must_use]
    pub fn events(&self) -> &[ConnectionEvent] {
        &self.events
    }

    /// Find one kept event by id.
    #[must_use]
    pub fn event(&self, seq: u64) -> Option<&ConnectionEvent> {
        self.events.iter().find(|event| event.seq == seq)
    }

    /// Parse and add live wire events. Malformed events are skipped.
    pub fn ingest_live(&mut self, dtos: impl IntoIterator<Item = EventDto>) -> usize {
        let mut incoming = Vec::new();
        for dto in dtos {
            let seq = self.next_seq;
            match ConnectionEvent::try_from_dto(seq, &dto) {
                Ok(event) => {
                    self.next_seq = self.next_seq.wrapping_add(1).max(1);
                    incoming.push(event);
                }
                Err(error) => {
                    tracing::debug!(%error, "skipping malformed live event");
                }
            }
        }
        self.finish_ingest(incoming)
    }

    /// Add one stored history page.
    pub fn ingest_stored(&mut self, stored: Vec<StoredEvent>) -> usize {
        let mut incoming = Vec::with_capacity(stored.len());
        for row in stored {
            let seq = self.next_seq;
            self.next_seq = self.next_seq.wrapping_add(1).max(1);
            incoming.push(ConnectionEvent::from_stored(seq, row));
        }
        self.finish_ingest(incoming)
    }

    /// Add already-parsed rows, assigning ids. Used by fixtures and bulk loads.
    #[cfg(test)]
    pub(crate) fn ingest_parts(
        &mut self,
        parts: Vec<(EventRow, RowFacts, Option<RuleName>)>,
    ) -> usize {
        let mut incoming = Vec::with_capacity(parts.len());
        for (row, facts, rule) in parts {
            let seq = self.next_seq;
            self.next_seq = self.next_seq.wrapping_add(1).max(1);
            incoming.push(ConnectionEvent {
                seq,
                row,
                facts,
                rule,
            });
        }
        self.finish_ingest(incoming)
    }

    /// Attach the country lookup. Events already in the window without a
    /// country are resolved once now; later events resolve when ingested.
    pub fn set_country_lookup(&mut self, mut lookup: DynCountryLookup) {
        for event in &mut self.events {
            Self::fill_country(&mut lookup, event);
        }
        self.country = Some(lookup);
        self.dirty = true;
    }

    fn fill_country(lookup: &mut DynCountryLookup, event: &mut ConnectionEvent) {
        if event.facts.country.is_some() {
            return;
        }
        if let Some(Country::Code(code)) = lookup.resolve(event.row.ip) {
            event.facts.country = Some(code);
        }
    }

    fn finish_ingest(&mut self, mut incoming: Vec<ConnectionEvent>) -> usize {
        let added = incoming.len();
        if added > 0 {
            if let Some(lookup) = self.country.as_mut() {
                for event in &mut incoming {
                    Self::fill_country(lookup, event);
                }
            }
            self.events.append(&mut incoming);
            // Newest first; seq breaks ties so the order never depends on arrival.
            self.events.sort_by(|a, b| {
                b.row
                    .timestamp_nanos
                    .cmp(&a.row.timestamp_nanos)
                    .then_with(|| b.seq.cmp(&a.seq))
            });
            if self.events.len() > MAX_WINDOW_EVENTS {
                self.events.truncate(MAX_WINDOW_EVENTS);
            }
            self.dirty = true;
        }
        added
    }

    /// Replace the search query.
    pub fn set_query(&mut self, query: Query) {
        if self.query != query {
            self.query = query;
            self.dirty = true;
        }
    }

    /// Replace the grouping.
    pub fn set_group_by(&mut self, group_by: GroupBy) {
        if self.group_by != group_by {
            self.group_by = group_by;
            self.dirty = true;
        }
    }

    /// Replace the focus narrowing.
    pub fn set_focus(&mut self, focus: Option<FocusTarget>) {
        if self.focus != focus {
            self.focus = focus;
            self.dirty = true;
        }
    }

    /// Remove the focus narrowing (breadcrumb clear).
    pub fn clear_focus(&mut self) {
        self.set_focus(None);
    }

    /// Clear the search query and the focus.
    pub fn clear_filters(&mut self) {
        if !self.query.is_empty() || self.focus.is_some() {
            self.query = Query::default();
            self.focus = None;
            self.dirty = true;
        }
    }

    /// Toggle one verdict filter chip. Clicking a pressed chip returns to All.
    pub fn toggle_filter(&mut self, key: FilterKey) {
        let pressed = self.filter_pressed(key);
        let keep =
            |token: &Token| !matches!(token.term, Term::Denied | Term::Allowed | Term::Silent);
        let mut tokens: Vec<Token> = self
            .query
            .tokens
            .iter()
            .filter(|token| keep(token))
            .cloned()
            .collect();
        if key != FilterKey::All && !pressed {
            let term = match key {
                FilterKey::Denied => Term::Denied,
                FilterKey::Allowed => Term::Allowed,
                FilterKey::Silent => Term::Silent,
                FilterKey::All => return,
            };
            tokens.push(Token {
                negated: false,
                term,
            });
        }
        let next = Query { tokens };
        if next != self.query {
            self.query = next;
            self.dirty = true;
        }
    }

    fn filter_pressed(&self, key: FilterKey) -> bool {
        let positive = |wanted: fn(&Term) -> bool| {
            self.query
                .tokens
                .iter()
                .any(|token| !token.negated && wanted(&token.term))
        };
        let denied = positive(|t| matches!(t, Term::Denied));
        let allowed = positive(|t| matches!(t, Term::Allowed));
        let silent = positive(|t| matches!(t, Term::Silent));
        match key {
            FilterKey::All => !(denied || allowed || silent),
            FilterKey::Denied => denied,
            FilterKey::Allowed => allowed,
            FilterKey::Silent => silent,
        }
    }

    /// Remove one search token by position.
    pub fn remove_chip(&mut self, index: usize) {
        let next = self.query.without(index);
        if next != self.query {
            self.query = next;
            self.dirty = true;
        }
    }

    /// Set the selected event (or clear the selection).
    pub fn select(&mut self, seq: Option<u64>) {
        if self.selected != seq {
            self.selected = seq;
            self.dirty = true;
        }
    }

    /// Apply a focus token such as `app:/usr/bin/curl`, `domain:example.com`,
    /// `host:...` or `ip:...`. Unknown tokens are ignored.
    pub fn focus_token(&mut self, token: &str) {
        if let Some(target) = focus_from_token(token) {
            self.set_focus(Some(target));
        }
    }

    /// Record the rules loaded from the agent.
    pub fn set_rules_loaded(&mut self, rules: Vec<Rule>) {
        self.rules = RulesState::Loaded(rules);
    }

    /// Record that the agent could not answer the rule list.
    pub fn set_rules_unavailable(&mut self, reason: String) {
        self.rules = RulesState::Unavailable(reason);
    }

    /// Record that the rule list is being fetched.
    pub fn set_rules_loading(&mut self) {
        self.rules = RulesState::Loading;
    }

    /// Set the clock the view model formats relative times against, and
    /// rebuild the view model when a filter changed since the last call.
    pub fn refresh(&mut self, now_nanos: i64, utc_offset_secs: i32) {
        self.now_nanos = now_nanos;
        self.utc_offset_secs = utc_offset_secs;
        if self.dirty {
            self.vm = Arc::new(self.build_vm());
            self.dirty = false;
        }
    }

    /// The clock the latest refresh used.
    #[must_use]
    pub const fn now_nanos(&self) -> i64 {
        self.now_nanos
    }

    fn build_vm(&self) -> ConnectionsVm {
        let focus_matches: Vec<usize> = self
            .events
            .iter()
            .enumerate()
            .filter(|(_, event)| self.focus.as_ref().is_none_or(|f| f.matches(&event.row)))
            .map(|(index, _)| index)
            .collect();
        let counts = self.count_focus(&focus_matches);
        let kept: Vec<usize> = focus_matches
            .iter()
            .copied()
            .filter(|&index| {
                self.events.get(index).is_some_and(|event| {
                    search::matches(
                        &self.query,
                        &event.row,
                        &event.facts,
                        self.now_nanos,
                        self.utc_offset_secs,
                    )
                })
            })
            .collect();
        let groups = search::group(
            kept.iter()
                .filter_map(|&index| self.events.get(index).map(|e| (&e.row, &e.facts))),
            self.group_by,
            MAX_CHILD_GROUPS,
        );
        let mut buckets: HashMap<String, Vec<usize>> = HashMap::new();
        for &index in &kept {
            if let Some(event) = self.events.get(index) {
                let (key, _) = search::top_group_key(&event.row, event.facts, self.group_by);
                buckets.entry(key).or_default().push(index);
            }
        }
        if !self.sort.is_default() {
            for indices in buckets.values_mut() {
                indices.sort_by(|&a, &b| match (self.events.get(a), self.events.get(b)) {
                    (Some(a), Some(b)) => self.sort.compare(a, b),
                    _ => std::cmp::Ordering::Equal,
                });
            }
        }
        let mut rows = Vec::with_capacity(kept.len().saturating_add(groups.len()));
        let mut group_vms = Vec::with_capacity(groups.len());
        for (group_index, group) in groups.iter().enumerate() {
            group_vms.push(self.group_vm(group));
            rows.push(RowRef::Group { index: group_index });
            if let Some(indices) = buckets.get(&group.key) {
                for &index in indices {
                    rows.push(RowRef::Event { index });
                }
            }
        }
        let (search_chips, active_filters, active_filters_label) = self.chips_vm();
        let chips = self.filter_chips_vm(&counts);
        let focus = self.focus.as_ref().map(focus_action);
        let filtered = kept.len();
        let summary = format!(
            "{} {} · {} denied · {} silent",
            count_label(u64::try_from(filtered).unwrap_or(u64::MAX)),
            if filtered == 1 {
                "connection"
            } else {
                "connections"
            },
            counts.denied,
            counts.silent
        );
        ConnectionsVm {
            rows,
            groups: group_vms,
            counts,
            chips,
            search_chips,
            active_filters,
            active_filters_label,
            focus,
            focus_label: self.focus.as_ref().map(|f| f.label.clone()),
            group_by: self.group_by,
            total_events: self.events.len(),
            filtered_events: filtered,
            summary,
        }
    }

    fn count_focus(&self, indices: &[usize]) -> FilterCounts {
        let mut counts = FilterCounts::default();
        for &index in indices {
            let Some(event) = self.events.get(index) else {
                continue;
            };
            counts.all = counts.all.saturating_add(1);
            match event.row.verdict {
                Verdict::Allow => counts.allowed = counts.allowed.saturating_add(1),
                Verdict::Deny | Verdict::Reject => {
                    counts.denied = counts.denied.saturating_add(1);
                }
            }
            if matches!(event.facts.decided_by, DecidedBy::Silent) {
                counts.silent = counts.silent.saturating_add(1);
            }
        }
        counts
    }

    fn group_vm(&self, group: &Group) -> GroupVm {
        let children_label = group
            .children
            .iter()
            .map(|child| format!("{} {}", child.label, count_label(u64::from(child.count))))
            .collect::<Vec<_>>()
            .join(", ");
        GroupVm {
            key: group.key.clone(),
            label: group.label.clone(),
            counts_label: format!(
                "{} {} · {} allowed · {} denied",
                count_label(u64::from(group.count)),
                if group.count == 1 {
                    "connection"
                } else {
                    "connections"
                },
                count_label(u64::from(group.allowed)),
                count_label(u64::from(group.denied))
            ),
            children_label,
            focus: self.group_focus(group),
        }
    }

    fn group_focus(&self, group: &Group) -> Option<FocusActionVm> {
        match self.group_by {
            GroupBy::App if group.key != "unknown" => {
                Some(focus_action(&FocusTarget::process(&group.key)))
            }
            GroupBy::Domain => match group.key.as_str() {
                "unknown" | "local-network" | "incoming" => None,
                key => {
                    let target = key
                        .parse::<std::net::IpAddr>()
                        .map_or_else(|_| FocusTarget::domain(key), FocusTarget::ip);
                    Some(focus_action(&target))
                }
            },
            GroupBy::Country | GroupBy::App => None,
        }
    }

    fn chips_vm(&self) -> (Vec<ChipVm>, usize, String) {
        let chips: Vec<ChipVm> = self
            .query
            .chips()
            .into_iter()
            .enumerate()
            .map(|(index, chip)| ChipVm {
                text: chip.text,
                negated: chip.negated,
                index,
            })
            .collect();
        let count = chips.len();
        let label = if count == 0 {
            String::new()
        } else if count == 1 {
            "1 filter".to_owned()
        } else {
            format!("{count} filters")
        };
        (chips, count, label)
    }

    fn filter_chips_vm(&self, counts: &FilterCounts) -> Vec<FilterChipVm> {
        let chip = |key: FilterKey, label: &'static str, count: u64| FilterChipVm {
            key: key.key(),
            label,
            count_label: count_label(count),
            pressed: self.filter_pressed(key),
        };
        vec![
            chip(FilterKey::All, "All", counts.all),
            chip(FilterKey::Denied, "Denied", counts.denied),
            chip(FilterKey::Allowed, "Allowed", counts.allowed),
            chip(FilterKey::Silent, "Silent", counts.silent),
        ]
    }

    /// Format one flat list row from the current view model.
    #[must_use]
    pub fn row_vm(&self, row_index: usize) -> Option<ListRowVm> {
        let row_ref = *self.vm.rows.get(row_index)?;
        match row_ref {
            RowRef::Group { index } => {
                let group = self.vm.groups.get(index)?;
                Some(ListRowVm {
                    id: format!("group-{}", group.key),
                    kind: RowKind::Group,
                    primary: group.label.clone(),
                    secondary: group.children_label.clone(),
                    detail: group.counts_label.clone(),
                    meta: String::new(),
                    badge: String::new(),
                    tone: BadgeTone::Neutral,
                    selected: false,
                    focus: group.focus.clone(),
                    copy_process: None,
                    copy_host: None,
                    copy_ip: None,
                    seq: None,
                })
            }
            RowRef::Event { index } => {
                let event = self.events.get(index)?;
                Some(self.event_row_vm(event))
            }
        }
    }

    /// Format the list row for the event with id `seq`, if it is visible in
    /// the current view model (used by the row context menu).
    #[must_use]
    pub fn row_vm_for_seq(&self, seq: u64) -> Option<ListRowVm> {
        let index = self.vm.rows.iter().position(|row| match row {
            RowRef::Event { index } => self
                .events
                .get(*index)
                .is_some_and(|event| event.seq == seq),
            RowRef::Group { .. } => false,
        })?;
        self.row_vm(index)
    }

    /// The wire shape of one loaded rule, for editing it from the inspector.
    #[must_use]
    pub fn rule_dto_by_name(&self, name: &str) -> Option<crate::application::ipc::RuleDto> {
        let RulesState::Loaded(rules) = &self.rules else {
            return None;
        };
        rules
            .iter()
            .find(|rule| rule.name.as_str() == name)
            .map(crate::application::connections_vm::rule_to_dto)
    }

    fn event_row_vm(&self, event: &ConnectionEvent) -> ListRowVm {
        let row = &event.row;
        let primary = row.process.as_ref().map_or_else(
            || "Unknown process".to_owned(),
            |p| app_name(p.as_str()).to_owned(),
        );
        let copy_ip = (!row.ip.is_unspecified()).then(|| row.ip.to_string());
        ListRowVm {
            id: format!("event-{}", event.seq),
            kind: RowKind::Event,
            primary,
            secondary: destination_label(row),
            detail: format!("{} · {}", row.protocol.as_str(), row.port.0),
            meta: relative_time_label(row.timestamp_nanos, self.now_nanos),
            badge: decision_badge(row.verdict, event.facts.decided_by, event.rule.as_ref()),
            tone: badge_tone(row.verdict, event.facts.decided_by),
            selected: self.selected == Some(event.seq),
            focus: event_focus(event),
            copy_process: row.process.as_ref().map(|p| p.as_str().to_owned()),
            copy_host: row.host.as_ref().map(|h| h.as_str().to_owned()),
            copy_ip,
            seq: Some(event.seq),
        }
    }

    /// The inspector for the selected event, if one is selected and still kept.
    #[must_use]
    pub fn inspector_vm(&self) -> Option<InspectorVm> {
        let seq = self.selected?;
        let event = self.event(seq)?;
        let rules = self.rules_section(event);
        Some(InspectorVm {
            seq: event.seq,
            title: event.row.process.as_ref().map_or_else(
                || "Unknown process".to_owned(),
                |p| app_name(p.as_str()).to_owned(),
            ),
            subtitle: destination_label(&event.row),
            details: inspector_details(event, self.now_nanos),
            rules,
        })
    }

    fn rules_section(&self, event: &ConnectionEvent) -> RulesSectionVm {
        match &self.rules {
            RulesState::Loading => RulesSectionVm {
                status: RulesStatusVm::Loading,
                rows: Vec::new(),
                empty_note: None,
            },
            RulesState::Unavailable(reason) => RulesSectionVm {
                status: RulesStatusVm::Unavailable(reason.clone()),
                rows: Vec::new(),
                empty_note: None,
            },
            RulesState::Loaded(rules) => {
                let conn = connection_from_event(event);
                let now_secs = self.now_nanos.div_euclid(1_000_000_000);
                let apps = rules_for_connection(rules, &conn, now_secs);
                let by_name: BTreeMap<&str, &Rule> = rules
                    .iter()
                    .map(|rule| (rule.name.as_str(), rule))
                    .collect();
                let mut rows = Vec::with_capacity(apps.len());
                for app in &apps {
                    let Some(rule) = by_name.get(app.name.as_str()) else {
                        continue;
                    };
                    let summary = rule_summary(rule);
                    rows.push(RuleRowVm {
                        name: rule.name.to_string(),
                        description: rule.description.clone(),
                        summary: summary.text,
                        verdict: summary.verdict,
                        enabled: rule.enabled,
                        active: app.active,
                        inactive_reason: if app.active {
                            String::new()
                        } else {
                            inactive_reason_label(app.inactive_reason.as_ref())
                        },
                    });
                }
                let empty_note = if rows.is_empty() {
                    Some("No rule matches this connection.".to_owned())
                } else {
                    None
                };
                RulesSectionVm {
                    status: RulesStatusVm::Loaded,
                    rows,
                    empty_note,
                }
            }
        }
    }
}

fn focus_action(target: &FocusTarget) -> FocusActionVm {
    FocusActionVm {
        token: target.token.clone(),
        aria: format!("Focus on {}", target.label),
    }
}

fn event_focus(event: &ConnectionEvent) -> Option<FocusActionVm> {
    let row = &event.row;
    if let Some(process) = &row.process {
        return Some(focus_action(&FocusTarget::process(process.as_str())));
    }
    if let Some(host) = &row.host {
        let target = host
            .as_ip()
            .map_or_else(|| FocusTarget::domain(host.as_str()), FocusTarget::ip);
        return Some(focus_action(&target));
    }
    (!row.ip.is_unspecified()).then(|| focus_action(&FocusTarget::ip(row.ip)))
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::*;
    use crate::application::connections_vm::{
        FilterKey, RulesStatusVm, group_by_label, rule_for_event, rule_to_dto,
    };
    use crate::domain::connection::EventRow;
    use crate::domain::search::DecidedBy;
    use crate::domain::value::{Port, ProcessPath, Protocol, RuleDuration, Verdict};

    type R = Result<(), Box<dyn std::error::Error>>;

    const NANOS: i64 = 1_000_000_000;
    const HOUR: i64 = 3600 * NANOS;

    fn row(
        app: &str,
        host: Option<&str>,
        ip: &str,
        port: u16,
        verdict: Verdict,
        at: i64,
    ) -> Result<(EventRow, RowFacts, Option<RuleName>), Box<dyn std::error::Error>> {
        Ok((
            EventRow {
                process: Some(app.parse::<ProcessPath>()?),
                host: host.map(str::parse).transpose()?,
                ip: ip.parse::<IpAddr>()?,
                port: Port(port),
                protocol: Protocol::Tcp,
                verdict,
                timestamp_nanos: at,
            },
            RowFacts {
                decided_by: DecidedBy::Rule,
                incoming: false,
                country: Some(*b"DE"),
            },
            None,
        ))
    }

    fn model_with_sample() -> Result<ConnectionsModel, Box<dyn std::error::Error>> {
        let now = 10 * HOUR;
        let mut model = ConnectionsModel::new();
        model.ingest_parts(vec![
            row(
                "/usr/bin/firefox",
                Some("a.example.com"),
                "1.1.1.1",
                443,
                Verdict::Allow,
                now - 5 * 60 * NANOS,
            )?,
            row(
                "/usr/bin/firefox",
                Some("b.example.com"),
                "1.1.1.2",
                443,
                Verdict::Allow,
                now - 60 * NANOS,
            )?,
            row(
                "/usr/bin/curl",
                Some("example.com"),
                "1.1.1.1",
                443,
                Verdict::Deny,
                now - 2 * HOUR,
            )?,
            row(
                "/usr/bin/sshd",
                None,
                "192.168.1.5",
                22,
                Verdict::Reject,
                now - 3 * HOUR,
            )?,
        ]);
        model.refresh(now, 0);
        Ok(model)
    }

    #[test]
    fn view_model_groups_and_formats_rows() -> R {
        let model = model_with_sample()?;
        let vm = model.vm();
        assert_eq!(vm.total_events, 4);
        assert_eq!(vm.filtered_events, 4);
        assert_eq!(
            vm.counts,
            FilterCounts {
                all: 4,
                allowed: 2,
                denied: 2,
                silent: 0
            }
        );
        assert_eq!(vm.summary, "4 connections · 2 denied · 0 silent");
        assert_eq!(vm.groups.len(), 3);
        assert_eq!(vm.groups.first().map(|g| g.label.as_str()), Some("firefox"));
        assert_eq!(vm.rows.len(), 7, "3 group headings + 4 events");
        let first = model.row_vm(0).ok_or("row 0")?;
        assert_eq!(
            (first.kind, first.primary.as_str()),
            (RowKind::Group, "firefox")
        );
        assert_eq!(first.detail, "2 connections · 2 allowed · 0 denied");
        let event = model.row_vm(1).ok_or("row 1")?;
        assert_eq!(event.kind, RowKind::Event);
        assert_eq!(event.primary, "firefox");
        assert_eq!(event.secondary, "b.example.com");
        assert_eq!(event.detail, "tcp · 443");
        assert_eq!(event.meta, "1 minute ago");
        assert_eq!(event.badge, "allowed");
        assert_eq!(event.tone, BadgeTone::Allow);
        assert!(event.focus.is_some());
        assert_eq!(model.row_vm(99), None);
        Ok(())
    }

    #[test]
    fn search_focus_and_verdict_filters_narrow_the_vm() -> R {
        let mut model = model_with_sample()?;
        model.set_query(Query::parse("denied"));
        model.refresh(10 * HOUR, 0);
        assert_eq!(model.vm().filtered_events, 2);
        assert_eq!(model.vm().active_filters, 1);
        assert_eq!(model.vm().active_filters_label, "1 filter");
        assert!(
            model
                .vm()
                .chips
                .iter()
                .any(|c| c.key == "denied" && c.pressed)
        );
        model.clear_filters();
        model.refresh(10 * HOUR, 0);
        assert_eq!(model.vm().filtered_events, 4);

        model.focus_token("app:/usr/bin/firefox");
        model.refresh(10 * HOUR, 0);
        assert_eq!(model.vm().filtered_events, 2);
        assert_eq!(model.vm().counts.all, 2, "counts follow the focus");
        assert!(model.vm().focus.is_some());
        model.clear_focus();
        model.refresh(10 * HOUR, 0);
        assert_eq!(model.vm().filtered_events, 4);

        model.toggle_filter(FilterKey::Allowed);
        model.refresh(10 * HOUR, 0);
        assert_eq!(model.vm().filtered_events, 2);
        model.toggle_filter(FilterKey::Allowed);
        model.refresh(10 * HOUR, 0);
        assert_eq!(model.vm().filtered_events, 4);
        assert_eq!(
            focus_from_token("ip:1.1.1.1").map(|f| f.label),
            Some("1.1.1.1".to_owned())
        );
        assert!(focus_from_token("bogus").is_none());
        Ok(())
    }

    #[test]
    fn group_by_domain_and_country_change_the_headings() -> R {
        let mut model = model_with_sample()?;
        model.set_group_by(GroupBy::Domain);
        model.refresh(10 * HOUR, 0);
        let first = model.row_vm(0).ok_or("row")?;
        assert_eq!(first.primary, "example.com");
        model.set_group_by(GroupBy::Country);
        model.refresh(10 * HOUR, 0);
        let first = model.row_vm(0).ok_or("row")?;
        assert_eq!(first.primary, "DE");
        assert!(first.focus.is_none());
        Ok(())
    }

    #[test]
    fn country_lookup_fills_facts_at_ingest_and_search_matches() -> R {
        use std::net::Ipv4Addr;

        use crate::application::country_lookup::{CountryDatabase, CountryLookup};

        struct StaticDb;

        impl CountryDatabase for StaticDb {
            fn lookup_country(&self, ip: IpAddr) -> Option<[u8; 2]> {
                (ip == IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))).then_some(*b"US")
            }
        }

        let now = 10 * HOUR;
        let mut model = ConnectionsModel::new();
        let (public_row, mut public_facts, _) = row(
            "/usr/bin/curl",
            Some("example.com"),
            "93.184.216.34",
            443,
            Verdict::Allow,
            now - NANOS,
        )?;
        public_facts.country = None;
        let (local_row, mut local_facts, _) = row(
            "/usr/bin/curl",
            None,
            "10.0.0.5",
            80,
            Verdict::Deny,
            now - 2 * NANOS,
        )?;
        local_facts.country = None;
        model.ingest_parts(vec![
            (public_row, public_facts, None),
            (local_row, local_facts, None),
        ]);
        let database: Box<dyn CountryDatabase> = Box::new(StaticDb);
        model.set_country_lookup(CountryLookup::new(database));
        model.refresh(now, 0);
        assert_eq!(
            model.event(1).and_then(|event| event.facts.country),
            Some(*b"US")
        );
        assert_eq!(model.event(2).and_then(|event| event.facts.country), None);
        model.set_query(Query::parse("country:us"));
        model.refresh(now, 0);
        assert_eq!(model.vm().filtered_events, 1);
        Ok(())
    }

    #[test]
    fn silent_badge_and_selected_inspector() -> R {
        let mut model = model_with_sample()?;
        let (row, mut facts, rule) = row(
            "/usr/bin/firefox",
            Some("cdn.example.net"),
            "2.2.2.2",
            443,
            Verdict::Deny,
            10 * HOUR - 20 * NANOS,
        )?;
        facts.decided_by = DecidedBy::Silent;
        model.ingest_parts(vec![(row, facts, rule)]);
        model.refresh(10 * HOUR, 0);
        let vm = model.vm();
        let index = vm
            .rows
            .iter()
            .enumerate()
            .find_map(|(index, row)| match row {
                RowRef::Event { index: event_index } => (model
                    .events
                    .get(*event_index)
                    .is_some_and(|e| e.facts.decided_by == DecidedBy::Silent))
                .then_some(index),
                RowRef::Group { .. } => None,
            })
            .ok_or("silent row")?;
        let row_vm = model.row_vm(index).ok_or("row vm")?;
        assert_eq!(row_vm.badge, "denied · silent");
        assert_eq!(row_vm.tone, BadgeTone::Silent);
        assert_eq!(row_vm.meta, "20 seconds ago");
        let seq = row_vm.seq.ok_or("seq")?;
        model.select(Some(seq));
        let inspector = model.inspector_vm().ok_or("inspector")?;
        assert_eq!(inspector.title, "firefox");
        assert_eq!(inspector.subtitle, "cdn.example.net");
        assert!(inspector.rules.empty_note.is_none());
        assert!(matches!(inspector.rules.status, RulesStatusVm::Loading));
        Ok(())
    }

    #[test]
    fn inspector_explains_inactive_rules_and_unavailable_agent() -> R {
        let mut model = model_with_sample()?;
        let row_vm = model.row_vm(1).ok_or("event row")?;
        let seq = row_vm.seq.ok_or("seq")?;
        model.select(Some(seq));

        let mut allow = rule_for_event(
            model.event(seq).ok_or("event")?,
            Verdict::Allow,
            RuleDuration::Always,
            100,
        )?;
        let mut deny = rule_for_event(
            model.event(seq).ok_or("event")?,
            Verdict::Deny,
            RuleDuration::Always,
            100,
        )?;
        allow.name = "allow-firefox".parse()?;
        deny.name = "deny-firefox".parse()?;
        deny.enabled = false;
        model.set_rules_loaded(vec![allow, deny]);
        let inspector = model.inspector_vm().ok_or("inspector")?;
        assert!(matches!(inspector.rules.status, RulesStatusVm::Loaded));
        assert_eq!(inspector.rules.rows.len(), 2);
        assert!(
            inspector
                .rules
                .rows
                .iter()
                .any(|r| r.name == "allow-firefox" && r.active && r.inactive_reason.is_empty())
        );
        assert!(
            inspector
                .rules
                .rows
                .iter()
                .any(|r| r.name == "deny-firefox" && !r.active && r.inactive_reason == "Disabled")
        );

        model.set_rules_unavailable("daemon offline".into());
        let inspector = model.inspector_vm().ok_or("inspector")?;
        match inspector.rules.status {
            RulesStatusVm::Unavailable(reason) => assert_eq!(reason, "daemon offline"),
            other => return Err(format!("expected unavailable, got {other:?}").into()),
        }
        assert_eq!(inspector.rules.rows, Vec::<RuleRowVm>::new());
        Ok(())
    }

    #[test]
    fn rule_exports_back_to_the_wire_shape() -> R {
        let model = model_with_sample()?;
        let event = model.event(1).ok_or("event")?;
        let rule = rule_for_event(
            event,
            Verdict::Deny,
            RuleDuration::For(std::num::NonZeroU32::new(300).ok_or("300")?),
            77,
        )?;
        let dto = rule_to_dto(&rule);
        assert_eq!(dto.action, "deny");
        assert_eq!(dto.duration, "5m");
        assert_eq!(dto.created, 77);
        let parsed = Rule::try_from(&dto)?;
        assert_eq!(parsed, rule);
        Ok(())
    }

    #[test]
    fn window_is_sorted_and_capped() -> R {
        let mut model = ConnectionsModel::new();
        let mut parts = Vec::new();
        let base = 50_000 * NANOS;
        for i in 0..50_010_u64 {
            let offset = i64::try_from(i).unwrap_or(i64::MAX);
            let (r, f, rule) = row(
                "/usr/bin/a",
                Some("h.example"),
                "1.1.1.1",
                80,
                Verdict::Allow,
                base - offset * NANOS,
            )?;
            parts.push((r, f, rule));
        }
        // Descending timestamps: ingest in reverse to prove sorting.
        parts.reverse();
        model.ingest_parts(parts);
        model.refresh(base, 0);
        assert_eq!(model.event_count(), MAX_WINDOW_EVENTS);
        assert_eq!(model.vm().total_events, MAX_WINDOW_EVENTS);
        let first_seq = model.events.first().map(|e| e.row.timestamp_nanos);
        assert_eq!(first_seq, Some(base));
        let last = model.events.last().map(|e| e.row.timestamp_nanos);
        let kept = i64::try_from(MAX_WINDOW_EVENTS).unwrap_or(i64::MAX);
        assert_eq!(last, Some(base - (kept - 1) * NANOS));
        Ok(())
    }

    #[test]
    fn clicking_a_header_reorders_events_inside_their_group() -> R {
        let mut model = ConnectionsModel::new();
        let base = 1_000 * NANOS;
        let mut parts = Vec::new();
        for (i, port) in [443_u16, 53, 80].into_iter().enumerate() {
            let offset = i64::try_from(i).unwrap_or(0);
            parts.push(row(
                "/usr/bin/a",
                Some("h.example"),
                "1.1.1.1",
                port,
                Verdict::Allow,
                base - offset * NANOS,
            )?);
        }
        model.ingest_parts(parts);
        model.refresh(base, 0);
        let order = |m: &ConnectionsModel| -> Vec<u16> {
            m.vm()
                .rows
                .iter()
                .filter_map(|r| match r {
                    RowRef::Event { index } => m.events().get(*index).map(|e| e.row.port.0),
                    RowRef::Group { .. } => None,
                })
                .collect()
        };
        assert_eq!(order(&model), vec![443, 53, 80], "newest first by default");
        model.click_sort(SortColumn::Port);
        model.refresh(base, 0);
        assert_eq!(order(&model), vec![53, 80, 443]);
        model.click_sort(SortColumn::Port);
        model.refresh(base, 0);
        assert_eq!(order(&model), vec![443, 80, 53]);
        Ok(())
    }

    #[test]
    fn live_dtos_parse_at_the_boundary() -> R {
        let mut model = ConnectionsModel::new();
        let dto = EventDto {
            time_nanos: 5,
            process: "/usr/bin/curl".into(),
            destination: "example.com".into(),
            port: 443,
            protocol: "tcp".into(),
            verdict: "allow".into(),
            rule: Some("allow-curl".into()),
        };
        assert_eq!(model.ingest_live([dto.clone()]), 1);
        let bad = EventDto {
            verdict: "maybe".into(),
            ..dto
        };
        assert_eq!(model.ingest_live([bad]), 0);
        model.refresh(10, 0);
        assert_eq!(model.event_count(), 1);
        let event = model.event(1).ok_or("event")?;
        assert_eq!(
            event
                .row
                .host
                .as_ref()
                .map(crate::domain::value::Host::as_str),
            Some("example.com")
        );
        assert_eq!(event.facts.decided_by, DecidedBy::Rule);
        assert!(model.vm().summary.starts_with("1 connection ·"));
        let _ = group_by_label(GroupBy::App);
        Ok(())
    }
}
