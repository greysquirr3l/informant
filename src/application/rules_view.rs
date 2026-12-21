//! View model for the Rules manager screen: quick filters, row labels,
//! paging, Tidy Up integration and pending-operation state.
//!
//! Pure data: every label the HTML paints is computed here from rules, usage
//! counters and the passed-in clock. Nothing here reads the clock or does I/O.

use std::collections::{BTreeMap, BTreeSet};

use crate::application::connections_vm::{count_label, relative_time_label};
use crate::application::query_events::RuleUsage;
use crate::application::rules_editor::EditorVm;
use crate::application::rules_tidy::{TidyVm, build as build_tidy};
use crate::domain::rule::Rule;
use crate::domain::tidy::rule_summary;
use crate::domain::value::{RuleDuration, RuleName, Verdict};

/// Rules shown on one page of the table.
pub const PAGE_SIZE: usize = 25;
/// Window counted as "recently" modified or used, in seconds (seven days).
pub const RECENT_SECS: i64 = 7 * 86_400;
const RECENT_NANOS: i64 = RECENT_SECS * 1_000_000_000;
const NANOS_PER_SEC: i64 = 1_000_000_000;

/// Quick filters above the rules table. Several can be active at once; a rule
/// must pass all of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum QuickFilter {
    /// Created within the last seven days.
    RecentlyModified,
    /// Recorded a hit within the last seven days.
    RecentlyUsed,
    /// No recorded hits.
    Unused,
    /// Deny or reject verdict.
    DenyRules,
    /// Timed, `once` or `until restart` rule.
    Temporary,
    /// Flagged by Tidy Up.
    TidyFindings,
}

impl QuickFilter {
    /// Every chip in display order.
    pub const ALL: [Self; 6] = [
        Self::RecentlyModified,
        Self::RecentlyUsed,
        Self::Unused,
        Self::DenyRules,
        Self::Temporary,
        Self::TidyFindings,
    ];

    /// Stable key used in `data-filter`.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::RecentlyModified => "recent",
            Self::RecentlyUsed => "used",
            Self::Unused => "unused",
            Self::DenyRules => "deny",
            Self::Temporary => "temporary",
            Self::TidyFindings => "tidy",
        }
    }

    /// Chip label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::RecentlyModified => "Recently modified",
            Self::RecentlyUsed => "Recently used",
            Self::Unused => "Unused",
            Self::DenyRules => "Deny rules",
            Self::Temporary => "Temporary",
            Self::TidyFindings => "Tidy Up findings",
        }
    }

    /// Inverse of [`QuickFilter::key`].
    #[must_use]
    pub fn from_key(text: &str) -> Option<Self> {
        match text {
            "recent" => Some(Self::RecentlyModified),
            "used" => Some(Self::RecentlyUsed),
            "unused" => Some(Self::Unused),
            "deny" => Some(Self::DenyRules),
            "temporary" => Some(Self::Temporary),
            "tidy" => Some(Self::TidyFindings),
            _ => None,
        }
    }
}

/// One rule's facts for the quick-filter predicates.
#[derive(Debug, Clone, Copy)]
pub struct RuleFacts<'a> {
    /// Rule being tested.
    pub rule: &'a Rule,
    /// Recorded usage, when the history has a row for this rule.
    pub usage: Option<&'a RuleUsage>,
    /// Whether Tidy Up flagged the rule.
    pub flagged: bool,
    /// Wall clock in unix nanoseconds.
    pub now_nanos: i64,
    /// False when the local history could not be read.
    pub usage_available: bool,
}

impl RuleFacts<'_> {
    fn hits_none(&self) -> bool {
        self.usage.is_none_or(|usage| usage.hits == 0)
    }
}

/// Whether `rule` passes one quick filter.
///
/// "Recently used" and "unused" need recorded usage: without it they never
/// match, so a missing history cannot claim a rule was unused.
#[must_use]
pub fn matches(filter: QuickFilter, facts: &RuleFacts<'_>) -> bool {
    match filter {
        QuickFilter::RecentlyModified => {
            facts.rule.created > 0
                && facts
                    .now_nanos
                    .saturating_sub(facts.rule.created.saturating_mul(NANOS_PER_SEC))
                    <= RECENT_NANOS
        }
        QuickFilter::RecentlyUsed => {
            facts.usage_available
                && facts.usage.is_some_and(|usage| {
                    usage.last_hit_nanos > 0
                        && facts.now_nanos.saturating_sub(usage.last_hit_nanos) <= RECENT_NANOS
                })
        }
        QuickFilter::Unused => facts.usage_available && facts.hits_none(),
        QuickFilter::DenyRules => matches!(facts.rule.verdict, Verdict::Deny | Verdict::Reject),
        QuickFilter::Temporary => {
            matches!(
                facts.rule.duration,
                RuleDuration::Once | RuleDuration::For(_)
            )
        }
        QuickFilter::TidyFindings => facts.flagged,
    }
}

/// Display label for a verdict.
#[must_use]
pub const fn verdict_label(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Allow => "Allow",
        Verdict::Deny => "Deny",
        Verdict::Reject => "Reject",
    }
}

fn plural(count: u32, unit: &str) -> String {
    if count == 1 {
        format!("1 {unit}")
    } else {
        format!("{count} {unit}s")
    }
}

/// Human-readable duration, e.g. `Always`, `Until restart`, `5 minutes`.
#[must_use]
pub fn duration_label(duration: RuleDuration) -> String {
    match duration {
        RuleDuration::Always => "Always".to_owned(),
        RuleDuration::UntilRestart => "Until restart".to_owned(),
        RuleDuration::Once => "Once".to_owned(),
        RuleDuration::For(secs) => {
            let s = secs.get();
            if s.is_multiple_of(3600) {
                plural(s / 3600, "hour")
            } else if s.is_multiple_of(60) {
                plural(s / 60, "minute")
            } else {
                plural(s, "second")
            }
        }
    }
}

/// What a rule's row switch shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchState {
    /// Disabled and settled.
    Off,
    /// Enabled and settled.
    On,
    /// Disabled target shown while the daemon has not answered yet.
    PendingOff,
    /// Enabled target shown while the daemon has not answered yet.
    PendingOn,
}

impl SwitchState {
    /// The state from the rule's enabled flag, pending target and busy flag.
    #[must_use]
    const fn new(enabled: bool, pending_target: Option<bool>) -> Self {
        match (pending_target, enabled) {
            (Some(true), _) => Self::PendingOn,
            (Some(false), _) => Self::PendingOff,
            (None, true) => Self::On,
            (None, false) => Self::Off,
        }
    }

    /// Whether the switch shows on.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn is_on(self) -> bool {
        matches!(self, Self::On | Self::PendingOn)
    }

    /// Whether the switch is waiting for the daemon's reply.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn is_pending(self) -> bool {
        matches!(self, Self::PendingOff | Self::PendingOn)
    }
}

/// One row of the rules table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleRowVm {
    /// Rule name.
    pub name: String,
    /// Free-text description.
    pub description: String,
    /// Plain-language operator summary from the domain.
    pub summary: String,
    /// Verdict for the dot colour.
    pub verdict: Verdict,
    /// `Allow` / `Deny` / `Reject`.
    pub verdict_label: &'static str,
    /// Pre-formatted lifetime.
    pub duration_label: String,
    /// State drawn by the row switch.
    pub switch: SwitchState,
    /// Recorded match count, or an em dash without usage.
    pub hits_label: String,
    /// Relative last-hit time, `Never`, `Unknown` or an em dash.
    pub last_hit_label: String,
    /// Row chips in display order (`Precedence`, `No log`, `Temporary`, `Tidy Up`).
    pub chips: Vec<&'static str>,
    /// Whether the row's selection checkbox is checked.
    pub selected: bool,
    /// True while a mutation is in flight; toggles and delete buttons are disabled.
    pub switches_disabled: bool,
}

/// One quick-filter chip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RulesFilterVm {
    /// Stable key for the click handler.
    pub key: &'static str,
    /// Chip label.
    pub label: &'static str,
    /// Pre-formatted count of rules passing this filter alone.
    pub count_label: String,
    /// Whether the filter is active.
    pub pressed: bool,
}

/// One entry of the pager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageItem {
    /// A numbered page button; `index` is zero-based.
    Page {
        /// Zero-based page index.
        index: usize,
        /// One-based number shown on the button.
        number: usize,
    },
    /// An ellipsis between two non-consecutive page numbers.
    Gap,
}

/// Pager layout for `pages` pages showing `current` (zero-based).
///
/// Up to seven entries: all pages when there are at most seven, otherwise the
/// first, the last and the current page's neighbours with ellipses between.
#[must_use]
pub fn page_items(current: usize, pages: usize) -> Vec<PageItem> {
    if pages == 0 {
        return Vec::new();
    }
    let last = pages - 1;
    let current = current.min(last);
    let mut numbers: Vec<usize> = Vec::new();
    if pages <= 7 {
        numbers.extend(0..pages);
    } else {
        numbers.push(0);
        for index in current.saturating_sub(1)..=(current + 1).min(last) {
            numbers.push(index);
        }
        numbers.push(last);
    }
    numbers.sort_unstable();
    numbers.dedup();
    let mut out = Vec::with_capacity(numbers.len() + 2);
    let mut previous: Option<usize> = None;
    for index in numbers {
        if let Some(prev) = previous
            && index > prev + 1
        {
            out.push(PageItem::Gap);
        }
        out.push(PageItem::Page {
            index,
            number: index + 1,
        });
        previous = Some(index);
    }
    out
}

/// A bulk action from the selection toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkAction {
    /// Enable every selected rule.
    Enable,
    /// Disable every selected rule.
    Disable,
    /// Delete every selected rule.
    Delete,
    /// Write every selected rule to an export folder.
    Export,
}

impl BulkAction {
    /// Present participle used while the action runs.
    #[must_use]
    pub const fn verb(self) -> &'static str {
        match self {
            Self::Enable => "Enabling",
            Self::Disable => "Disabling",
            Self::Delete => "Deleting",
            Self::Export => "Exporting",
        }
    }

    /// Past tense used when the action finishes.
    #[must_use]
    pub const fn past(self) -> &'static str {
        match self {
            Self::Enable => "Enabled",
            Self::Disable => "Disabled",
            Self::Delete => "Deleted",
            Self::Export => "Exported",
        }
    }

    /// `Enabled 3 rules` style completion label.
    #[must_use]
    pub fn done_label(self, count: usize) -> String {
        let noun = if count == 1 {
            "1 rule".to_owned()
        } else {
            format!("{count} rules")
        };
        format!("{} {noun}", self.past())
    }
}

/// The mutation currently in flight, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingOp {
    /// One rule's switch is being flipped.
    Toggle {
        /// Rule name.
        name: RuleName,
        /// State the user asked for.
        target: bool,
    },
    /// The editor is saving; `None` means a new rule.
    Save {
        /// Existing rule name, or `None` for a new rule.
        name: Option<RuleName>,
    },
    /// One rule is being deleted.
    Delete {
        /// Rule name.
        name: RuleName,
    },
    /// A selection-wide action.
    Bulk {
        /// Which action.
        action: BulkAction,
        /// How many rules it covers.
        count: usize,
    },
    /// An import is sending rules.
    Import {
        /// How many rules are being sent.
        count: usize,
    },
}

impl PendingOp {
    /// Status line shown while the request is in flight.
    #[must_use]
    pub fn pending_label(&self) -> String {
        match self {
            Self::Toggle { name, target } => {
                let verb = if *target { "Enabling" } else { "Disabling" };
                format!("{verb} {name}\u{2026}")
            }
            Self::Save { name: Some(name) } => format!("Saving {name}\u{2026}"),
            Self::Save { name: None } => "Saving new rule\u{2026}".to_owned(),
            Self::Delete { name } => format!("Deleting {name}\u{2026}"),
            Self::Bulk { action, count } => format!("{} {count} rule(s)\u{2026}", action.verb()),
            Self::Import { count } => format!("Importing {count} rule(s)\u{2026}"),
        }
    }

    /// Status line after the daemon accepted the request.
    #[must_use]
    pub fn done_label(&self) -> String {
        match self {
            Self::Toggle { name, target } => {
                let state = if *target { "enabled" } else { "disabled" };
                format!("{name} {state}")
            }
            Self::Save { name: Some(name) } => format!("Saved {name}"),
            Self::Save { name: None } => "Saved new rule".to_owned(),
            Self::Delete { name } => format!("Deleted {name}"),
            Self::Bulk { action, count } => action.done_label(*count),
            Self::Import { count } => format!("Imported {count} rule(s)"),
        }
    }

    /// Target state for `name`'s switch while its toggle is pending.
    #[must_use]
    pub fn toggle_target(&self, name: &RuleName) -> Option<bool> {
        match self {
            Self::Toggle {
                name: pending,
                target,
            } if pending == name => Some(*target),
            _ => None,
        }
    }
}

/// The outcome of a toggle the daemon answered.
///
/// Only the test-only `settle_toggle` builds it, so it is gated with it.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ToggleSettlement {
    /// Whether the rule ends up enabled.
    pub(crate) enabled: bool,
    /// True when the daemon answered OK.
    pub(crate) confirmed: bool,
}

/// Decide a rule's displayed state after the daemon's reply.
///
/// The toggle settles on `target` only when `reply_ok`; on an error the rule
/// reverts to `current`.
#[cfg(test)]
#[must_use]
pub(crate) const fn settle_toggle(current: bool, target: bool, reply_ok: bool) -> ToggleSettlement {
    if reply_ok {
        ToggleSettlement {
            enabled: target,
            confirmed: true,
        }
    } else {
        ToggleSettlement {
            enabled: current,
            confirmed: false,
        }
    }
}

/// Everything the Rules page paints.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RulesVm {
    /// Rows of the current page, sorted by rule name.
    pub rows: Vec<RuleRowVm>,
    /// Quick-filter chips with counts.
    pub filters: Vec<RulesFilterVm>,
    /// Tidy Up findings and flagged rule names.
    pub tidy: TidyVm,
    /// Every loaded rule.
    pub total: usize,
    /// Rules passing the active filters.
    pub visible: usize,
    /// Names of every rule passing the active filters (all pages).
    pub visible_names: Vec<RuleName>,
    /// Zero-based current page.
    pub page: usize,
    /// Number of pages, at least one.
    pub pages: usize,
    /// Pager entries.
    pub page_items: Vec<PageItem>,
    /// `Page 2 of 5`.
    pub page_label: String,
    /// `12 rules` or `3 of 12 rules`.
    pub summary: String,
    /// How many selected rules still exist.
    pub selected_count: usize,
    /// `3 selected`, or empty.
    pub selected_label: String,
    /// Whether every visible rule is selected.
    pub all_selected: bool,
    /// True while a mutation is in flight.
    pub locked: bool,
    /// True when at least one quick filter is active.
    pub has_filters: bool,
    /// Guidance shown when the table has no rows.
    pub empty_note: String,
}

/// Inputs to [`build`].
#[derive(Debug)]
pub struct RulesBuild<'a> {
    /// Rules from the daemon.
    pub rules: &'a [Rule],
    /// Recorded usage rows from the local history.
    pub usage: &'a [RuleUsage],
    /// False when the local history could not be read.
    pub usage_available: bool,
    /// Wall clock in unix nanoseconds.
    pub now_nanos: i64,
    /// Active quick filters.
    pub filters: &'a BTreeSet<QuickFilter>,
    /// Selected rule names.
    pub selection: &'a BTreeSet<RuleName>,
    /// Mutation in flight.
    pub pending: Option<&'a PendingOp>,
    /// Requested zero-based page.
    pub page: usize,
}

fn usage_number(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

fn rule_noun(count: usize) -> String {
    if count == 1 {
        "1 rule".to_owned()
    } else {
        format!("{} rules", count_label(usage_number(count)))
    }
}

fn hits_labels(
    usage: Option<&RuleUsage>,
    usage_available: bool,
    now_nanos: i64,
) -> (String, String) {
    const DASH: &str = "\u{2014}";
    if !usage_available {
        return (DASH.to_owned(), DASH.to_owned());
    }
    match usage {
        Some(entry) if entry.hits > 0 => {
            let last = if entry.last_hit_nanos > 0 {
                relative_time_label(entry.last_hit_nanos, now_nanos)
            } else {
                "Unknown".to_owned()
            };
            (count_label(entry.hits), last)
        }
        _ => ("0".to_owned(), "Never".to_owned()),
    }
}

fn row_vm(
    rule: &Rule,
    usage: Option<&RuleUsage>,
    flagged: bool,
    input: &RulesBuild<'_>,
) -> RuleRowVm {
    let pending_target = input
        .pending
        .and_then(|pending| pending.toggle_target(&rule.name));
    let (hits_label, last_hit_label) = hits_labels(usage, input.usage_available, input.now_nanos);
    let mut chips: Vec<&'static str> = Vec::new();
    if rule.precedence {
        chips.push("Precedence");
    }
    if rule.nolog {
        chips.push("No log");
    }
    if matches!(rule.duration, RuleDuration::Once | RuleDuration::For(_)) {
        chips.push("Temporary");
    }
    if flagged {
        chips.push("Tidy Up");
    }
    RuleRowVm {
        name: rule.name.to_string(),
        description: rule.description.clone(),
        summary: rule_summary(rule).text,
        verdict: rule.verdict,
        verdict_label: verdict_label(rule.verdict),
        duration_label: duration_label(rule.duration),
        switch: SwitchState::new(rule.enabled, pending_target),
        hits_label,
        last_hit_label,
        chips,
        selected: input.selection.contains(&rule.name),
        switches_disabled: input.pending.is_some(),
    }
}

fn facts_for<'a>(
    rule: &'a Rule,
    usage_by_name: &BTreeMap<&'a RuleName, &'a RuleUsage>,
    flagged: &BTreeSet<RuleName>,
    now_nanos: i64,
    usage_available: bool,
) -> RuleFacts<'a> {
    RuleFacts {
        rule,
        usage: usage_by_name.get(&rule.name).copied(),
        flagged: flagged.contains(&rule.name),
        now_nanos,
        usage_available,
    }
}

fn filter_vms<'a>(
    sorted: &[&'a Rule],
    usage_by_name: &BTreeMap<&'a RuleName, &'a RuleUsage>,
    flagged: &BTreeSet<RuleName>,
    input: &RulesBuild<'_>,
) -> Vec<RulesFilterVm> {
    QuickFilter::ALL
        .into_iter()
        .map(|filter| {
            let count = sorted
                .iter()
                .filter(|rule| {
                    matches(
                        filter,
                        &facts_for(
                            rule,
                            usage_by_name,
                            flagged,
                            input.now_nanos,
                            input.usage_available,
                        ),
                    )
                })
                .count();
            RulesFilterVm {
                key: filter.key(),
                label: filter.label(),
                count_label: count_label(usage_number(count)),
                pressed: input.filters.contains(&filter),
            }
        })
        .collect()
}

/// Selection counts shown in the toolbar.
struct SelectionSummary {
    count: usize,
    label: String,
    all_selected: bool,
}

fn selection_summary(
    visible: &[&Rule],
    known: &BTreeSet<&RuleName>,
    selection: &BTreeSet<RuleName>,
) -> SelectionSummary {
    let count = selection.iter().filter(|name| known.contains(name)).count();
    let label = if count == 0 {
        String::new()
    } else {
        format!("{count} selected")
    };
    let all_selected =
        !visible.is_empty() && visible.iter().all(|rule| selection.contains(&rule.name));
    SelectionSummary {
        count,
        label,
        all_selected,
    }
}

fn empty_note_for(total: usize, visible: usize) -> String {
    if total == 0 {
        "No rules loaded. Create one with the + button.".to_owned()
    } else if visible == 0 {
        "No rules match the active quick filters.".to_owned()
    } else {
        String::new()
    }
}

/// Build the Rules page view model.
#[must_use]
pub fn build(input: &RulesBuild<'_>) -> RulesVm {
    let usage_by_name: BTreeMap<&RuleName, &RuleUsage> = input
        .usage
        .iter()
        .map(|entry| (&entry.name, entry))
        .collect();
    let hits: Vec<(RuleName, u64)> = input
        .usage
        .iter()
        .map(|entry| (entry.name.clone(), entry.hits))
        .collect();
    let now_secs = input.now_nanos.div_euclid(NANOS_PER_SEC);
    let tidy = build_tidy(input.rules, &hits, input.usage_available, now_secs);

    let mut sorted: Vec<&Rule> = input.rules.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));

    let visible: Vec<&Rule> = sorted
        .iter()
        .copied()
        .filter(|rule| {
            let facts = facts_for(
                rule,
                &usage_by_name,
                &tidy.flagged,
                input.now_nanos,
                input.usage_available,
            );
            input.filters.iter().all(|filter| matches(*filter, &facts))
        })
        .collect();

    let filters = filter_vms(&sorted, &usage_by_name, &tidy.flagged, input);
    let visible_names: Vec<RuleName> = visible.iter().map(|rule| rule.name.clone()).collect();
    let pages = visible.len().div_ceil(PAGE_SIZE).max(1);
    let page = input.page.min(pages - 1);
    let start = page.saturating_mul(PAGE_SIZE);
    let rows: Vec<RuleRowVm> = visible
        .iter()
        .skip(start)
        .take(PAGE_SIZE)
        .map(|rule| {
            row_vm(
                rule,
                usage_by_name.get(&rule.name).copied(),
                tidy.flagged.contains(&rule.name),
                input,
            )
        })
        .collect();

    let total = input.rules.len();
    let visible_count = visible.len();
    let summary = if input.filters.is_empty() {
        rule_noun(total)
    } else {
        format!("{visible_count} of {}", rule_noun(total))
    };

    let known: BTreeSet<&RuleName> = sorted.iter().map(|rule| &rule.name).collect();
    let selection = selection_summary(&visible, &known, input.selection);

    RulesVm {
        rows,
        filters,
        tidy,
        total,
        visible: visible_count,
        visible_names,
        page,
        pages,
        page_items: page_items(page, pages),
        page_label: format!("Page {} of {pages}", page + 1),
        summary,
        selected_count: selection.count,
        selected_label: selection.label,
        all_selected: selection.all_selected,
        locked: input.pending.is_some(),
        has_filters: !input.filters.is_empty(),
        empty_note: empty_note_for(total, visible_count),
    }
}

/// One import dialog state while its path is being read or sent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportVm {
    /// Path text the user typed.
    pub path: String,
    /// Why the last attempt failed; empty when none.
    pub error: String,
    /// True while the background import runs.
    pub pending: bool,
}

/// Everything the Rules page HTML needs.
#[derive(Debug)]
pub struct RulesPage<'a> {
    /// Built view model of the rules table.
    pub vm: &'a RulesVm,
    /// Status line (loading, pending, result).
    pub status: &'a str,
    /// Usage-statistics caveat shown under the header; empty when usage is available.
    pub usage_note: &'a str,
    /// Open editor dialog.
    pub editor: Option<&'a EditorVm>,
    /// Open import dialog.
    pub import: Option<&'a ImportVm>,
    /// Whether the FAB menu is expanded.
    pub fab_open: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::rule::{Operand, Operator};

    type E = Box<dyn std::error::Error>;

    fn mk_rule(
        name: &str,
        op: Operator,
        verdict: Verdict,
        duration: RuleDuration,
        created: i64,
    ) -> Result<Rule, E> {
        Ok(Rule {
            name: name.parse()?,
            description: format!("{name} description"),
            enabled: true,
            precedence: false,
            nolog: false,
            verdict,
            duration,
            operator: op,
            created,
        })
    }

    fn base(now_secs: i64) -> i64 {
        now_secs * NANOS_PER_SEC
    }

    fn sample_rules(now_secs: i64) -> Result<Vec<Rule>, E> {
        let curl = Operator::simple(Operand::ProcessPath, "/usr/bin/curl", false)?;
        let host = Operator::simple(Operand::DestHost, "example.com", false)?;
        let deny = Operator::simple(Operand::DestHost, "ads.example.com", false)?;
        Ok(vec![
            mk_rule(
                "old-allow",
                curl,
                Verdict::Allow,
                RuleDuration::Always,
                now_secs - 30 * 86_400,
            )?,
            mk_rule(
                "recent-allow",
                host,
                Verdict::Allow,
                RuleDuration::Always,
                now_secs - 86_400,
            )?,
            mk_rule(
                "deny-ads",
                deny,
                Verdict::Deny,
                RuleDuration::seconds(300)?,
                now_secs - 86_400,
            )?,
        ])
    }

    fn usage(name: &str, hits: u64, last_hit_secs: Option<i64>) -> Result<RuleUsage, E> {
        Ok(RuleUsage {
            name: name.parse()?,
            hits,
            last_hit_nanos: last_hit_secs.map_or(0, |secs| secs * NANOS_PER_SEC),
        })
    }

    fn facts<'a>(
        rule: &'a Rule,
        usage: Option<&'a RuleUsage>,
        flagged: bool,
        now_secs: i64,
    ) -> RuleFacts<'a> {
        RuleFacts {
            rule,
            usage,
            flagged,
            now_nanos: base(now_secs),
            usage_available: true,
        }
    }

    #[test]
    fn quick_filter_predicates_are_pure() -> Result<(), E> {
        let now_secs = 1_700_000_000_i64;
        let rules = sample_rules(now_secs)?;
        let old = rules.first().ok_or("old rule")?;
        let recent = rules.get(1).ok_or("recent rule")?;
        let deny = rules.get(2).ok_or("deny rule")?;

        let used = usage("old-allow", 7, Some(now_secs - 60))?;
        let f_used = facts(old, Some(&used), false, now_secs);
        assert!(matches(QuickFilter::RecentlyUsed, &f_used));
        assert!(!matches(QuickFilter::Unused, &f_used));
        assert!(!matches(QuickFilter::RecentlyModified, &f_used));

        let unused = usage("recent-allow", 0, None)?;
        let f_unused = facts(recent, Some(&unused), false, now_secs);
        assert!(matches(QuickFilter::Unused, &f_unused));
        assert!(matches(QuickFilter::RecentlyModified, &f_unused));
        assert!(!matches(QuickFilter::RecentlyUsed, &f_unused));

        let f_deny = facts(deny, None, true, now_secs);
        assert!(matches(QuickFilter::DenyRules, &f_deny));
        assert!(matches(QuickFilter::Temporary, &f_deny));
        assert!(
            matches(QuickFilter::Unused, &f_deny),
            "missing row counts as zero hits"
        );
        assert!(matches(QuickFilter::TidyFindings, &f_deny));
        assert!(matches(QuickFilter::RecentlyModified, &f_deny));

        // Without recorded history the usage-dependent filters never match.
        let no_usage = RuleFacts {
            rule: recent,
            usage: None,
            flagged: false,
            now_nanos: base(now_secs),
            usage_available: false,
        };
        assert!(!matches(QuickFilter::Unused, &no_usage));
        assert!(!matches(QuickFilter::RecentlyUsed, &no_usage));
        assert!(matches(QuickFilter::RecentlyModified, &no_usage));

        // Stale usage does not count as recently used.
        let stale = usage("old-allow", 3, Some(now_secs - 30 * 86_400))?;
        let f_stale = facts(old, Some(&stale), false, now_secs);
        assert!(!matches(QuickFilter::RecentlyUsed, &f_stale));
        assert!(!matches(QuickFilter::Unused, &f_stale));
        Ok(())
    }

    #[test]
    fn quick_filter_keys_round_trip() {
        for filter in QuickFilter::ALL {
            assert_eq!(QuickFilter::from_key(filter.key()), Some(filter));
        }
        assert_eq!(QuickFilter::from_key("nope"), None);
    }

    #[test]
    fn build_sorts_filters_and_pages_rules() -> Result<(), E> {
        let now_secs = 1_700_000_000_i64;
        let rules = sample_rules(now_secs)?;
        let usage_rows = vec![
            usage("old-allow", 7, Some(now_secs - 60))?,
            usage("recent-allow", 0, None)?,
        ];
        let filters: BTreeSet<QuickFilter> = BTreeSet::new();
        let selection: BTreeSet<RuleName> = BTreeSet::new();
        let vm = build(&RulesBuild {
            rules: &rules,
            usage: &usage_rows,
            usage_available: true,
            now_nanos: base(now_secs),
            filters: &filters,
            selection: &selection,
            pending: None,
            page: 0,
        });
        let names: Vec<&str> = vm.rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, vec!["deny-ads", "old-allow", "recent-allow"]);
        assert_eq!(vm.total, 3);
        assert_eq!(vm.visible, 3);
        assert_eq!(vm.summary, "3 rules");
        assert_eq!(vm.page_label, "Page 1 of 1");
        assert_eq!(vm.pages, 1);
        assert!(!vm.all_selected);
        assert!(!vm.locked);

        let old_row = vm.rows.get(1).ok_or("old row")?;
        assert_eq!(old_row.hits_label, "7");
        assert_eq!(old_row.last_hit_label, "1 minute ago");
        assert_eq!(old_row.summary, "allow curl to any destination");
        assert_ne!(old_row.description, "");

        let deny_row = vm.rows.first().ok_or("deny row")?;
        assert_eq!(deny_row.hits_label, "0");
        assert_eq!(deny_row.last_hit_label, "Never");
        assert_eq!(deny_row.duration_label, "5 minutes");
        assert!(deny_row.chips.contains(&"Temporary"));

        let deny_chip = vm
            .filters
            .iter()
            .find(|chip| chip.key == QuickFilter::DenyRules.key())
            .ok_or("deny chip")?;
        assert_eq!(deny_chip.count_label, "1");
        assert!(!deny_chip.pressed);
        let unused_chip = vm
            .filters
            .iter()
            .find(|chip| chip.key == QuickFilter::Unused.key())
            .ok_or("unused chip")?;
        assert_eq!(unused_chip.count_label, "2");
        Ok(())
    }

    #[test]
    fn filters_combine_and_usage_unavailable_hides_unused() -> Result<(), E> {
        let now_secs = 1_700_000_000_i64;
        let rules = sample_rules(now_secs)?;
        let usage_rows = vec![usage("old-allow", 7, Some(now_secs - 60))?];
        let mut filters: BTreeSet<QuickFilter> = BTreeSet::new();
        filters.insert(QuickFilter::DenyRules);
        let selection: BTreeSet<RuleName> = BTreeSet::new();
        let vm = build(&RulesBuild {
            rules: &rules,
            usage: &usage_rows,
            usage_available: true,
            now_nanos: base(now_secs),
            filters: &filters,
            selection: &selection,
            pending: None,
            page: 0,
        });
        assert_eq!(vm.visible, 1);
        assert_eq!(vm.rows.first().map(|r| r.name.as_str()), Some("deny-ads"));
        assert_eq!(vm.summary, "1 of 3 rules");
        assert!(vm.has_filters);
        assert_eq!(
            vm.rows.first().map(|row| row.switches_disabled),
            Some(false)
        );

        let vm_no_usage = build(&RulesBuild {
            rules: &rules,
            usage: &[],
            usage_available: false,
            now_nanos: base(now_secs),
            filters: &filters,
            selection: &selection,
            pending: None,
            page: 0,
        });
        let no_usage_row = vm_no_usage.rows.first().ok_or("row")?;
        assert_eq!(no_usage_row.hits_label, "\u{2014}");
        assert_eq!(no_usage_row.last_hit_label, "\u{2014}");
        let unused_chip = vm_no_usage
            .filters
            .iter()
            .find(|chip| chip.key == QuickFilter::Unused.key())
            .ok_or("unused chip")?;
        assert_eq!(unused_chip.count_label, "0");
        Ok(())
    }

    #[test]
    fn pending_toggle_shows_target_and_reverts_on_error() -> Result<(), E> {
        let now_secs = 1_700_000_000_i64;
        let rules = sample_rules(now_secs)?;
        let mut selection: BTreeSet<RuleName> = BTreeSet::new();
        let name: RuleName = "old-allow".parse()?;
        selection.insert(name.clone());
        let filters = BTreeSet::new();
        let pending = PendingOp::Toggle {
            name,
            target: false,
        };
        let vm = build(&RulesBuild {
            rules: &rules,
            usage: &[],
            usage_available: true,
            now_nanos: base(now_secs),
            filters: &filters,
            selection: &selection,
            pending: Some(&pending),
            page: 0,
        });
        let row = vm.rows.get(1).ok_or("old row")?;
        assert_eq!(row.switch, SwitchState::PendingOff);
        assert!(row.switch.is_pending());
        assert!(!row.switch.is_on());
        assert!(row.switches_disabled);
        assert!(vm.locked);
        assert_eq!(vm.selected_count, 1);
        assert_eq!(vm.selected_label, "1 selected");
        assert_eq!(pending.pending_label(), "Disabling old-allow\u{2026}");
        assert_eq!(pending.done_label(), "old-allow disabled");

        // Daemon refused: revert to the original state.
        let settlement = settle_toggle(true, false, false);
        assert!(!settlement.confirmed);
        assert!(settlement.enabled, "reverted to enabled on ERROR");
        let ok = settle_toggle(true, false, true);
        assert!(ok.confirmed);
        assert!(!ok.enabled, "settles on the target after OK");
        Ok(())
    }

    #[test]
    fn selection_labels_and_select_all() -> Result<(), E> {
        let now_secs = 1_700_000_000_i64;
        let rules = sample_rules(now_secs)?;
        let all: BTreeSet<RuleName> = rules.iter().map(|rule| rule.name.clone()).collect();
        let filters = BTreeSet::new();
        let vm = build(&RulesBuild {
            rules: &rules,
            usage: &[],
            usage_available: true,
            now_nanos: base(now_secs),
            filters: &filters,
            selection: &all,
            pending: None,
            page: 0,
        });
        assert!(vm.all_selected);
        assert_eq!(vm.selected_count, 3);
        assert_eq!(vm.selected_label, "3 selected");
        assert!(vm.rows.iter().all(|row| row.selected));
        assert_eq!(vm.visible_names.len(), 3);
        Ok(())
    }

    #[test]
    fn pages_and_page_items() {
        assert_eq!(page_items(0, 0), Vec::new());
        assert_eq!(
            page_items(0, 3),
            vec![
                PageItem::Page {
                    index: 0,
                    number: 1
                },
                PageItem::Page {
                    index: 1,
                    number: 2
                },
                PageItem::Page {
                    index: 2,
                    number: 3
                },
            ]
        );
        let many = page_items(10, 20);
        assert!(many.len() <= 7, "pager stays compact: {many:?}");
        assert_eq!(
            many.first(),
            Some(&PageItem::Page {
                index: 0,
                number: 1
            })
        );
        assert_eq!(many.get(1), Some(&PageItem::Gap));
        assert!(many.contains(&PageItem::Page {
            index: 10,
            number: 11
        }));
        assert_eq!(
            many.last(),
            Some(&PageItem::Page {
                index: 19,
                number: 20
            })
        );
        let near_end = page_items(15, 20);
        assert!(near_end.len() <= 7, "near the end stays compact");
        assert!(near_end.contains(&PageItem::Page {
            index: 15,
            number: 16
        }));
        assert_eq!(page_items(19, 20).len(), 4, "end cluster with one gap");
        assert!(page_items(0, 20).len() <= 7);
        assert!(page_items(2, 8).len() <= 7);
    }

    #[test]
    fn build_clamps_page_and_paginates() -> Result<(), E> {
        let now_secs = 1_700_000_000_i64;
        let op = Operator::simple(Operand::DestHost, "example.com", false)?;
        let mut rules = Vec::new();
        for index in 0..60 {
            rules.push(mk_rule(
                &format!("rule-{index:03}"),
                op.clone(),
                Verdict::Allow,
                RuleDuration::Always,
                now_secs - 86_400,
            )?);
        }
        let filters: BTreeSet<QuickFilter> = BTreeSet::new();
        let selection: BTreeSet<RuleName> = BTreeSet::new();
        let vm = build(&RulesBuild {
            rules: &rules,
            usage: &[],
            usage_available: true,
            now_nanos: base(now_secs),
            filters: &filters,
            selection: &selection,
            pending: None,
            page: 99,
        });
        assert_eq!(vm.pages, 3);
        assert_eq!(vm.page, 2, "clamped to the last page");
        assert_eq!(vm.rows.len(), 10);
        assert_eq!(vm.rows.first().map(|r| r.name.as_str()), Some("rule-050"));
        assert_eq!(vm.page_label, "Page 3 of 3");
        assert!(vm.page_items.contains(&PageItem::Page {
            index: 2,
            number: 3
        }));

        let empty = build(&RulesBuild {
            rules: &[],
            usage: &[],
            usage_available: true,
            now_nanos: base(now_secs),
            filters: &filters,
            selection: &selection,
            pending: None,
            page: 0,
        });
        assert_eq!(empty.pages, 1);
        assert!(empty.empty_note.contains("No rules loaded"));
        Ok(())
    }

    #[test]
    fn pending_labels_cover_every_operation() -> Result<(), E> {
        let name: RuleName = "my-rule".parse()?;
        let save = PendingOp::Save { name: None };
        assert_eq!(save.pending_label(), "Saving new rule\u{2026}");
        assert_eq!(save.done_label(), "Saved new rule");
        let delete = PendingOp::Delete { name: name.clone() };
        assert_eq!(delete.pending_label(), "Deleting my-rule\u{2026}");
        assert_eq!(delete.done_label(), "Deleted my-rule");
        let bulk = PendingOp::Bulk {
            action: BulkAction::Enable,
            count: 3,
        };
        assert_eq!(bulk.pending_label(), "Enabling 3 rule(s)\u{2026}");
        assert_eq!(bulk.done_label(), "Enabled 3 rules");
        assert_eq!(BulkAction::Delete.done_label(1), "Deleted 1 rule");
        let import = PendingOp::Import { count: 2 };
        assert_eq!(import.pending_label(), "Importing 2 rule(s)\u{2026}");
        assert_eq!(import.done_label(), "Imported 2 rule(s)");
        assert_eq!(
            PendingOp::Toggle {
                name: name.clone(),
                target: true
            }
            .toggle_target(&name),
            Some(true)
        );
        assert_eq!(save.toggle_target(&name), None);
        Ok(())
    }

    #[test]
    fn duration_labels_are_human_readable() -> Result<(), E> {
        assert_eq!(duration_label(RuleDuration::Always), "Always");
        assert_eq!(duration_label(RuleDuration::UntilRestart), "Until restart");
        assert_eq!(duration_label(RuleDuration::Once), "Once");
        assert_eq!(duration_label(RuleDuration::seconds(30)?), "30 seconds");
        assert_eq!(duration_label(RuleDuration::seconds(60)?), "1 minute");
        assert_eq!(duration_label(RuleDuration::seconds(300)?), "5 minutes");
        assert_eq!(duration_label(RuleDuration::seconds(3600)?), "1 hour");
        assert_eq!(duration_label(RuleDuration::seconds(43_200)?), "12 hours");
        assert_eq!(duration_label(RuleDuration::seconds(90)?), "90 seconds");
        Ok(())
    }

    #[test]
    fn tidy_findings_flag_rows_and_set_the_chip() -> Result<(), E> {
        let now_secs = 1_700_000_000_i64;
        let curl = Operator::simple(Operand::ProcessPath, "/usr/bin/curl", false)?;
        let mut allow = mk_rule(
            "allow-curl",
            curl.clone(),
            Verdict::Allow,
            RuleDuration::Always,
            now_secs,
        )?;
        allow.precedence = false;
        let mut deny = mk_rule(
            "000-deny-curl",
            curl,
            Verdict::Deny,
            RuleDuration::Always,
            now_secs,
        )?;
        deny.precedence = true;
        let rules = vec![allow, deny];
        let filters: BTreeSet<QuickFilter> = BTreeSet::new();
        let selection: BTreeSet<RuleName> = BTreeSet::new();
        let vm = build(&RulesBuild {
            rules: &rules,
            usage: &[],
            usage_available: true,
            now_nanos: base(now_secs),
            filters: &filters,
            selection: &selection,
            pending: None,
            page: 0,
        });
        assert_eq!(vm.tidy.total, 1);
        assert_eq!(
            vm.tidy.items.first().map(|item| item.rule.as_str()),
            Some("allow-curl")
        );
        let allow_row = vm
            .rows
            .iter()
            .find(|row| row.name == "allow-curl")
            .ok_or("allow row")?;
        assert!(allow_row.chips.contains(&"Tidy Up"));
        let tidy_chip = vm
            .filters
            .iter()
            .find(|chip| chip.key == QuickFilter::TidyFindings.key())
            .ok_or("tidy chip")?;
        assert_eq!(tidy_chip.count_label, "1");

        assert_eq!(verdict_label(Verdict::Reject), "Reject");
        Ok(())
    }
}
