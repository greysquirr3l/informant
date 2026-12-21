//! Tidy Up rule analysis, rule explanations and rule summaries.
//!
//! Pure domain code: no traits, no I/O, no clock (`now` is a
//! parameter, unix seconds like [`Rule::created`]). Nothing here mutates or
//! deletes a rule; it only reports.
//!
//! # Evaluation order
//! Following docs/protocol.md 7.4 (`Loader.FindFirstMatch`): enabled rules are
//! visited **sorted by name** (byte order). A matching `deny`/`reject` rule or
//! a matching `precedence` rule stops the walk and decides; otherwise a later
//! match overrides an earlier one. [`evaluation_order`] is that name order.
//!
//! # What "shadowed" means here
//! Rule B is shadowed by rule A when A's operator is a *certain superset* of
//! B's (see [`covers`]) and A decides before B can: either A is terminal
//! (deny/reject/precedence) and sorts earlier, or B is a plain allow and A is
//! a deny/reject anywhere (a deny always beats a non-precedence allow). Only
//! enabled rules that are neither expired nor `once` take part.

use std::mem::discriminant;
use std::net::IpAddr;

use regex::RegexBuilder;

use super::connection::Connection;
use super::rule::{Operand, Operator, OperatorType, Rule};
use super::value::{Cidr, RuleDuration, RuleName, Verdict};

const WEEK_SECS: i64 = 7 * 86_400;
const FALLBACK_MAX_CHARS: usize = 60;

/// Category of a Tidy Up finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TidyKind {
    /// Same operator, verdict, precedence and duration class as an earlier rule.
    Duplicate,
    /// Never decides because another rule always decides first.
    Shadowed,
    /// A timed rule past its expiry, or a `once` rule left in the list.
    ExpiredTemporary,
    /// Enabled, older than seven days and never matched.
    NeverHit,
}

/// One suggestion; the caller decides what (if anything) to do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TidyFinding {
    /// The rule the finding is about.
    pub rule: RuleName,
    /// What is wrong.
    pub kind: TidyKind,
    /// The rule that causes it (duplicate of / shadowed by), if any.
    pub because: Option<RuleName>,
    /// Human-readable explanation.
    pub note: String,
}

/// Rules in the order the daemon visits them (by name, byte order).
#[must_use]
pub fn evaluation_order(rules: &[Rule]) -> Vec<&Rule> {
    let mut order: Vec<&Rule> = rules.iter().collect();
    order.sort_by(|a, b| a.name.cmp(&b.name));
    order
}

const fn is_terminal(rule: &Rule) -> bool {
    rule.precedence || !matches!(rule.verdict, Verdict::Allow)
}

const fn is_deny(rule: &Rule) -> bool {
    matches!(rule.verdict, Verdict::Deny | Verdict::Reject)
}

fn is_expired(rule: &Rule, now: i64) -> bool {
    match rule.duration {
        RuleDuration::For(secs) => rule.created.saturating_add(i64::from(secs.get())) < now,
        _ => false,
    }
}

/// Rules that take part in duplicate/shadow analysis.
fn analysable(rule: &Rule, now: i64) -> bool {
    rule.enabled && !is_expired(rule, now) && !matches!(rule.duration, RuleDuration::Once)
}

/// The `^(|.*\.)domain$` shape the prompt builds, as a lower-case domain.
fn domain_pattern(pattern: &str) -> Option<String> {
    let inner = pattern.strip_prefix("^(|.*\\.)")?.strip_suffix('$')?;
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if chars.next()? != '.' {
                return None;
            }
            out.push('.');
        } else if c.is_ascii_alphanumeric() || c == '-' {
            out.push(c.to_ascii_lowercase());
        } else {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

const UNIVERSAL_PATTERNS: [&str; 5] = [".*", "^.*$", "^.*", ".*$", "(?s).*"];

fn leaf_covers(a: &Operator, b: &Operator) -> bool {
    if *a.operand() == Operand::True {
        return true;
    }
    if a.kind() == OperatorType::Network {
        let Ok(net) = a.data().parse::<Cidr>() else {
            return false;
        };
        return match b.kind() {
            OperatorType::Network => b
                .data()
                .parse::<Cidr>()
                .is_ok_and(|inner| net.prefix() <= inner.prefix() && net.contains(inner.addr())),
            OperatorType::Simple if *b.operand() == Operand::DestIp => {
                b.data().parse::<IpAddr>().is_ok_and(|ip| net.contains(ip))
            }
            _ => false,
        };
    }
    if a.operand() != b.operand() {
        return false;
    }
    match (a.kind(), b.kind()) {
        (OperatorType::Simple, OperatorType::Simple) => {
            a.data() == b.data() || (!a.sensitive() && a.data().eq_ignore_ascii_case(b.data()))
        }
        (OperatorType::Regexp, OperatorType::Simple) => {
            // A case-sensitive pattern may miss case variants the literal accepts.
            (!a.sensitive() || b.sensitive())
                && RegexBuilder::new(a.data())
                    .case_insensitive(!a.sensitive())
                    .build()
                    .is_ok_and(|re| re.is_match(b.data()))
        }
        (OperatorType::Regexp, OperatorType::Regexp) => {
            if UNIVERSAL_PATTERNS.contains(&a.data()) {
                return true;
            }
            if a.sensitive() || b.sensitive() {
                return false;
            }
            match (domain_pattern(a.data()), domain_pattern(b.data())) {
                (Some(broad), Some(narrow)) => {
                    narrow == broad
                        || narrow
                            .strip_suffix(broad.as_str())
                            .is_some_and(|rest| rest.ends_with('.'))
                }
                _ => false,
            }
        }
        _ => false,
    }
}

/// Conservative superset test: `true` only when every connection matching `b`
/// certainly matches `a`. Handled cases:
///
/// * identical operators;
/// * `a` is the `true` operand (matches everything);
/// * `a` is an AND-list: every child of `a` covers `b`;
/// * `b` is an AND-list: `a` covers at least one child of `b`;
/// * same operand, simple vs simple (equal text, case-insensitively if `a` is
///   insensitive);
/// * same operand, a regexp that matches `b`'s literal (not when `a` is
///   case-sensitive and `b` is not);
/// * regexp vs regexp: `a` is `.*`-like, or both are the prompt's
///   `^(|.*\.)domain$` shape and `a`'s domain is a suffix of `b`'s;
/// * `dest.network` CIDR containing another CIDR or a `dest.ip` literal.
///
/// Anything else (general regexp inclusion, lists files, mixed operands) is
/// `false`, so a "shadowed" finding is never a guess.
#[must_use]
pub fn covers(a: &Operator, b: &Operator) -> bool {
    if a == b {
        return true;
    }
    if a.kind() == OperatorType::List {
        return a.children().iter().all(|child| covers(child, b));
    }
    if b.kind() == OperatorType::List {
        return b.children().iter().any(|child| covers(a, child));
    }
    leaf_covers(a, b)
}

fn describe_shadower(a: &Rule) -> String {
    let how = if a.precedence {
        format!("{}, precedence", a.verdict)
    } else {
        a.verdict.to_string()
    };
    format!("'{}' ({how})", a.name)
}

/// Analyse `rules` for Tidy Up.
///
/// `hits` is `(rule name, hit count)` from the daemon's
/// statistics (a rule missing from it counts as zero hits); `now` is unix
/// seconds. Findings follow evaluation order. Nothing is changed or deleted.
#[must_use]
pub fn tidy(rules: &[Rule], hits: &[(RuleName, u64)], now: i64) -> Vec<TidyFinding> {
    let order = evaluation_order(rules);
    let mut findings = Vec::new();
    for (i, rule) in order.iter().copied().enumerate() {
        if matches!(rule.duration, RuleDuration::Once) {
            findings.push(TidyFinding {
                rule: rule.name.clone(),
                kind: TidyKind::ExpiredTemporary,
                because: None,
                note: "a 'once' rule was left in the list; it only applied to one connection"
                    .to_owned(),
            });
        } else if is_expired(rule, now) {
            findings.push(TidyFinding {
                rule: rule.name.clone(),
                kind: TidyKind::ExpiredTemporary,
                because: None,
                note: format!("timed rule ({}) has expired", rule.duration),
            });
        }
        if !analysable(rule, now) {
            continue;
        }
        let earlier = || order.iter().copied().take(i).filter(|r| analysable(r, now));
        let later = || {
            order
                .iter()
                .copied()
                .skip(i + 1)
                .filter(|r| analysable(r, now))
        };
        let duplicate = earlier().find(|a| {
            a.operator == rule.operator
                && a.verdict == rule.verdict
                && a.precedence == rule.precedence
                && discriminant(&a.duration) == discriminant(&rule.duration)
        });
        if let Some(first) = duplicate {
            findings.push(TidyFinding {
                rule: rule.name.clone(),
                kind: TidyKind::Duplicate,
                because: Some(first.name.clone()),
                note: format!("same match, verdict and duration as '{}'", first.name),
            });
        } else if let Some((by, note)) = earlier()
            .find(|a| is_terminal(a) && covers(&a.operator, &rule.operator))
            .map(|a| {
                let agree = if a.verdict == rule.verdict {
                    "same verdict, so this rule is redundant"
                } else {
                    "different verdict, so this rule never takes effect"
                };
                (
                    a,
                    format!("{} decides first ({agree})", describe_shadower(a)),
                )
            })
            .or_else(|| {
                if is_terminal(rule) {
                    return None;
                }
                later()
                    .find(|a| is_deny(a) && covers(&a.operator, &rule.operator))
                    .map(|a| {
                        (
                            a,
                            format!(
                                "{} denies everything this rule allows, and a deny always wins",
                                describe_shadower(a)
                            ),
                        )
                    })
            })
        {
            findings.push(TidyFinding {
                rule: rule.name.clone(),
                kind: TidyKind::Shadowed,
                because: Some(by.name.clone()),
                note,
            });
        }
        let count = hits
            .iter()
            .find(|(name, _)| *name == rule.name)
            .map_or(0, |(_, n)| *n);
        if count == 0 && rule.created > 0 && rule.created.saturating_add(WEEK_SECS) < now {
            findings.push(TidyFinding {
                rule: rule.name.clone(),
                kind: TidyKind::NeverHit,
                because: None,
                note: "enabled for over a week and never matched a connection".to_owned(),
            });
        }
    }
    findings
}

/// Why a rule that matches a connection does not decide it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InactiveReason {
    /// The rule is switched off.
    Disabled,
    /// A timed rule past its expiry.
    Expired,
    /// Another matching rule decides instead.
    ShadowedBy(RuleName),
}

/// How one rule relates to one connection (inspector "Rules" section).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleApplicability {
    /// The rule.
    pub name: RuleName,
    /// Its operator matches the connection (always true for listed rules).
    pub applies: bool,
    /// It is the rule that decides the connection.
    pub active: bool,
    /// When not active, why.
    pub inactive_reason: Option<InactiveReason>,
}

/// Every rule whose operator matches `conn`, enabled or not.
///
/// Listed in evaluation
/// order, with whether it decides the connection and, if not, why. The
/// deciding rule follows 7.4: the first matching terminal rule, else the last
/// matching rule.
#[must_use]
pub fn rules_for_connection(rules: &[Rule], conn: &Connection, now: i64) -> Vec<RuleApplicability> {
    let matching: Vec<&Rule> = evaluation_order(rules)
        .into_iter()
        .filter(|r| r.operator.matches(conn))
        .collect();
    let live = || {
        matching
            .iter()
            .copied()
            .filter(|r| r.enabled && !is_expired(r, now))
    };
    let winner = live()
        .find(|r| is_terminal(r))
        .or_else(|| live().next_back());
    matching
        .iter()
        .map(|rule| {
            let reason = if !rule.enabled {
                Some(InactiveReason::Disabled)
            } else if is_expired(rule, now) {
                Some(InactiveReason::Expired)
            } else {
                winner
                    .filter(|w| w.name != rule.name)
                    .map(|w| InactiveReason::ShadowedBy(w.name.clone()))
            };
            RuleApplicability {
                name: rule.name.clone(),
                applies: true,
                active: reason.is_none(),
                inactive_reason: reason,
            }
        })
        .collect()
}

/// A rule in one line, with the verdict the view colours the dot by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleSummary {
    /// Verdict (green allow / red deny).
    pub verdict: Verdict,
    /// Plain-language text such as `allow domain spotifycdn.com`.
    pub text: String,
}

enum Clause {
    Any,
    Process(String),
    Dest(String),
    Port(String),
    Proto(String),
    Other(String),
}

const LOCAL_RANGES: [&str; 8] = [
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "169.254.0.0/16",
    "127.0.0.0/8",
    "fe80::/10",
    "fc00::/7",
    "::1/128",
];

fn is_local_cidr(cidr: &Cidr) -> bool {
    LOCAL_RANGES
        .iter()
        .filter_map(|r| r.parse::<Cidr>().ok())
        .any(|range| range.contains(cidr.addr()) && cidr.prefix() >= range.prefix())
}

fn fallback(op: &Operator) -> String {
    let joiner = match op.kind() {
        OperatorType::Regexp => "~",
        OperatorType::Lists => "in",
        _ => "=",
    };
    let text = format!("{} {joiner} {}", op.operand(), op.data());
    if text.chars().count() > FALLBACK_MAX_CHARS {
        let cut: String = text.chars().take(FALLBACK_MAX_CHARS - 1).collect();
        format!("{cut}…")
    } else {
        text
    }
}

fn leaf_clause(op: &Operator) -> Clause {
    let data = op.data();
    match (op.kind(), op.operand()) {
        (_, Operand::True) => Clause::Any,
        (OperatorType::Simple, Operand::ProcessPath) => Clause::Process(
            data.rsplit('/')
                .find(|s| !s.is_empty())
                .unwrap_or(data)
                .to_owned(),
        ),
        (OperatorType::Simple, Operand::DestHost) => Clause::Dest(format!("host {data}")),
        (OperatorType::Regexp, Operand::DestHost) => domain_pattern(data).map_or_else(
            || Clause::Other(fallback(op)),
            |d| Clause::Dest(format!("domain {d}")),
        ),
        (OperatorType::Simple, Operand::DestIp) => Clause::Dest(format!("ip {data}")),
        (OperatorType::Network, Operand::DestNetwork) => match data.parse::<Cidr>() {
            Ok(c) if is_local_cidr(&c) => Clause::Dest("local network".to_owned()),
            _ => Clause::Dest(format!("network {data}")),
        },
        (OperatorType::Simple, Operand::DestPort)
            if !data.is_empty() && data.bytes().all(|b| b.is_ascii_digit()) =>
        {
            Clause::Port(data.to_owned())
        }
        (OperatorType::Simple, Operand::Protocol) => Clause::Proto(data.to_lowercase()),
        _ => Clause::Other(fallback(op)),
    }
}

fn collect_clauses(op: &Operator, out: &mut Vec<Clause>) {
    if op.kind() == OperatorType::List {
        for child in op.children() {
            collect_clauses(child, out);
        }
    } else {
        out.push(leaf_clause(op));
    }
}

/// One plain-language line for `rule`.
///
/// Examples: `allow domain spotifycdn.com`,
/// `allow firefox to host example.com on tcp port 443`, `deny any connection`.
/// Unknown shapes fall back to `<verdict> <operand> = <data>` (data cut to 60
/// characters). Direction ("incoming") cannot be derived from an `OpenSnitch`
/// operator, so no summary mentions it.
#[must_use]
pub fn rule_summary(rule: &Rule) -> RuleSummary {
    let mut clauses = Vec::new();
    collect_clauses(&rule.operator, &mut clauses);
    let (mut process, mut port, mut proto) = (None, None, None);
    let mut pieces: Vec<String> = Vec::new();
    for clause in clauses {
        match clause {
            Clause::Any => {}
            Clause::Process(p) if process.is_none() => process = Some(p),
            Clause::Port(p) if port.is_none() => port = Some(p),
            Clause::Proto(p) if proto.is_none() => proto = Some(p),
            Clause::Process(p) | Clause::Dest(p) | Clause::Other(p) | Clause::Proto(p) => {
                pieces.push(p);
            }
            Clause::Port(p) => pieces.push(format!("port {p}")),
        }
    }
    let wire = match (proto, port) {
        (Some(p), Some(n)) => Some(format!("{p} port {n}")),
        (Some(p), None) => Some(p),
        (None, Some(n)) => Some(format!("port {n}")),
        (None, None) => None,
    };
    let base = pieces.join(" and ");
    let target = match (base.is_empty(), wire) {
        (true, None) => None,
        (true, Some(w)) => Some(w),
        (false, None) => Some(base),
        (false, Some(w)) => Some(format!("{base} on {w}")),
    };
    let verdict = rule.verdict;
    let text = match (process, target) {
        (Some(p), Some(t)) => format!("{verdict} {p} to {t}"),
        (Some(p), None) => format!("{verdict} {p} to any destination"),
        (None, Some(t)) => format!("{verdict} {t}"),
        (None, None) => format!("{verdict} any connection"),
    };
    RuleSummary { verdict, text }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::value::{Pid, Port, Protocol, Uid};

    type R = Result<(), Box<dyn std::error::Error>>;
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

    fn curl() -> Result<Operator, E> {
        simple(Operand::ProcessPath, "/usr/bin/curl")
    }

    fn curl_example() -> Result<Operator, E> {
        Ok(Operator::list(vec![
            simple(Operand::DestHost, "example.com")?,
            curl()?,
        ])?)
    }

    fn only(findings: &[TidyFinding], kind: TidyKind) -> Vec<&TidyFinding> {
        findings.iter().filter(|f| f.kind == kind).collect()
    }

    #[test]
    fn precedence_deny_shadows_later_allow() -> R {
        // sorted by name: allow-... first, but the deny always wins over a plain allow
        let rules = vec![
            mk("allow-curl-example", curl_example()?, Verdict::Allow, false)?,
            mk("deny-curl", curl()?, Verdict::Deny, true)?,
        ];
        let f = tidy(&rules, &[], 10);
        assert_eq!(f.len(), 1);
        let first = f.first().ok_or("none")?;
        assert_eq!(first.kind, TidyKind::Shadowed);
        assert_eq!(first.rule.as_str(), "allow-curl-example");
        assert_eq!(
            first.because.as_ref().map(RuleName::as_str),
            Some("deny-curl")
        );

        // named to sort first, as the 000- trick does
        let rules = vec![
            mk("allow-curl-example", curl_example()?, Verdict::Allow, false)?,
            mk("000-deny-curl", curl()?, Verdict::Deny, true)?,
        ];
        let f = tidy(&rules, &[], 10);
        let first = f.first().ok_or("none")?;
        assert_eq!(first.kind, TidyKind::Shadowed);
        assert!(first.note.contains("never takes effect"), "{}", first.note);
        Ok(())
    }

    #[test]
    fn narrower_earlier_rule_does_not_shadow() -> R {
        let rules = vec![
            mk(
                "000-deny-curl-example",
                curl_example()?,
                Verdict::Deny,
                true,
            )?,
            mk("allow-curl", curl()?, Verdict::Allow, false)?,
        ];
        assert_eq!(tidy(&rules, &[], 10), Vec::new());
        // plain allows never shadow each other, even with a superset
        let rules = vec![
            mk("a-allow-curl", curl()?, Verdict::Allow, false)?,
            mk(
                "b-allow-curl-example",
                curl_example()?,
                Verdict::Allow,
                false,
            )?,
        ];
        assert_eq!(tidy(&rules, &[], 10), Vec::new());
        // a precedence allow earlier shadows a later deny it covers
        let rules = vec![
            mk("a-allow-curl", curl()?, Verdict::Allow, true)?,
            mk("b-deny-curl-example", curl_example()?, Verdict::Deny, false)?,
        ];
        let f = tidy(&rules, &[], 10);
        assert_eq!(f.first().map(|x| x.kind), Some(TidyKind::Shadowed));
        // unrelated hosts, disabled shadowers and unknown regexps never count
        let mut off = mk("000-deny-curl", curl()?, Verdict::Deny, true)?;
        off.enabled = false;
        let rules = vec![off, mk("allow-curl", curl()?, Verdict::Allow, false)?];
        assert_eq!(tidy(&rules, &[], 10), Vec::new());
        let weird = Operator::regexp(Operand::DestHost, "^a.*b$", false)?;
        let narrow = Operator::regexp(Operand::DestHost, "^axb$", false)?;
        assert!(!covers(&weird, &narrow));
        assert!(!covers(
            &simple(Operand::DestHost, "a.com")?,
            &simple(Operand::DestHost, "b.com")?
        ));
        Ok(())
    }

    #[test]
    fn coverage_cases() -> R {
        let any = Operator::simple(Operand::True, "", false)?;
        assert!(covers(&any, &curl()?));
        let dom = Operator::regexp(Operand::DestHost, r"^(|.*\.)example\.com$", false)?;
        let sub = Operator::regexp(Operand::DestHost, r"^(|.*\.)www\.example\.com$", false)?;
        assert!(covers(&dom, &sub));
        assert!(!covers(&sub, &dom));
        assert!(covers(&dom, &simple(Operand::DestHost, "api.Example.com")?));
        assert!(!covers(&dom, &simple(Operand::DestHost, "badexample.com")?));
        let sensitive_re = Operator::regexp(Operand::DestHost, "example", true)?;
        assert!(!covers(
            &sensitive_re,
            &simple(Operand::DestHost, "example")?
        ));
        let big = Operator::network("10.0.0.0/8")?;
        let small = Operator::network("10.1.2.0/24")?;
        assert!(covers(&big, &small));
        assert!(!covers(&small, &big));
        assert!(covers(&big, &simple(Operand::DestIp, "10.9.9.9")?));
        assert!(!covers(&big, &simple(Operand::DestIp, "11.0.0.1")?));
        let all = Operator::regexp(Operand::DestHost, ".*", false)?;
        assert!(covers(&all, &dom));
        assert!(covers(
            &simple(Operand::DestHost, "X.com")?,
            &simple(Operand::DestHost, "x.COM")?
        ));
        Ok(())
    }

    #[test]
    fn duplicates_and_precedence_difference() -> R {
        let rules = vec![
            mk("a-allow-curl", curl()?, Verdict::Allow, false)?,
            mk("b-allow-curl-again", curl()?, Verdict::Allow, false)?,
            mk("c-deny-curl", curl()?, Verdict::Deny, false)?,
        ];
        let f = tidy(&rules, &[], 10);
        let dup = only(&f, TidyKind::Duplicate);
        assert_eq!(dup.len(), 1);
        let d = dup.first().ok_or("none")?;
        assert_eq!(d.rule.as_str(), "b-allow-curl-again");
        assert_eq!(
            d.because.as_ref().map(RuleName::as_str),
            Some("a-allow-curl")
        );
        // both allows are also beaten by the deny
        let shadowed = only(&f, TidyKind::Shadowed);
        assert_eq!(shadowed.len(), 1);
        assert_eq!(
            shadowed.first().map(|s| s.rule.as_str()),
            Some("a-allow-curl")
        );

        // same operator and verdict but a precedence flag differs: not a duplicate
        let rules = vec![
            mk("a", curl()?, Verdict::Allow, false)?,
            mk("b", curl()?, Verdict::Allow, true)?,
        ];
        assert_eq!(only(&tidy(&rules, &[], 10), TidyKind::Duplicate).len(), 0);
        Ok(())
    }

    #[test]
    fn expired_once_and_never_hit() -> R {
        let mut timed = mk("timed", curl()?, Verdict::Allow, false)?;
        timed.duration = RuleDuration::seconds(60)?;
        timed.created = 100;
        let mut once = mk(
            "once",
            simple(Operand::DestPort, "1")?,
            Verdict::Allow,
            false,
        )?;
        once.duration = RuleDuration::Once;
        let mut old = mk(
            "old",
            simple(Operand::DestPort, "2")?,
            Verdict::Allow,
            false,
        )?;
        old.created = 1;
        let mut young = mk(
            "young",
            simple(Operand::DestPort, "3")?,
            Verdict::Allow,
            false,
        )?;
        young.created = 1_000_000 - 3600;
        let mut used = mk(
            "used",
            simple(Operand::DestPort, "4")?,
            Verdict::Allow,
            false,
        )?;
        used.created = 1;
        let mut unknown_age = mk(
            "zero",
            simple(Operand::DestPort, "5")?,
            Verdict::Allow,
            false,
        )?;
        unknown_age.created = 0;
        let rules = vec![timed, once, old, young, used, unknown_age];
        let hits = vec![("used".parse()?, 3)];
        let f = tidy(&rules, &hits, 1_000_000);
        let expired: Vec<&str> = only(&f, TidyKind::ExpiredTemporary)
            .iter()
            .map(|x| x.rule.as_str())
            .collect();
        assert_eq!(expired, ["once", "timed"]);
        let never: Vec<&str> = only(&f, TidyKind::NeverHit)
            .iter()
            .map(|x| x.rule.as_str())
            .collect();
        assert_eq!(never, ["old"]);
        // not yet expired
        let f = tidy(&rules, &hits, 150);
        assert_eq!(only(&f, TidyKind::ExpiredTemporary).len(), 1);
        Ok(())
    }

    fn conn() -> Result<Connection, E> {
        Ok(Connection {
            protocol: Protocol::Tcp,
            src_ip: "192.168.1.10".parse()?,
            src_port: Port(5000),
            dst_ip: "93.184.216.34".parse()?,
            dst_host: Some("example.com".parse()?),
            dst_port: Port(443),
            uid: Uid(1000),
            pid: Pid(1),
            process_path: Some("/usr/bin/curl".parse()?),
            detail: None,
        })
    }

    #[test]
    fn rules_for_connection_reasons() -> R {
        let mut disabled = mk("a-disabled", curl()?, Verdict::Allow, false)?;
        disabled.enabled = false;
        let mut expired = mk("b-expired", curl()?, Verdict::Allow, false)?;
        expired.duration = RuleDuration::seconds(10)?;
        expired.created = 1;
        let rules = vec![
            mk(
                "e-unrelated",
                simple(Operand::DestPort, "80")?,
                Verdict::Deny,
                false,
            )?,
            mk("d-deny-curl", curl()?, Verdict::Deny, false)?,
            mk("c-allow-curl", curl()?, Verdict::Allow, false)?,
            expired,
            disabled,
        ];
        let out = rules_for_connection(&rules, &conn()?, 1000);
        let names: Vec<&str> = out.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            ["a-disabled", "b-expired", "c-allow-curl", "d-deny-curl"]
        );
        assert_eq!(
            out.first().and_then(|r| r.inactive_reason.clone()),
            Some(InactiveReason::Disabled)
        );
        assert_eq!(
            out.get(1).and_then(|r| r.inactive_reason.clone()),
            Some(InactiveReason::Expired)
        );
        assert_eq!(
            out.get(2).and_then(|r| r.inactive_reason.clone()),
            Some(InactiveReason::ShadowedBy("d-deny-curl".parse()?))
        );
        let last = out.get(3).ok_or("none")?;
        assert!(last.active && last.applies && last.inactive_reason.is_none());

        // without a terminal rule the last matching rule overrides earlier ones
        let rules = vec![
            mk("a", curl()?, Verdict::Allow, false)?,
            mk(
                "b",
                simple(Operand::DestPort, "443")?,
                Verdict::Allow,
                false,
            )?,
        ];
        let out = rules_for_connection(&rules, &conn()?, 1000);
        assert_eq!(out.first().map(|r| r.active), Some(false));
        assert_eq!(out.get(1).map(|r| r.active), Some(true));
        Ok(())
    }

    #[test]
    fn summaries() -> R {
        let spotify = Operator::regexp(Operand::DestHost, r"^(|.*\.)spotifycdn\.com$", false)?;
        let table: Vec<(Operator, Verdict, &str)> = vec![
            (
                spotify.clone(),
                Verdict::Allow,
                "allow domain spotifycdn.com",
            ),
            (
                simple(Operand::DestHost, "x.org")?,
                Verdict::Deny,
                "deny host x.org",
            ),
            (
                simple(Operand::DestPort, "443")?,
                Verdict::Allow,
                "allow port 443",
            ),
            (
                simple(Operand::DestIp, "1.2.3.4")?,
                Verdict::Reject,
                "reject ip 1.2.3.4",
            ),
            (
                Operator::network("192.168.0.0/16")?,
                Verdict::Allow,
                "allow local network",
            ),
            (
                Operator::network("10.1.0.0/16")?,
                Verdict::Allow,
                "allow local network",
            ),
            (
                Operator::network("8.8.8.0/24")?,
                Verdict::Deny,
                "deny network 8.8.8.0/24",
            ),
            (
                Operator::simple(Operand::True, "", false)?,
                Verdict::Allow,
                "allow any connection",
            ),
            (curl()?, Verdict::Allow, "allow curl to any destination"),
            (
                Operator::list(vec![spotify, curl()?])?,
                Verdict::Allow,
                "allow curl to domain spotifycdn.com",
            ),
            (
                Operator::list(vec![
                    simple(Operand::Protocol, "tcp")?,
                    simple(Operand::DestPort, "443")?,
                ])?,
                Verdict::Allow,
                "allow tcp port 443",
            ),
            (
                Operator::list(vec![
                    simple(Operand::DestHost, "example.com")?,
                    simple(Operand::DestPort, "443")?,
                    curl()?,
                ])?,
                Verdict::Deny,
                "deny curl to host example.com on port 443",
            ),
            (
                Operator::regexp(Operand::ProcessPath, "^/opt/.*", false)?,
                Verdict::Allow,
                "allow process.path ~ ^/opt/.*",
            ),
            (
                simple(Operand::ProcessCommand, "curl --silent")?,
                Verdict::Allow,
                "allow process.command = curl --silent",
            ),
        ];
        for (op, verdict, expected) in table {
            let r = mk("r", op, verdict, false)?;
            let s = rule_summary(&r);
            assert_eq!(s.text, expected);
            assert_eq!(s.verdict, verdict);
        }
        let long = "x".repeat(100);
        let s = rule_summary(&mk(
            "r",
            simple(Operand::ProcessCommand, &long)?,
            Verdict::Allow,
            false,
        )?);
        assert_eq!(
            s.text.strip_prefix("allow ").map(|t| t.chars().count()),
            Some(60)
        );
        assert!(s.text.ends_with('…'));
        Ok(())
    }
}
