//! Blocklist subscriptions and per-line list parsing. Pure domain code: no
//! traits, no I/O, no clock (time is always a parameter).
//!
//! The adapter streams a downloaded body one line at a time and feeds each line
//! to [`parse_line`], recording outcomes in a [`ParseStats`]; it stops when
//! [`ParseStats::would_exceed`] turns true.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use super::rule::{Operand, Operator, Rule};
use super::value::{Cidr, DomainError, Host, RuleDuration, RuleName, Verdict};

/// Maximum accepted length of a subscription URL.
pub const URL_MAX: usize = 2048;

/// Hard cap on entries taken from one list.
pub const MAX_ENTRIES: usize = 2_000_000;

/// Prefix of the rule name generated for a subscription.
pub const RULE_NAME_PREFIX: &str = "informant-blocklist-";

const fn invalid(kind: &'static str, reason: &'static str) -> DomainError {
    DomainError::Invalid { kind, reason }
}

/// An `https://` list URL that is safe to fetch: no userinfo, no private or
/// loopback hosts (SSRF guard), no whitespace or control characters.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BlocklistUrl(Box<str>);

impl BlocklistUrl {
    /// The URL as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn is_private_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || a == 0
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && matches!(c, 0 | 2))
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && matches!(b, 18 | 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 240
}

fn is_private_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_private_v4(v4);
    }
    // Deprecated IPv4-compatible addresses (`::a.b.c.d`) reach the embedded
    // IPv4 destination where a stack still routes them; refuse the block.
    if ip.to_ipv4().is_some() {
        return true;
    }
    let segments = ip.segments();
    let first = segments.first().copied().unwrap_or(0);
    let second = segments.get(1).copied().unwrap_or(0);
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || first & 0xfe00 == 0xfc00
        || first & 0xffc0 == 0xfe80
        || first & 0xffc0 == 0xfec0
        || (first == 0x0064 && second == 0xff9b)
        || first == 0x2002
        || (first == 0x2001 && second == 0x0000)
        || (first == 0x0100 && second == 0x0000)
}

/// Whether `ip` is loopback, private, link-local, unspecified, multicast or
/// otherwise not a public unicast address.
fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => is_private_v6(v6),
    }
}

/// Whether `ip` is a public unicast address: not loopback, private,
/// link-local, unspecified, multicast or shared/CGNAT.
///
/// This is the address half of the blocklist SSRF guard. The fetching adapter
/// re-checks every address a hostname resolves to with it, because a public
/// looking name can still resolve to an internal address.
#[must_use]
pub fn is_public_address(ip: IpAddr) -> bool {
    !is_private_ip(ip)
}

/// Whether a resolved address set is non-empty and every address is public.
/// Default deny: an empty set is refused.
#[must_use]
pub fn resolved_addresses_public(addrs: &[IpAddr]) -> bool {
    !addrs.is_empty() && addrs.iter().all(|ip| is_public_address(*ip))
}

/// Strict DNS-name check: ASCII labels of `[A-Za-z0-9_-]` (no leading/trailing
/// dash), 1..=63 chars each, at most 253 total, at least two labels, and a
/// last label that is not purely numeric.
fn valid_hostname(name: &str) -> bool {
    if name.is_empty() || name.len() > 253 || !name.contains('.') {
        return false;
    }
    let mut last = "";
    for label in name.split('.') {
        let ok = !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !ok {
            return false;
        }
        last = label;
    }
    !last.bytes().all(|b| b.is_ascii_digit())
}

impl FromStr for BlocklistUrl {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        const KIND: &str = "blocklist url";
        if s.is_empty() {
            return Err(invalid(KIND, "empty"));
        }
        if s.len() > URL_MAX {
            return Err(invalid(KIND, "longer than 2048 characters"));
        }
        if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(invalid(KIND, "contains whitespace or control characters"));
        }
        if !s.is_ascii() {
            return Err(invalid(KIND, "must be ASCII (percent-encode)"));
        }
        let rest = match s.get(..8) {
            Some(p) if p.eq_ignore_ascii_case("https://") => s.get(8..).unwrap_or(""),
            _ => return Err(invalid(KIND, "scheme must be https")),
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.contains('@') {
            return Err(invalid(KIND, "userinfo not allowed"));
        }
        let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
            let (h, after) = inner
                .split_once(']')
                .ok_or_else(|| invalid(KIND, "bad IPv6 literal"))?;
            (h, after.strip_prefix(':'))
        } else {
            match authority.rsplit_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (authority, None),
            }
        };
        if let Some(p) = port
            && (p.is_empty() || p.parse::<u16>().is_err())
        {
            return Err(invalid(KIND, "bad port"));
        }
        if host.is_empty() {
            return Err(invalid(KIND, "empty host"));
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            if is_private_ip(ip) {
                return Err(invalid(KIND, "private or loopback address"));
            }
        } else {
            let lower = host.to_ascii_lowercase();
            if lower == "localhost"
                || lower.ends_with(".localhost")
                || lower.rsplit('.').next() == Some("local")
                || lower.ends_with(".internal")
                || lower.rsplit('.').next() == Some("lan")
            {
                return Err(invalid(KIND, "local host name"));
            }
            if !valid_hostname(&lower) {
                return Err(invalid(KIND, "invalid host"));
            }
        }
        Ok(Self(s.into()))
    }
}

impl TryFrom<&str> for BlocklistUrl {
    type Error = DomainError;

    fn try_from(s: &str) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl fmt::Display for BlocklistUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What a list contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlocklistKind {
    /// Hosts-file style (`0.0.0.0 host`) or bare host names.
    Hosts,
    /// Bare domains, adblock `||domain^`, or `*.domain`.
    Domains,
    /// One IP address per line.
    Ips,
    /// IP addresses and/or CIDR networks, one per line.
    Nets,
}

impl BlocklistKind {
    /// The word used on the wire and in the settings file.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hosts => "hosts",
            Self::Domains => "domains",
            Self::Ips => "ips",
            Self::Nets => "nets",
        }
    }
}

impl FromStr for BlocklistKind {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "hosts" => Ok(Self::Hosts),
            "domains" => Ok(Self::Domains),
            "ips" => Ok(Self::Ips),
            "nets" => Ok(Self::Nets),
            _ => Err(invalid("blocklist kind", "unknown kind")),
        }
    }
}

/// How often a subscription is refreshed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Refresh {
    /// Every hour.
    Hourly,
    /// Every 24 hours.
    Daily,
    /// Every 7 days.
    Weekly,
}

impl Refresh {
    /// The interval in seconds.
    #[must_use]
    pub const fn interval_secs(self) -> i64 {
        match self {
            Self::Hourly => 3600,
            Self::Daily => 86_400,
            Self::Weekly => 604_800,
        }
    }

    /// The word used on the wire and in the settings file.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hourly => "hourly",
            Self::Daily => "daily",
            Self::Weekly => "weekly",
        }
    }
}

impl FromStr for Refresh {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "hourly" => Ok(Self::Hourly),
            "daily" => Ok(Self::Daily),
            "weekly" => Ok(Self::Weekly),
            _ => Err(invalid("refresh interval", "unknown interval")),
        }
    }
}

/// Sanitised, rule-name-compatible slug for a subscription.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SubscriptionName(RuleName);

impl SubscriptionName {
    /// Map free text to a slug (see [`RuleName::sanitized_from`]). The slug is
    /// cut so that the generated rule name still fits the 128 char limit.
    #[must_use]
    pub fn new(text: &str) -> Self {
        let max = 128 - RULE_NAME_PREFIX.len();
        let name = RuleName::sanitized_from(text);
        let cut: String = name.as_str().chars().take(max).collect();
        Self(RuleName::sanitized_from(&cut))
    }

    /// The slug as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Display for SubscriptionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.as_str())
    }
}

impl FromStr for SubscriptionName {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let rule: RuleName = s.parse()?;
        let canonical = Self(rule);
        // A stored name must already be the slug `new` would produce; anything
        // else could alias another subscription or a directory of the same name.
        if canonical.as_str() == Self::new(canonical.as_str()).as_str() {
            Ok(canonical)
        } else {
            Err(invalid(
                "subscription name",
                "not a canonical subscription slug",
            ))
        }
    }
}

/// A subscribed list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlocklistSubscription {
    /// Slug identifying the subscription.
    pub name: SubscriptionName,
    /// Where to fetch it.
    pub url: BlocklistUrl,
    /// What the list contains.
    pub kind: BlocklistKind,
    /// Refresh cadence.
    pub refresh: Refresh,
    /// Unix seconds of the last successful fetch.
    pub last_fetched: Option<i64>,
    /// Entries accepted at the last fetch.
    pub entry_count: u32,
    /// Disabled subscriptions are never fetched.
    pub enabled: bool,
}

/// Whether `sub` should be fetched at `now` (unix seconds).
///
/// Due when enabled and either never fetched or at least one interval has
/// elapsed (the boundary is inclusive). Clock skew: a `last_fetched` in the
/// future is treated as "just fetched" (not due) unless it lies more than one
/// full interval ahead, which cannot be a plausible skew and is treated as
/// corrupt, so the list is fetched again.
#[must_use]
pub fn due(sub: &BlocklistSubscription, now: i64) -> bool {
    if !sub.enabled {
        return false;
    }
    let interval = sub.refresh.interval_secs();
    sub.last_fetched.is_none_or(|last| {
        let elapsed = now.saturating_sub(last);
        if elapsed < 0 {
            elapsed.saturating_neg() > interval
        } else {
            elapsed >= interval
        }
    })
}

/// A parsed list entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// Host name from a [`BlocklistKind::Hosts`] list.
    Host(Host),
    /// Domain from a [`BlocklistKind::Domains`] list (wildcard prefix removed).
    Domain(Host),
    /// Single IP address.
    Ip(IpAddr),
    /// IP network.
    Net(Cidr),
}

/// Result of parsing one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineOutcome {
    /// A usable entry.
    Entry(Entry),
    /// Blank, comment-only, or an ignored entry such as `localhost`.
    Skip,
    /// Not parseable for this kind.
    Invalid,
}

const IGNORED_HOSTS: &[&str] = &[
    "localhost",
    "localhost.localdomain",
    "local",
    "broadcasthost",
    "ip6-localhost",
    "ip6-loopback",
    "ip6-localnet",
    "ip6-mcastprefix",
    "ip6-allnodes",
    "ip6-allrouters",
    "ip6-allhosts",
];

enum Name {
    Ok(Host),
    Ignored,
    Bad,
}

fn classify_name(token: &str) -> Name {
    let t = token.strip_prefix("||").unwrap_or(token);
    let t = match t.split_once('^') {
        // Adblock options after the separator (`$third-party`...) narrow the
        // rule, so they are not a plain domain block.
        Some((_, rest)) if !rest.is_empty() => return Name::Bad,
        Some((domain, _)) => domain,
        None => t,
    };
    let t = t.strip_prefix("*.").unwrap_or(t);
    let t = t.strip_prefix('.').unwrap_or(t);
    let t = t.strip_suffix('.').unwrap_or(t).to_ascii_lowercase();
    if t.parse::<IpAddr>().is_ok() || IGNORED_HOSTS.contains(&t.as_str()) {
        return Name::Ignored;
    }
    if !valid_hostname(&t) {
        return Name::Bad;
    }
    t.parse::<Host>().map_or(Name::Bad, Name::Ok)
}

fn is_ip_token(token: &str) -> bool {
    token
        .split('%')
        .next()
        .is_some_and(|t| t.parse::<IpAddr>().is_ok())
}

/// Parse one line of a list of the given `kind`.
///
/// Handles `#` comments (whole-line and trailing), `!` adblock comments, CRLF
/// and surrounding whitespace. Host names are lower-cased and lose a trailing
/// dot. For [`BlocklistKind::Hosts`] and [`BlocklistKind::Domains`]: hosts-file
/// lines (`0.0.0.0 a.example`) yield the **first** usable host name on the line
/// (later names are ignored, so `0.0.0.0 a b` yields only `a`); `||x.example^`,
/// `*.x.example` and `.x.example` yield `x.example`; `localhost`-style names
/// and IP "names" are skipped. For [`BlocklistKind::Ips`] and
/// [`BlocklistKind::Nets`]: one address or CIDR per line.
#[must_use]
pub fn parse_line(kind: BlocklistKind, line: &str) -> LineOutcome {
    let text = line.split('#').next().unwrap_or("").trim();
    if text.is_empty() || text.starts_with('!') || text.starts_with('[') {
        return LineOutcome::Skip;
    }
    let mut tokens = text.split_whitespace();
    let Some(first) = tokens.next() else {
        return LineOutcome::Skip;
    };
    match kind {
        BlocklistKind::Ips | BlocklistKind::Nets => {
            if tokens.next().is_some() {
                return LineOutcome::Invalid;
            }
            if let Ok(ip) = first.parse::<IpAddr>() {
                return LineOutcome::Entry(Entry::Ip(ip));
            }
            if first.contains('/')
                && let Ok(net) = first.parse::<Cidr>()
            {
                return LineOutcome::Entry(Entry::Net(net));
            }
            LineOutcome::Invalid
        }
        BlocklistKind::Hosts | BlocklistKind::Domains => {
            let wrap = |h: Host| match kind {
                BlocklistKind::Hosts => Entry::Host(h),
                _ => Entry::Domain(h),
            };
            if is_ip_token(first) {
                let mut seen = false;
                for token in tokens {
                    seen = true;
                    match classify_name(token) {
                        Name::Ok(h) => return LineOutcome::Entry(wrap(h)),
                        Name::Ignored => {}
                        Name::Bad => return LineOutcome::Invalid,
                    }
                }
                return if seen {
                    LineOutcome::Skip
                } else {
                    LineOutcome::Invalid
                };
            }
            if tokens.next().is_some() {
                return LineOutcome::Invalid;
            }
            match classify_name(first) {
                Name::Ok(h) => LineOutcome::Entry(wrap(h)),
                Name::Ignored => LineOutcome::Skip,
                Name::Bad => LineOutcome::Invalid,
            }
        }
    }
}

/// Running totals while streaming a list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ParseStats {
    /// Entries accepted.
    pub entries: usize,
    /// Blank/comment/ignored lines.
    pub skipped: usize,
    /// Unparseable lines.
    pub invalid: usize,
}

impl ParseStats {
    /// Count one outcome.
    pub const fn record(&mut self, outcome: &LineOutcome) {
        match outcome {
            LineOutcome::Entry(_) => self.entries = self.entries.saturating_add(1),
            LineOutcome::Skip => self.skipped = self.skipped.saturating_add(1),
            LineOutcome::Invalid => self.invalid = self.invalid.saturating_add(1),
        }
    }

    /// Whether the entry cap ([`MAX_ENTRIES`]) is reached: the adapter must
    /// stop reading and discard or truncate the list.
    #[must_use]
    pub const fn would_exceed(&self) -> bool {
        self.entries >= MAX_ENTRIES
    }
}

/// Build the single deny rule that enforces `sub`.
///
/// `list_dir` is the absolute directory the root daemon reads (chosen by the
/// adapter; use one directory per subscription because the daemon loads every
/// file in it). Hosts and Domains map to `lists.domains`, Ips to `lists.ips`,
/// Nets to `lists.nets`. The verdict is Deny and the duration Always.
/// `precedence` is `false`: per protocol.md 7.4 the daemon already stops at the
/// first matching deny, so precedence would add nothing for a deny rule and
/// the flag is reserved for allow rules that must beat denies. The rule is
/// enabled iff the subscription is.
///
/// # Errors
/// Fails when `list_dir` is not an absolute path, contains `..` components or
/// control characters.
pub fn blocklist_rule(
    sub: &BlocklistSubscription,
    list_dir: &str,
    now: i64,
) -> Result<Rule, DomainError> {
    if !list_dir.starts_with('/')
        || list_dir.chars().any(char::is_control)
        || list_dir.split('/').any(|c| c == "..")
    {
        return Err(invalid(
            "blocklist directory",
            "must be an absolute path without '..'",
        ));
    }
    let operand = match sub.kind {
        BlocklistKind::Hosts | BlocklistKind::Domains => Operand::ListsDomains,
        BlocklistKind::Ips => Operand::ListsIps,
        BlocklistKind::Nets => Operand::ListsNets,
    };
    Ok(Rule {
        name: RuleName::sanitized_from(&format!("{RULE_NAME_PREFIX}{}", sub.name)),
        description: format!("Informant blocklist: {}", sub.name),
        enabled: sub.enabled,
        precedence: false,
        nolog: false,
        verdict: Verdict::Deny,
        duration: RuleDuration::Always,
        operator: Operator::lists(operand, list_dir, false)?,
        created: now,
    })
}

/// Topic of a suggested list (Little Snitch style categories).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Topic {
    /// Malware and phishing hosts.
    Malware,
    /// Advertising and tracking.
    Advertising,
    /// Fraud and scams.
    Fraud,
}

impl Topic {
    /// The word used in wire DTOs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Malware => "malware",
            Self::Advertising => "advertising",
            Self::Fraud => "fraud",
        }
    }
}

/// A well-known list offered as a suggestion; never subscribed automatically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SuggestedList {
    /// Display name.
    pub name: &'static str,
    /// https URL.
    pub url: &'static str,
    /// Content kind.
    pub kind: BlocklistKind,
    /// Suggested refresh cadence.
    pub refresh: Refresh,
    /// One-line description.
    pub description: &'static str,
    /// Category.
    pub topic: Topic,
    /// Always `false`: nothing is enabled without the user's action.
    pub enabled_by_default: bool,
}

/// Curated suggestions. Never enabled by default.
#[must_use]
pub fn suggested_defaults() -> Vec<SuggestedList> {
    vec![
        SuggestedList {
            name: "StevenBlack unified hosts",
            url: "https://raw.githubusercontent.com/StevenBlack/hosts/master/hosts",
            kind: BlocklistKind::Hosts,
            refresh: Refresh::Weekly,
            description: "Unified hosts file blocking adware and malware hosts.",
            topic: Topic::Advertising,
            enabled_by_default: false,
        },
        SuggestedList {
            name: "URLhaus malware hosts",
            url: "https://urlhaus.abuse.ch/downloads/hostfile/",
            kind: BlocklistKind::Hosts,
            refresh: Refresh::Daily,
            description: "Hosts currently serving malware, from abuse.ch URLhaus.",
            topic: Topic::Malware,
            enabled_by_default: false,
        },
        SuggestedList {
            name: "Peter Lowe's ad server list",
            url: "https://pgl.yoyo.org/adservers/serverlist.php?hostformat=hosts&showintro=0&mimetype=plaintext",
            kind: BlocklistKind::Hosts,
            refresh: Refresh::Weekly,
            description: "Ad and tracking servers curated by Peter Lowe.",
            topic: Topic::Advertising,
            enabled_by_default: false,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn sub(
        refresh: Refresh,
        last: Option<i64>,
        enabled: bool,
    ) -> Result<BlocklistSubscription, DomainError> {
        Ok(BlocklistSubscription {
            name: SubscriptionName::new("My List!"),
            url: "https://example.com/list.txt".parse()?,
            kind: BlocklistKind::Hosts,
            refresh,
            last_fetched: last,
            entry_count: 0,
            enabled,
        })
    }

    fn host(s: &str) -> Result<Host, DomainError> {
        s.parse()
    }

    #[test]
    fn url_table() -> R {
        for ok in [
            "https://example.com/a.txt",
            "HTTPS://Example.com:8443/a?b=c#d",
            "https://1.1.1.1/list",
            "https://[2606:4700::1111]/x",
            "https://raw.githubusercontent.com/StevenBlack/hosts/master/hosts",
        ] {
            assert_eq!(ok.parse::<BlocklistUrl>()?.as_str(), ok);
        }
        let long = format!("https://example.com/{}", "a".repeat(URL_MAX));
        for bad in [
            "",
            "http://example.com/a",
            "file:///etc/passwd",
            "ftp://example.com/a",
            "example.com/a",
            "https://",
            "https:///path",
            "https://user:pass@example.com/",
            "https://user@example.com/",
            "https://exa mple.com/",
            "https://example.com/\n",
            "https://localhost/a",
            "https://foo.localhost/a",
            "https://127.0.0.1/a",
            "https://10.0.0.5/a",
            "https://192.168.1.1/a",
            "https://172.16.0.1/a",
            "https://169.254.169.254/a",
            "https://100.64.0.1/a",
            "https://0.0.0.0/a",
            "https://[::1]/a",
            "https://[fd00::1]/a",
            "https://[fe80::1]/a",
            "https://[fec0::1]/a",
            "https://[::ffff:127.0.0.1]/a",
            "https://[::169.254.169.254]/a",
            "https://[64:ff9b::a9fe:a9fe]/a",
            "https://[2002:7f00:1::1]/a",
            "https://example.com:notaport/a",
            "https://intranet/a",
            "https://2130706433/a",
            long.as_str(),
        ] {
            assert!(bad.parse::<BlocklistUrl>().is_err(), "{bad}");
        }
        Ok(())
    }

    #[test]
    fn resolved_addresses_must_all_be_public() -> R {
        for internal in [
            "127.0.0.1",
            "169.254.169.254",
            "10.0.0.5",
            "192.168.1.1",
            "172.16.0.1",
            "100.64.0.1",
            "0.0.0.0",
            "198.18.0.1",
            "192.0.2.1",
            "203.0.113.5",
            "240.0.0.1",
            "::1",
            "fe80::1",
            "fd00::1",
            "fec0::1",
            "::ffff:127.0.0.1",
            "::169.254.169.254",
            "::93.184.216.34",
            "64:ff9b::a9fe:a9fe",
            "2002:7f00:1::1",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
            "100::1",
            "224.0.0.1",
        ] {
            let ip: IpAddr = internal.parse()?;
            assert!(is_private_ip(ip), "{internal} should be internal");
            assert!(!resolved_addresses_public(&[ip]), "{internal}");
        }
        let public: IpAddr = "93.184.216.34".parse()?;
        let public_v6: IpAddr = "2606:4700:4700::1111".parse()?;
        assert!(resolved_addresses_public(&[public]));
        assert!(!resolved_addresses_public(&[]));
        assert!(!resolved_addresses_public(&[
            public,
            "169.254.169.254".parse()?
        ]));
        assert!(resolved_addresses_public(&[public, public_v6]));
        Ok(())
    }

    #[test]
    fn refresh_intervals() {
        assert_eq!(Refresh::Hourly.interval_secs(), 3600);
        assert_eq!(Refresh::Daily.interval_secs(), 86_400);
        assert_eq!(Refresh::Weekly.interval_secs(), 604_800);
    }

    #[test]
    fn subscription_name_is_slug() {
        assert_eq!(SubscriptionName::new("My List!").as_str(), "My-List");
        assert_eq!(SubscriptionName::new("").as_str(), "rule");
        assert!(
            SubscriptionName::new(&"x".repeat(500)).as_str().len() <= 128 - RULE_NAME_PREFIX.len()
        );
    }

    #[test]
    fn wire_names_round_trip() -> R {
        for kind in [
            BlocklistKind::Hosts,
            BlocklistKind::Domains,
            BlocklistKind::Ips,
            BlocklistKind::Nets,
        ] {
            assert_eq!(kind.as_str().parse::<BlocklistKind>()?, kind);
        }
        for refresh in [Refresh::Hourly, Refresh::Daily, Refresh::Weekly] {
            assert_eq!(refresh.as_str().parse::<Refresh>()?, refresh);
        }
        assert!("x".parse::<BlocklistKind>().is_err());
        assert!("x".parse::<Refresh>().is_err());
        for name in ["My-List", "stevenblack-unified-hosts", "rule"] {
            assert_eq!(name.parse::<SubscriptionName>()?.as_str(), name);
        }
        for bad in ["../x", "a b", "a/b", &"x".repeat(128)] {
            assert!(bad.parse::<SubscriptionName>().is_err(), "{bad}");
        }
        assert_eq!(Topic::Malware.as_str(), "malware");
        assert_eq!(Topic::Advertising.as_str(), "advertising");
        assert_eq!(Topic::Fraud.as_str(), "fraud");
        Ok(())
    }

    #[test]
    fn due_cases() -> R {
        let h = 3600;
        assert!(due(&sub(Refresh::Hourly, None, true)?, 0));
        assert!(!due(&sub(Refresh::Hourly, None, false)?, 0));
        let s = sub(Refresh::Hourly, Some(1000), true)?;
        assert!(!due(&s, 1000 + h - 1));
        assert!(due(&s, 1000 + h));
        assert!(due(&s, 1000 + h + 1));
        // Clock skew: slightly in the future is not due; more than one
        // interval ahead is treated as corrupt and due.
        assert!(!due(&s, 1000 - 1));
        assert!(!due(&s, 1000 - h));
        assert!(due(&s, 1000 - h - 1));
        let extreme = sub(Refresh::Daily, Some(i64::MAX), true)?;
        assert!(due(&extreme, i64::MIN));
        assert!(!due(&sub(Refresh::Daily, Some(0), false)?, i64::MAX));
        Ok(())
    }

    fn entry(kind: BlocklistKind, line: &str) -> Option<Entry> {
        match parse_line(kind, line) {
            LineOutcome::Entry(e) => Some(e),
            _ => None,
        }
    }

    #[test]
    fn skips_comments_and_blanks() {
        for line in [
            "",
            "   ",
            "\r\n",
            "# comment",
            "  # c",
            "! adblock",
            "[Adblock Plus 2.0]",
        ] {
            assert_eq!(
                parse_line(BlocklistKind::Hosts, line),
                LineOutcome::Skip,
                "{line:?}"
            );
        }
        assert_eq!(parse_line(BlocklistKind::Ips, "# x"), LineOutcome::Skip);
    }

    #[test]
    fn hosts_lines() -> R {
        let k = BlocklistKind::Hosts;
        assert_eq!(
            entry(k, "0.0.0.0 ads.example.com"),
            Some(Entry::Host(host("ads.example.com")?))
        );
        assert_eq!(
            entry(k, "127.0.0.1\tx.example.com\r\n"),
            Some(Entry::Host(host("x.example.com")?))
        );
        assert_eq!(
            entry(k, ":: x.example.com # trailing"),
            Some(Entry::Host(host("x.example.com")?))
        );
        assert_eq!(
            entry(k, "0.0.0.0 a.example.com b.example.com"),
            Some(Entry::Host(host("a.example.com")?))
        );
        assert_eq!(
            entry(k, "0.0.0.0 localhost b.example.com"),
            Some(Entry::Host(host("b.example.com")?))
        );
        for ignored in [
            "127.0.0.1 localhost",
            "127.0.0.1 localhost.localdomain",
            "255.255.255.255 broadcasthost",
            "::1 ip6-localhost",
            "::1 ip6-loopback",
            "0.0.0.0 0.0.0.0",
            "fe80::1%lo0 localhost",
            "localhost",
        ] {
            assert_eq!(parse_line(k, ignored), LineOutcome::Skip, "{ignored}");
        }
        assert_eq!(parse_line(k, "0.0.0.0"), LineOutcome::Invalid);
        assert_eq!(
            entry(k, "Example.COM."),
            Some(Entry::Host(host("example.com")?))
        );
        Ok(())
    }

    #[test]
    fn domain_lines() -> R {
        let k = BlocklistKind::Domains;
        assert_eq!(
            entry(k, "||ads.example.com^"),
            Some(Entry::Domain(host("ads.example.com")?))
        );
        assert_eq!(entry(k, "||ads.example.com^$third-party"), None);
        assert_eq!(
            entry(k, "*.example.com"),
            Some(Entry::Domain(host("example.com")?))
        );
        assert_eq!(
            entry(k, ".example.com"),
            Some(Entry::Domain(host("example.com")?))
        );
        assert_eq!(
            entry(k, "EXAMPLE.com. # c"),
            Some(Entry::Domain(host("example.com")?))
        );
        assert_eq!(parse_line(k, "junk"), LineOutcome::Invalid);
        assert_eq!(parse_line(k, "a b c"), LineOutcome::Invalid);
        assert_eq!(parse_line(k, "bad_chars!.com"), LineOutcome::Invalid);
        assert_eq!(parse_line(k, "-a.example.com"), LineOutcome::Invalid);
        assert_eq!(parse_line(k, "exa..mple.com"), LineOutcome::Invalid);
        assert_eq!(parse_line(k, "http://example.com/x"), LineOutcome::Invalid);
        Ok(())
    }

    #[test]
    fn ip_and_net_lines() -> R {
        for k in [BlocklistKind::Ips, BlocklistKind::Nets] {
            assert_eq!(entry(k, "1.2.3.4"), Some(Entry::Ip("1.2.3.4".parse()?)));
            assert_eq!(
                entry(k, "2001:db8::1 # c\r"),
                Some(Entry::Ip("2001:db8::1".parse()?))
            );
            assert_eq!(
                entry(k, "10.0.0.0/8"),
                Some(Entry::Net("10.0.0.0/8".parse()?))
            );
            assert_eq!(
                entry(k, "2001:db8::/32"),
                Some(Entry::Net("2001:db8::/32".parse()?))
            );
            for bad in [
                "junk",
                "1.2.3.4/33",
                "1.2.3.4 5.6.7.8",
                "example.com",
                "1.2.3/24",
            ] {
                assert_eq!(parse_line(k, bad), LineOutcome::Invalid, "{bad}");
            }
        }
        Ok(())
    }

    #[test]
    fn stats_and_cap() {
        let mut st = ParseStats::default();
        st.record(&parse_line(BlocklistKind::Domains, "a.example.com"));
        st.record(&parse_line(BlocklistKind::Domains, "# c"));
        st.record(&parse_line(BlocklistKind::Domains, "junk"));
        assert_eq!((st.entries, st.skipped, st.invalid), (1, 1, 1));
        assert!(!st.would_exceed());
        st.entries = MAX_ENTRIES - 1;
        assert!(!st.would_exceed());
        st.record(&parse_line(BlocklistKind::Domains, "b.example.com"));
        assert!(st.would_exceed());
    }

    #[test]
    fn rule_shape_per_kind() -> R {
        let mut s = sub(Refresh::Daily, None, true)?;
        for (kind, operand) in [
            (BlocklistKind::Hosts, Operand::ListsDomains),
            (BlocklistKind::Domains, Operand::ListsDomains),
            (BlocklistKind::Ips, Operand::ListsIps),
            (BlocklistKind::Nets, Operand::ListsNets),
        ] {
            s.kind = kind;
            let rule = blocklist_rule(&s, "/var/lib/informant/lists/my", 42)?;
            assert_eq!(rule.name.as_str(), "informant-blocklist-My-List");
            assert_eq!(rule.verdict, Verdict::Deny);
            assert_eq!(rule.duration, RuleDuration::Always);
            assert!(rule.enabled && !rule.precedence && !rule.nolog);
            assert_eq!(rule.created, 42);
            assert_eq!(
                rule.operator,
                Operator::lists(operand, "/var/lib/informant/lists/my", false)?
            );
        }
        s.enabled = false;
        assert!(!blocklist_rule(&s, "/x", 0)?.enabled);
        Ok(())
    }

    #[test]
    fn rule_rejects_bad_dirs() -> R {
        let s = sub(Refresh::Daily, None, true)?;
        for bad in ["", "relative/dir", "./x", "/a/../b", "/..", "/a\nb"] {
            assert!(blocklist_rule(&s, bad, 0).is_err(), "{bad:?}");
        }
        assert!(blocklist_rule(&s, "/a/b..c/d", 0).is_ok());
        Ok(())
    }

    #[test]
    fn suggestions_are_valid_and_off() {
        let list = suggested_defaults();
        assert_eq!(list.len(), 3);
        for s in list {
            assert!(s.url.parse::<BlocklistUrl>().is_ok(), "{}", s.url);
            assert!(!s.enabled_by_default);
        }
    }
}
