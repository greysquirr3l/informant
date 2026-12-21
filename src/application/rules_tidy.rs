//! View model for the Tidy Up panel.
//!
//! This wraps [`crate::domain::tidy::tidy`] so the HTML layer only lays out
//! strings. Nothing here changes or deletes a rule: a finding names the rule
//! and explains why it was flagged. "Never matched" findings need recorded
//! usage, so they are dropped when the history is unavailable.

use std::collections::BTreeSet;

use crate::domain::rule::Rule;
use crate::domain::tidy::{TidyFinding, TidyKind, tidy};
use crate::domain::value::RuleName;

/// Most findings rendered in the Tidy Up panel. The flagged set keeps every
/// rule name, so the quick filter and row badges stay accurate even when the
/// panel truncates.
pub const MAX_ROWS: usize = 100;

/// One Tidy Up finding with every label pre-computed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingVm {
    /// Rule name the finding is about.
    pub rule: String,
    /// Stable kind key used in `data-kind` (`duplicate`, `shadowed`, `expired`, `never-hit`).
    pub kind: &'static str,
    /// Human-readable kind badge.
    pub kind_label: &'static str,
    /// Explanation produced by the domain.
    pub note: String,
    /// `Shadowed by <rule>` or `Duplicate of <rule>`; empty for other kinds.
    pub because_label: String,
}

/// The Tidy Up panel's view model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TidyVm {
    /// Findings to render, capped at [`MAX_ROWS`].
    pub items: Vec<FindingVm>,
    /// Number of findings before the cap.
    pub total: usize,
    /// `1 finding` / `3 findings`, or empty when none.
    pub count_label: String,
    /// Rule names with at least one finding (never truncated).
    pub flagged: BTreeSet<RuleName>,
    /// Empty-state line or usage caveat, joined with spaces.
    pub note: String,
    /// Whether findings were left out of `items`.
    pub truncated: bool,
}

/// Stable key for a finding kind.
#[must_use]
pub const fn kind_key(kind: TidyKind) -> &'static str {
    match kind {
        TidyKind::Duplicate => "duplicate",
        TidyKind::Shadowed => "shadowed",
        TidyKind::ExpiredTemporary => "expired",
        TidyKind::NeverHit => "never-hit",
    }
}

/// Human-readable badge for a finding kind.
#[must_use]
pub const fn kind_label(kind: TidyKind) -> &'static str {
    match kind {
        TidyKind::Duplicate => "Duplicate",
        TidyKind::Shadowed => "Shadowed",
        TidyKind::ExpiredTemporary => "Expired temporary",
        TidyKind::NeverHit => "Never used",
    }
}

fn because_label(kind: TidyKind, because: Option<&RuleName>) -> String {
    match (kind, because) {
        (TidyKind::Shadowed, Some(name)) => format!("Shadowed by {name}"),
        (TidyKind::Duplicate, Some(name)) => format!("Duplicate of {name}"),
        _ => String::new(),
    }
}

fn item(finding: &TidyFinding) -> FindingVm {
    FindingVm {
        rule: finding.rule.to_string(),
        kind: kind_key(finding.kind),
        kind_label: kind_label(finding.kind),
        note: finding.note.clone(),
        because_label: because_label(finding.kind, finding.because.as_ref()),
    }
}

fn count_label(total: usize) -> String {
    match total {
        0 => String::new(),
        1 => "1 finding".to_owned(),
        n => format!("{n} findings"),
    }
}

fn note_line(total: usize, usage_available: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    if total == 0 {
        parts.push(if usage_available {
            "No duplicates, shadowed, expired or unused rules found.".to_owned()
        } else {
            "No duplicates, shadowed or expired rules found.".to_owned()
        });
    } else if total > MAX_ROWS {
        parts.push(format!("Showing the first {MAX_ROWS} of {total} findings."));
    }
    if !usage_available {
        parts.push(
            "Usage statistics are unavailable, so 'never matched' rules are not flagged."
                .to_owned(),
        );
    }
    parts.join(" ")
}

/// Build the Tidy Up view model from rules and recorded usage.
///
/// `usage` is the per-rule hit list. When `usage_available` is false the
/// "never matched" findings are omitted, because no hit counter exists to
/// support them.
#[must_use]
pub fn build(
    rules: &[Rule],
    usage: &[(RuleName, u64)],
    usage_available: bool,
    now_secs: i64,
) -> TidyVm {
    let discovered = tidy(rules, usage, now_secs);
    let mut flagged = BTreeSet::new();
    let mut items = Vec::new();
    let mut total = 0usize;
    for finding in &discovered {
        if !usage_available && finding.kind == TidyKind::NeverHit {
            continue;
        }
        flagged.insert(finding.rule.clone());
        total += 1;
        if items.len() < MAX_ROWS {
            items.push(item(finding));
        }
    }
    TidyVm {
        items,
        total,
        count_label: count_label(total),
        flagged,
        note: note_line(total, usage_available),
        truncated: total > MAX_ROWS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::rule::{Operand, Operator, Rule};
    use crate::domain::value::{RuleDuration, Verdict};

    type E = Box<dyn std::error::Error>;

    fn simple(operand: Operand, data: &str) -> Result<Operator, E> {
        Ok(Operator::simple(operand, data, false)?)
    }

    fn mk(name: &str, op: Operator, verdict: Verdict, precedence: bool) -> Result<Rule, E> {
        Ok(Rule {
            name: name.parse()?,
            description: String::new(),
            enabled: true,
            precedence,
            nolog: false,
            verdict,
            duration: RuleDuration::Always,
            operator: op,
            created: 0,
        })
    }

    #[test]
    fn shadowed_allow_is_flagged_and_names_the_shadower() -> Result<(), E> {
        let curl = simple(Operand::ProcessPath, "/usr/bin/curl")?;
        let rules = vec![
            mk("allow-curl", curl.clone(), Verdict::Allow, false)?,
            mk("000-deny-curl", curl, Verdict::Deny, true)?,
        ];
        let vm = build(&rules, &[], true, 10);
        assert_eq!(vm.total, 1);
        let first = vm.items.first().ok_or("one finding")?;
        assert_eq!(first.rule, "allow-curl");
        assert_eq!(first.kind, "shadowed");
        assert_eq!(first.kind_label, "Shadowed");
        assert_eq!(first.because_label, "Shadowed by 000-deny-curl");
        assert!(first.note.contains("000-deny-curl"), "{}", first.note);
        assert!(vm.flagged.contains(&"allow-curl".parse::<RuleName>()?));
        Ok(())
    }

    #[test]
    fn duplicate_and_expired_findings_are_listed() -> Result<(), E> {
        let op = simple(Operand::DestHost, "example.com")?;
        let mut expired = mk(
            "b-expired",
            simple(Operand::DestHost, "old.example")?,
            Verdict::Deny,
            false,
        )?;
        expired.duration = RuleDuration::seconds(60)?;
        expired.created = 1_000;
        let rules = vec![
            mk("a-one", op.clone(), Verdict::Allow, false)?,
            mk("a-two", op, Verdict::Allow, false)?,
            expired,
        ];
        let vm = build(&rules, &[], true, 1_000 + 61);
        let kinds: Vec<&str> = vm.items.iter().map(|i| i.kind).collect();
        assert!(kinds.contains(&"duplicate"), "{kinds:?}");
        assert!(kinds.contains(&"expired"), "{kinds:?}");
        let dup = vm
            .items
            .iter()
            .find(|i| i.kind == "duplicate")
            .ok_or("dup")?;
        assert_eq!(dup.because_label, "Duplicate of a-one");
        assert!(vm.flagged.contains(&"b-expired".parse::<RuleName>()?));
        Ok(())
    }

    #[test]
    fn never_hit_findings_need_usage() -> Result<(), E> {
        let mut old = mk(
            "old-rule",
            simple(Operand::DestHost, "example.org")?,
            Verdict::Allow,
            false,
        )?;
        old.created = 1_000;
        let now = 1_000 + 8 * 86_400;
        let rules = vec![old];
        let unavailable = build(&rules, &[], false, now);
        assert_eq!(unavailable.total, 0, "no bogus never-hit without usage");
        assert!(
            unavailable
                .note
                .contains("Usage statistics are unavailable")
        );
        assert!(
            !unavailable
                .flagged
                .contains(&"old-rule".parse::<RuleName>()?)
        );

        let available = build(&rules, &[], true, now);
        assert_eq!(available.total, 1);
        assert_eq!(available.items.first().map(|i| i.kind), Some("never-hit"));
        Ok(())
    }

    #[test]
    fn empty_state_explains_and_counts_are_formatted() {
        let vm = build(&[], &[], true, 0);
        assert_eq!(vm.items, Vec::new());
        assert_eq!(vm.count_label, "");
        assert!(vm.note.contains("No duplicates"));
    }
}
