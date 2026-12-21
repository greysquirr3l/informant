//! Token search over event rows, and grouping of rows into a count tree.
//!
//! Pure domain code: no traits, no I/O, no clock. "Now" and the local UTC
//! offset are parameters, and facts the event row does not carry (who decided,
//! direction, country) arrive in [`RowFacts`], filled by the store/adapter.
//!
//! Query syntax (whitespace separated, `"quoted phrases"` allowed, a leading
//! `-` negates a token): `app:` `host:` (glob with `*` and `?`, whole-host
//! match) `domain:` `ip:` (address or CIDR) `port:` `proto:` `country:`
//! `denied` `allowed` `silent` `incoming` `since:` `until:` (`30m`, `1h`,
//! `2d`, `today`, `yesterday`), anything else is free text. Unknown keys and
//! malformed values (`since:soon`, `port:abc`) fall back to free text; parsing
//! never fails. A token that starts with a quote is always free text.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use super::connection::EventRow;
use super::value::{Cidr, Domain, Protocol, Verdict};

const NANOS: i64 = 1_000_000_000;
const DAY_SECS: i64 = 86_400;

/// Label of the special destination group for private/loopback/link-local peers.
pub const LOCAL_NETWORK_LABEL: &str = "Local Network";
/// Label of the special group for connections initiated from outside.
pub const INCOMING_LABEL: &str = "Incoming Connections";

/// Who produced the verdict of an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecidedBy {
    /// A stored rule matched.
    Rule,
    /// The user answered a prompt.
    User,
    /// Silent mode answered without asking.
    Silent,
    /// The daemon's default action applied.
    Default,
}

/// Per-row facts the [`EventRow`] itself does not carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowFacts {
    /// Who decided.
    pub decided_by: DecidedBy,
    /// Whether the connection was initiated from outside.
    pub incoming: bool,
    /// Destination country (upper-case ISO 3166 alpha-2), if looked up.
    pub country: Option<[u8; 2]>,
}

/// Unit of a relative time span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeUnit {
    /// `m`
    Minutes,
    /// `h`
    Hours,
    /// `d`
    Days,
}

impl TimeUnit {
    const fn seconds(self) -> i64 {
        match self {
            Self::Minutes => 60,
            Self::Hours => 3600,
            Self::Days => DAY_SECS,
        }
    }

    const fn letter(self) -> char {
        match self {
            Self::Minutes => 'm',
            Self::Hours => 'h',
            Self::Days => 'd',
        }
    }
}

/// Value of a `since:` / `until:` token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeSpec {
    /// `amount` units before now (`30m`, `1h`, `2d`).
    Ago {
        /// Positive count of units.
        amount: u32,
        /// Unit.
        unit: TimeUnit,
    },
    /// Local midnight today (`since`) or the end of today (`until`).
    Today,
    /// Local midnight yesterday (`since`) or the end of yesterday (`until`).
    Yesterday,
}

impl fmt::Display for TimeSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ago { amount, unit } => write!(f, "{amount}{}", unit.letter()),
            Self::Today => f.write_str("today"),
            Self::Yesterday => f.write_str("yesterday"),
        }
    }
}

fn parse_span(value: &str) -> Option<TimeSpec> {
    match value {
        "today" => return Some(TimeSpec::Today),
        "yesterday" => return Some(TimeSpec::Yesterday),
        _ => {}
    }
    let unit = match value.chars().last()? {
        'm' => TimeUnit::Minutes,
        'h' => TimeUnit::Hours,
        'd' => TimeUnit::Days,
        _ => return None,
    };
    let digits = value.get(..value.len().checked_sub(1)?)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let amount: u32 = digits.parse().ok().filter(|n| *n > 0)?;
    Some(TimeSpec::Ago { amount, unit })
}

#[derive(Clone, Copy)]
enum Edge {
    Since,
    Until,
}

/// Instant (unix nanoseconds) a `since:`/`until:` value stands for.
fn bound_nanos(spec: TimeSpec, edge: Edge, now_nanos: i64, utc_offset_secs: i32) -> i64 {
    let now_secs = now_nanos.div_euclid(NANOS);
    let offset = i64::from(utc_offset_secs);
    let today_start = now_secs
        .saturating_add(offset)
        .div_euclid(DAY_SECS)
        .saturating_mul(DAY_SECS)
        .saturating_sub(offset);
    let secs = match (spec, edge) {
        (TimeSpec::Ago { amount, unit }, _) => {
            now_secs.saturating_sub(i64::from(amount).saturating_mul(unit.seconds()))
        }
        (TimeSpec::Today, Edge::Since) | (TimeSpec::Yesterday, Edge::Until) => today_start,
        (TimeSpec::Today, Edge::Until) => today_start.saturating_add(DAY_SECS),
        (TimeSpec::Yesterday, Edge::Since) => today_start.saturating_sub(DAY_SECS),
    };
    secs.saturating_mul(NANOS)
}

/// One search condition, without its negation flag (see [`Token`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Term {
    /// `app:<name>`: case-insensitive substring of the process path.
    App(String),
    /// `host:<glob>`: whole-host glob match (lower-case).
    Host(String),
    /// `domain:<d>`: the host is `d` or a subdomain of it.
    Domain(String),
    /// `ip:<addr-or-cidr>`: destination address.
    Ip(Cidr),
    /// `port:<n>`: destination port.
    Port(u16),
    /// `proto:<p>`: protocol (an IPv4/IPv6 pair such as `tcp`/`tcp6` match alike).
    Proto(Protocol),
    /// `country:<cc>`: destination country (upper-case).
    Country([u8; 2]),
    /// `denied`: verdict deny or reject.
    Denied,
    /// `allowed`: verdict allow.
    Allowed,
    /// `silent`: decided by Silent mode.
    Silent,
    /// `incoming`: initiated from outside.
    Incoming,
    /// `since:<span>`: at or after the instant.
    Since(TimeSpec),
    /// `until:<span>`: at or before the instant.
    Until(TimeSpec),
    /// Free text (lower-case): app, host, ip or exact port.
    Text(String),
}

/// A term plus an optional negation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// `-token`: the term must not match.
    pub negated: bool,
    /// The condition.
    pub term: Term,
}

fn quote_if_needed(value: &str) -> String {
    if value.chars().any(char::is_whitespace) {
        format!("\"{value}\"")
    } else {
        value.to_owned()
    }
}

impl fmt::Display for Term {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::App(v) => write!(f, "app:{}", quote_if_needed(v)),
            Self::Host(v) => write!(f, "host:{}", quote_if_needed(v)),
            Self::Domain(v) => write!(f, "domain:{}", quote_if_needed(v)),
            Self::Ip(cidr) => {
                let max = if cidr.addr().is_ipv4() { 32 } else { 128 };
                if cidr.prefix() == max {
                    write!(f, "ip:{}", cidr.addr())
                } else {
                    write!(f, "ip:{cidr}")
                }
            }
            Self::Port(p) => write!(f, "port:{p}"),
            Self::Proto(p) => write!(f, "proto:{p}"),
            Self::Country([a, b]) => {
                write!(f, "country:{}{}", char::from(*a), char::from(*b))
            }
            Self::Denied => f.write_str("denied"),
            Self::Allowed => f.write_str("allowed"),
            Self::Silent => f.write_str("silent"),
            Self::Incoming => f.write_str("incoming"),
            Self::Since(s) => write!(f, "since:{s}"),
            Self::Until(s) => write!(f, "until:{s}"),
            Self::Text(t) => {
                let plain = !t.chars().any(char::is_whitespace)
                    && !t.starts_with('-')
                    && parse_term(t) == Self::Text(t.clone());
                if plain {
                    f.write_str(t)
                } else {
                    write!(f, "\"{t}\"")
                }
            }
        }
    }
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.negated {
            f.write_str("-")?;
        }
        write!(f, "{}", self.term)
    }
}

fn keyed_term(key: &str, value: &str) -> Option<Term> {
    if value.is_empty() {
        return None;
    }
    let lower = value.to_lowercase();
    Some(match key {
        "app" => Term::App(lower),
        "host" => Term::Host(lower),
        "domain" => Term::Domain(lower),
        "ip" => Term::Ip(value.parse().ok()?),
        "port" => Term::Port(value.parse().ok()?),
        "proto" | "protocol" => Term::Proto(lower.parse().ok()?),
        "country" => {
            let bytes = lower.as_bytes();
            match bytes {
                [a, b] if a.is_ascii_alphabetic() && b.is_ascii_alphabetic() => {
                    Term::Country([a.to_ascii_uppercase(), b.to_ascii_uppercase()])
                }
                _ => return None,
            }
        }
        "since" => Term::Since(parse_span(&lower)?),
        "until" => Term::Until(parse_span(&lower)?),
        _ => return None,
    })
}

/// Interpret one unquoted token; anything unrecognised is free text.
fn parse_term(raw: &str) -> Term {
    let lower = raw.to_lowercase();
    match lower.as_str() {
        "denied" => return Term::Denied,
        "allowed" => return Term::Allowed,
        "silent" => return Term::Silent,
        "incoming" => return Term::Incoming,
        _ => {}
    }
    if let Some((key, value)) = raw.split_once(':')
        && let Some(term) = keyed_term(&key.to_lowercase(), value)
    {
        return term;
    }
    Term::Text(lower)
}

struct Raw {
    negated: bool,
    literal: bool,
    text: String,
}

/// Split on whitespace outside double quotes; quotes are removed. A leading
/// `-` marks negation, a leading quote marks a literal phrase.
fn split_tokens(input: &str) -> Vec<Raw> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut started = false;
    let mut dash = false;
    let mut literal = false;
    let mut had_quote = false;
    let mut flush =
        |cur: &mut String, dash: &mut bool, literal: &mut bool, had_quote: &mut bool| {
            if cur.is_empty() {
                if *dash && !*had_quote {
                    out.push(Raw {
                        negated: false,
                        literal: false,
                        text: "-".to_owned(),
                    });
                }
            } else {
                out.push(Raw {
                    negated: *dash,
                    literal: *literal,
                    text: std::mem::take(cur),
                });
            }
            *dash = false;
            *literal = false;
            *had_quote = false;
        };
    for c in input.chars() {
        if c == '"' {
            if !started {
                literal = true;
            }
            started = true;
            had_quote = true;
            in_quote = !in_quote;
        } else if in_quote {
            started = true;
            cur.push(c);
        } else if c.is_whitespace() {
            flush(&mut cur, &mut dash, &mut literal, &mut had_quote);
            started = false;
        } else if !started && !dash && c == '-' {
            dash = true;
        } else {
            started = true;
            cur.push(c);
        }
    }
    flush(&mut cur, &mut dash, &mut literal, &mut had_quote);
    out
}

/// A removable chip for the search field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chip {
    /// Canonical token text without the negation dash.
    pub text: String,
    /// Whether the token is negated (the view draws the dash/strike).
    pub negated: bool,
}

/// A parsed search: all tokens must hold.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Query {
    /// Tokens in the order typed.
    pub tokens: Vec<Token>,
}

impl Query {
    /// Parse user text. Never fails (see the module docs).
    #[must_use]
    pub fn parse(input: &str) -> Self {
        let tokens = split_tokens(input)
            .into_iter()
            .map(|raw| Token {
                negated: raw.negated,
                term: if raw.literal {
                    Term::Text(raw.text.to_lowercase())
                } else {
                    parse_term(&raw.text)
                },
            })
            .collect();
        Self { tokens }
    }

    /// No tokens: matches everything.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    /// One chip per token, in order.
    #[must_use]
    pub fn chips(&self) -> Vec<Chip> {
        self.tokens
            .iter()
            .map(|t| Chip {
                text: t.term.to_string(),
                negated: t.negated,
            })
            .collect()
    }

    /// The query without the token at `index` (unchanged if out of range).
    #[must_use]
    pub fn without(&self, index: usize) -> Self {
        let tokens = self
            .tokens
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != index)
            .map(|(_, t)| t.clone())
            .collect();
        Self { tokens }
    }
}

impl FromStr for Query {
    type Err = Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self::parse(s))
    }
}

impl fmt::Display for Query {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, token) in self.tokens.iter().enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            write!(f, "{token}")?;
        }
        Ok(())
    }
}

/// Shell-style glob: `*` any run, `?` any one character. Whole-string match.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0_usize, 0_usize);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        match p.get(pi) {
            Some('*') => {
                star = Some((pi, ti));
                pi += 1;
            }
            Some(c) if *c == '?' || Some(c) == t.get(ti) => {
                pi += 1;
                ti += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    pi = sp + 1;
                    ti = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    while p.get(pi) == Some(&'*') {
        pi += 1;
    }
    pi == p.len()
}

const fn proto_family(p: Protocol) -> Protocol {
    match p {
        Protocol::Tcp6 => Protocol::Tcp,
        Protocol::Udp6 => Protocol::Udp,
        Protocol::UdpLite6 => Protocol::UdpLite,
        Protocol::Sctp6 => Protocol::Sctp,
        Protocol::Icmp6 => Protocol::Icmp,
        other => other,
    }
}

fn path_lower(row: &EventRow) -> Option<String> {
    row.process.as_ref().map(|p| p.as_str().to_lowercase())
}

fn term_matches(
    term: &Term,
    row: &EventRow,
    facts: RowFacts,
    now_nanos: i64,
    utc_offset_secs: i32,
) -> bool {
    let host = || row.host.as_ref().map(|h| h.as_str().to_lowercase());
    match term {
        Term::App(s) => path_lower(row).is_some_and(|p| p.contains(s.as_str())),
        Term::Host(glob) => host().is_some_and(|h| glob_match(glob, &h)),
        Term::Domain(d) => host().is_some_and(|h| {
            h == *d
                || h.strip_suffix(d.as_str())
                    .is_some_and(|rest| rest.ends_with('.'))
        }),
        Term::Ip(cidr) => cidr.contains(row.ip),
        Term::Port(p) => row.port.0 == *p,
        Term::Proto(p) => proto_family(row.protocol) == proto_family(*p),
        Term::Country(cc) => facts.country == Some(*cc),
        Term::Denied => matches!(row.verdict, Verdict::Deny | Verdict::Reject),
        Term::Allowed => row.verdict == Verdict::Allow,
        Term::Silent => facts.decided_by == DecidedBy::Silent,
        Term::Incoming => facts.incoming,
        Term::Since(s) => {
            row.timestamp_nanos >= bound_nanos(*s, Edge::Since, now_nanos, utc_offset_secs)
        }
        Term::Until(s) => {
            row.timestamp_nanos <= bound_nanos(*s, Edge::Until, now_nanos, utc_offset_secs)
        }
        Term::Text(t) => {
            path_lower(row).is_some_and(|p| p.contains(t.as_str()))
                || host().is_some_and(|h| h.contains(t.as_str()))
                || row.ip.to_string().contains(t.as_str())
                || row.port.to_string() == *t
        }
    }
}

/// Whether `row` satisfies every token of `query` (an empty query matches all).
#[must_use]
pub fn matches(
    query: &Query,
    row: &EventRow,
    facts: &RowFacts,
    now_nanos: i64,
    utc_offset_secs: i32,
) -> bool {
    query.tokens.iter().all(|token| {
        term_matches(&token.term, row, *facts, now_nanos, utc_offset_secs) != token.negated
    })
}

/// Whether `ip` is a private, loopback or link-local destination (IPv4-mapped
/// IPv6 addresses are judged by their IPv4 part).
#[must_use]
pub fn is_local_network(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_local_v4(v4),
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map_or_else(|| is_local_v6(v6), is_local_v4),
    }
}

const fn is_local_v4(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_loopback() || ip.is_link_local()
}

fn is_local_v6(ip: Ipv6Addr) -> bool {
    let first = ip.segments().first().copied().unwrap_or(0);
    ip.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
}

/// What to group by at the top level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupBy {
    /// By process; children are destination domains.
    App,
    /// By destination domain; children are apps.
    Domain,
    /// By destination country; children are destination domains.
    Country,
}

/// One node of the grouped tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// Stable identity (path, domain, country code, `local-network`, ...).
    pub key: String,
    /// Text shown to the user.
    pub label: String,
    /// Total rows.
    pub count: u32,
    /// Rows with an allow verdict.
    pub allowed: u32,
    /// Rows with a deny or reject verdict.
    pub denied: u32,
    /// Sub-groups (empty on children).
    pub children: Vec<Self>,
}

#[derive(Default)]
struct Acc {
    label: String,
    count: u32,
    allowed: u32,
    denied: u32,
    children: BTreeMap<String, Self>,
}

impl Acc {
    const fn bump(&mut self, verdict: Verdict) {
        self.count = self.count.saturating_add(1);
        match verdict {
            Verdict::Allow => self.allowed = self.allowed.saturating_add(1),
            Verdict::Deny | Verdict::Reject => self.denied = self.denied.saturating_add(1),
        }
    }

    fn into_group(self, key: String, max_children: usize) -> Group {
        Group {
            key,
            label: self.label,
            count: self.count,
            allowed: self.allowed,
            denied: self.denied,
            children: finish(self.children, max_children, true),
        }
    }
}

/// Sort by count desc, then label asc, then key asc; optionally collapse the tail.
fn finish(map: BTreeMap<String, Acc>, max_children: usize, collapse: bool) -> Vec<Group> {
    let mut groups: Vec<Group> = map
        .into_iter()
        .map(|(key, acc)| acc.into_group(key, max_children))
        .collect();
    groups.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| a.key.cmp(&b.key))
    });
    if collapse && groups.len() > max_children {
        let tail = groups.split_off(max_children);
        let mut more = Group {
            key: "more".to_owned(),
            label: format!("{} more…", tail.len()),
            count: 0,
            allowed: 0,
            denied: 0,
            children: Vec::new(),
        };
        for g in &tail {
            more.count = more.count.saturating_add(g.count);
            more.allowed = more.allowed.saturating_add(g.allowed);
            more.denied = more.denied.saturating_add(g.denied);
        }
        groups.push(more);
    }
    groups
}

fn app_key_label(row: &EventRow) -> (String, String) {
    row.process.as_ref().map_or_else(
        || ("unknown".to_owned(), "Unknown".to_owned()),
        |p| {
            let path = p.as_str();
            let name = path.rsplit('/').find(|s| !s.is_empty()).unwrap_or(path);
            (path.to_owned(), name.to_owned())
        },
    )
}

fn special_dest(row: &EventRow, facts: RowFacts) -> Option<(String, String)> {
    if facts.incoming {
        Some(("incoming".to_owned(), INCOMING_LABEL.to_owned()))
    } else if is_local_network(row.ip) {
        Some(("local-network".to_owned(), LOCAL_NETWORK_LABEL.to_owned()))
    } else {
        None
    }
}

fn dest_key_label(row: &EventRow, facts: RowFacts) -> (String, String) {
    if let Some(special) = special_dest(row, facts) {
        return special;
    }
    let name = row.host.as_ref().map_or_else(
        || row.ip.to_string(),
        |h| Domain::from_host(h).map_or_else(|| h.to_string(), |d| d.to_string()),
    );
    (name.clone(), name)
}

fn country_key_label(row: &EventRow, facts: RowFacts) -> (String, String) {
    if let Some([a, b]) = facts.country {
        let cc = format!("{}{}", char::from(a), char::from(b));
        return (cc.clone(), cc);
    }
    special_dest(row, facts).unwrap_or_else(|| ("unknown".to_owned(), "Unknown".to_owned()))
}

/// Key and label of the top-level group `by` puts `row` in.
///
/// The label is what the grouped list shows as the group heading; the key is
/// stable (a process path, a domain, a country code, or a special-group key
/// such as `local-network`).
#[must_use]
pub fn top_group_key(row: &EventRow, facts: RowFacts, by: GroupBy) -> (String, String) {
    match by {
        GroupBy::App => app_key_label(row),
        GroupBy::Domain => dest_key_label(row, facts),
        GroupBy::Country => country_key_label(row, facts),
    }
}

/// Key and label of the child group of `by` that `row` falls into.
#[must_use]
pub fn child_group_key(row: &EventRow, facts: RowFacts, by: GroupBy) -> (String, String) {
    match by {
        GroupBy::App | GroupBy::Country => dest_key_label(row, facts),
        GroupBy::Domain => app_key_label(row),
    }
}

/// Group rows into a two-level tree (see [`GroupBy`]).
///
/// Groups are sorted by
/// count descending then label; children beyond `max_children` collapse into
/// one `N more…` child that preserves the counts. Output order never depends
/// on input order or hashing.
#[must_use]
pub fn group<'a>(
    rows: impl IntoIterator<Item = (&'a EventRow, &'a RowFacts)>,
    by: GroupBy,
    max_children: usize,
) -> Vec<Group> {
    let mut top: BTreeMap<String, Acc> = BTreeMap::new();
    for (row, facts) in rows {
        let (pk, pl) = top_group_key(row, *facts, by);
        let (ck, cl) = child_group_key(row, *facts, by);
        let parent = top.entry(pk).or_default();
        pl.clone_into(&mut parent.label);
        parent.bump(row.verdict);
        let child = parent.children.entry(ck).or_default();
        child.label = cl;
        child.bump(row.verdict);
    }
    finish(top, max_children, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::value::Port;

    type R = Result<(), Box<dyn std::error::Error>>;

    const HOUR: i64 = 3600 * NANOS;

    fn row(
        app: Option<&str>,
        host: Option<&str>,
        ip: &str,
        port: u16,
        verdict: Verdict,
    ) -> Result<EventRow, Box<dyn std::error::Error>> {
        Ok(EventRow {
            process: app.map(str::parse).transpose()?,
            host: host.map(str::parse).transpose()?,
            ip: ip.parse()?,
            port: Port(port),
            protocol: Protocol::Tcp,
            verdict,
            timestamp_nanos: 1_000 * HOUR,
        })
    }

    const FACTS: RowFacts = RowFacts {
        decided_by: DecidedBy::Rule,
        incoming: false,
        country: None,
    };

    fn hit(q: &str, r: &EventRow, f: RowFacts) -> bool {
        matches(&Query::parse(q), r, &f, 1_000 * HOUR, 0)
    }

    #[test]
    fn parsing_table() -> R {
        let cases: &[(&str, &str)] = &[
            ("app:Firefox", "app:firefox"),
            ("host:*.Example.com", "host:*.example.com"),
            ("domain:example.com", "domain:example.com"),
            ("ip:10.0.0.0/8", "ip:10.0.0.0/8"),
            ("ip:1.2.3.4/32", "ip:1.2.3.4"),
            ("port:443", "port:443"),
            ("proto:UDP", "proto:udp"),
            ("country:de", "country:DE"),
            (
                "DENIED allowed silent incoming",
                "denied allowed silent incoming",
            ),
            ("since:1h until:yesterday", "since:1h until:yesterday"),
            ("-denied -app:curl", "-denied -app:curl"),
            ("\"hello world\"", "\"hello world\""),
            ("app:\"my app\"", "app:\"my app\""),
            ("since:soon", "since:soon"),
            ("since:0h", "since:0h"),
            ("port:abc port:70000", "port:abc port:70000"),
            ("country:usa", "country:usa"),
            ("proto:bogus", "proto:bogus"),
            ("nokey:val", "nokey:val"),
            ("\"denied\"", "\"denied\""),
            ("-", "\"-\""),
            ("  spaced   out  ", "spaced out"),
        ];
        for (input, canonical) in cases {
            let q = Query::parse(input);
            assert_eq!(q.to_string(), *canonical, "input {input:?}");
            let again: Query = q.to_string().parse()?;
            assert_eq!(again, q, "round trip {input:?}");
        }
        Ok(())
    }

    #[test]
    fn malformed_values_become_free_text() {
        let q = Query::parse("since:soon port:abc");
        assert!(
            q.tokens
                .iter()
                .all(|t| matches!(&t.term, Term::Text(_)) && !t.negated)
        );
        let q = Query::parse("\"denied\" denied");
        assert_eq!(
            q.tokens.iter().map(|t| &t.term).collect::<Vec<_>>(),
            vec![&Term::Text("denied".into()), &Term::Denied]
        );
    }

    #[test]
    fn negation_and_chips() {
        let q = Query::parse("-denied app:curl \"-x y\"");
        let chips = q.chips();
        assert_eq!(chips.len(), 3);
        assert_eq!(
            chips.first().map(|c| (c.text.as_str(), c.negated)),
            Some(("denied", true))
        );
        assert_eq!(
            chips.get(1).map(|c| (c.text.as_str(), c.negated)),
            Some(("app:curl", false))
        );
        assert_eq!(chips.get(2).map(|c| c.text.as_str()), Some("\"-x y\""));
        assert_eq!(q.without(0).to_string(), "app:curl \"-x y\"");
        assert_eq!(q.without(9), q);
        assert!(q.without(0).without(0).without(0).is_empty());
        assert!(Query::parse("   ").is_empty());
    }

    #[test]
    fn matching_each_token() -> R {
        let r = row(
            Some("/usr/bin/Firefox"),
            Some("www.Example.com"),
            "93.184.216.34",
            443,
            Verdict::Allow,
        )?;
        assert!(hit("", &r, FACTS));
        assert!(hit("app:firefox", &r, FACTS));
        assert!(hit("app:/usr/bin", &r, FACTS));
        assert!(!hit("app:curl", &r, FACTS));
        assert!(hit("host:www.example.com", &r, FACTS));
        assert!(hit("host:*.example.com", &r, FACTS));
        assert!(hit("host:w?w.*.com", &r, FACTS));
        assert!(!hit("host:example.com", &r, FACTS));
        assert!(hit("domain:example.com", &r, FACTS));
        assert!(!hit("domain:ample.com", &r, FACTS));
        assert!(hit("ip:93.184.0.0/16", &r, FACTS));
        assert!(hit("ip:93.184.216.34", &r, FACTS));
        assert!(!hit("ip:10.0.0.0/8", &r, FACTS));
        assert!(hit("port:443", &r, FACTS));
        assert!(!hit("port:80", &r, FACTS));
        assert!(hit("proto:tcp", &r, FACTS));
        assert!(!hit("proto:udp", &r, FACTS));
        assert!(hit("allowed", &r, FACTS));
        assert!(!hit("denied", &r, FACTS));
        assert!(hit("-denied", &r, FACTS));
        assert!(!hit("silent", &r, FACTS));
        assert!(!hit("incoming", &r, FACTS));
        // free text hits app, host, ip and port
        assert!(hit("fire", &r, FACTS));
        assert!(hit("www.exam", &r, FACTS));
        assert!(hit("93.184", &r, FACTS));
        assert!(hit("443", &r, FACTS));
        assert!(!hit("44", &r, FACTS));
        // all tokens must hold
        assert!(hit("allowed app:firefox port:443", &r, FACTS));
        assert!(!hit("allowed app:firefox port:80", &r, FACTS));
        let denied = row(None, None, "1.1.1.1", 53, Verdict::Reject)?;
        assert!(hit("denied", &denied, FACTS));
        let facts = RowFacts {
            decided_by: DecidedBy::Silent,
            incoming: true,
            country: Some(*b"DE"),
        };
        assert!(hit("silent incoming country:de", &r, facts));
        assert!(!hit("country:us", &r, facts));
        assert!(!hit("country:de", &r, FACTS));
        assert!(hit(
            "proto:tcp6",
            &row(None, None, "::1", 1, Verdict::Allow)?,
            FACTS
        ));
        Ok(())
    }

    #[test]
    fn time_tokens_use_now_and_offset() -> R {
        let day = 24 * HOUR;
        // now = 1000h = day 41, 16:00 UTC
        let now = 1_000 * HOUR;
        let mut r = row(None, None, "1.1.1.1", 1, Verdict::Allow)?;
        let at = |r: &mut EventRow, nanos: i64| r.timestamp_nanos = nanos;
        let m = |q: &str, r: &EventRow, off: i32| matches(&Query::parse(q), r, &FACTS, now, off);
        at(&mut r, now - HOUR / 2);
        assert!(m("since:1h", &r, 0));
        assert!(m("since:30m", &r, 0));
        assert!(!m("since:10m", &r, 0));
        assert!(m("until:10m", &r, 0));
        assert!(!m("until:1h", &r, 0));
        assert!(m("since:today", &r, 0));
        // yesterday (UTC) = 40*24h .. 41*24h
        at(&mut r, 40 * day + HOUR);
        assert!(m("since:yesterday until:yesterday", &r, 0));
        assert!(!m("since:today", &r, 0));
        assert!(m("until:yesterday", &r, 0));
        // with a -9h offset local midnight is 09:00 UTC, so 08:00 UTC is still yesterday
        at(&mut r, 41 * day + 8 * HOUR);
        assert!(m("since:today", &r, 0));
        assert!(!m("since:today", &r, -9 * 3600));
        assert!(m("until:yesterday", &r, -9 * 3600));
        assert_eq!(m("since:soon", &r, 0), hit("soon", &r, FACTS));
        Ok(())
    }

    #[test]
    fn local_network_helper() -> R {
        for ip in [
            "10.1.2.3",
            "192.168.0.1",
            "172.16.5.5",
            "127.0.0.1",
            "169.254.1.1",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:192.168.1.1",
        ] {
            assert!(is_local_network(ip.parse()?), "{ip}");
        }
        for ip in ["8.8.8.8", "172.32.0.1", "2001:db8::1", "::ffff:8.8.8.8"] {
            assert!(!is_local_network(ip.parse()?), "{ip}");
        }
        Ok(())
    }

    fn sample() -> Result<Vec<(EventRow, RowFacts)>, Box<dyn std::error::Error>> {
        let incoming = RowFacts {
            incoming: true,
            ..FACTS
        };
        let de = RowFacts {
            country: Some(*b"DE"),
            ..FACTS
        };
        Ok(vec![
            (
                row(
                    Some("/usr/bin/firefox"),
                    Some("a.example.com"),
                    "1.1.1.1",
                    443,
                    Verdict::Allow,
                )?,
                de,
            ),
            (
                row(
                    Some("/usr/bin/firefox"),
                    Some("b.example.com"),
                    "1.1.1.2",
                    443,
                    Verdict::Allow,
                )?,
                de,
            ),
            (
                row(
                    Some("/usr/bin/firefox"),
                    Some("cdn.spotify.com"),
                    "1.1.1.3",
                    443,
                    Verdict::Deny,
                )?,
                FACTS,
            ),
            (
                row(
                    Some("/usr/bin/firefox"),
                    None,
                    "192.168.1.5",
                    80,
                    Verdict::Allow,
                )?,
                FACTS,
            ),
            (
                row(
                    Some("/usr/bin/curl"),
                    Some("example.com"),
                    "1.1.1.1",
                    443,
                    Verdict::Allow,
                )?,
                de,
            ),
            (
                row(
                    Some("/usr/bin/sshd"),
                    None,
                    "203.0.113.9",
                    22,
                    Verdict::Reject,
                )?,
                incoming,
            ),
            (row(None, None, "9.9.9.9", 53, Verdict::Allow)?, FACTS),
        ])
    }

    fn run(by: GroupBy, max: usize) -> Result<Vec<Group>, Box<dyn std::error::Error>> {
        let data = sample()?;
        Ok(group(data.iter().map(|(r, f)| (r, f)), by, max))
    }

    #[test]
    fn group_by_app_orders_and_counts() -> R {
        let groups = run(GroupBy::App, 10)?;
        let labels: Vec<&str> = groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(labels, ["firefox", "Unknown", "curl", "sshd"]);
        let ff = groups.first().ok_or("no firefox")?;
        assert_eq!((ff.count, ff.allowed, ff.denied), (4, 3, 1));
        assert_eq!(ff.key, "/usr/bin/firefox");
        let kids: Vec<(&str, u32)> = ff
            .children
            .iter()
            .map(|c| (c.label.as_str(), c.count))
            .collect();
        assert_eq!(
            kids,
            [("example.com", 2), ("Local Network", 1), ("spotify.com", 1)]
        );
        let sshd = groups.last().ok_or("no sshd")?;
        assert_eq!(sshd.denied, 1);
        assert_eq!(
            sshd.children.first().map(|c| c.label.as_str()),
            Some(INCOMING_LABEL)
        );
        Ok(())
    }

    #[test]
    fn group_by_domain_and_country() -> R {
        let groups = run(GroupBy::Domain, 10)?;
        let top = groups.first().ok_or("empty")?;
        assert_eq!(top.label, "example.com");
        assert_eq!(top.count, 3);
        let apps: Vec<(&str, u32)> = top
            .children
            .iter()
            .map(|c| (c.label.as_str(), c.count))
            .collect();
        assert_eq!(apps, [("firefox", 2), ("curl", 1)]);
        assert!(groups.iter().any(|g| g.label == LOCAL_NETWORK_LABEL));
        assert!(groups.iter().any(|g| g.label == INCOMING_LABEL));

        let groups = run(GroupBy::Country, 10)?;
        let labels: Vec<&str> = groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(
            labels,
            ["DE", "Unknown", "Incoming Connections", "Local Network"]
        );
        assert_eq!(groups.first().map(|g| g.count), Some(3));
        Ok(())
    }

    #[test]
    fn group_collapses_tail_and_keeps_counts() -> R {
        let groups = run(GroupBy::App, 1)?;
        let ff = groups.first().ok_or("empty")?;
        assert_eq!(ff.children.len(), 2);
        let more = ff.children.get(1).ok_or("no tail")?;
        assert_eq!(more.label, "2 more…");
        assert_eq!(more.count, 2);
        assert_eq!(ff.children.iter().map(|c| c.count).sum::<u32>(), ff.count);
        // exactly at the limit: nothing collapses
        let groups = run(GroupBy::App, 3)?;
        assert_eq!(groups.first().map(|g| g.children.len()), Some(3));
        Ok(())
    }

    #[test]
    fn group_is_deterministic_regardless_of_input_order() -> R {
        let data = sample()?;
        let forward = group(data.iter().map(|(r, f)| (r, f)), GroupBy::App, 5);
        let backward = group(data.iter().rev().map(|(r, f)| (r, f)), GroupBy::App, 5);
        assert_eq!(forward, backward);
        assert_eq!(group(std::iter::empty(), GroupBy::Domain, 3), Vec::new());
        Ok(())
    }
}
