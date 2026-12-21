//! Value objects with parse-don't-validate constructors.
//!
//! Everything here is pure: no I/O, no clock, no traits of our own.

use std::fmt;
use std::net::IpAddr;
use std::num::NonZeroU32;
use std::str::FromStr;
use std::sync::Arc;

use thiserror::Error;

/// Errors produced when constructing domain values.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DomainError {
    /// A value failed validation.
    #[error("invalid {kind}: {reason}")]
    Invalid {
        /// What was being parsed.
        kind: &'static str,
        /// Why it was rejected.
        reason: &'static str,
    },
    /// A regular expression did not compile.
    #[error("invalid regular expression {pattern:?}: {message}")]
    InvalidRegex {
        /// The offending pattern.
        pattern: String,
        /// Compiler message.
        message: String,
    },
    /// A piece of data needed to build a rule is absent from the connection.
    #[error("connection has no {0}")]
    Missing(&'static str),
}

const fn invalid(kind: &'static str, reason: &'static str) -> DomainError {
    DomainError::Invalid { kind, reason }
}

/// The daemon's "unknown" marker for pid/uid: Go `-1` cast to `uint32`.
const UNKNOWN_ID: u32 = u32::MAX;

/// Process identifier. `u32::MAX` means the daemon did not know it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Pid(pub u32);

impl Pid {
    /// Whether the daemon reported "unknown" (-1).
    #[must_use]
    pub const fn is_unknown(self) -> bool {
        self.0 == UNKNOWN_ID
    }
}

impl fmt::Display for Pid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// User identifier. `u32::MAX` means the daemon did not know it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Uid(pub u32);

impl Uid {
    /// Whether the daemon reported "unknown" (-1).
    #[must_use]
    pub const fn is_unknown(self) -> bool {
        self.0 == UNKNOWN_ID
    }
}

impl fmt::Display for Uid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Transport port. Port 0 is legal and means "no port" (ICMP: the daemon
/// sends 0 for `src_port`/`dst_port`, protocol.md 3.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Port(pub u16);

impl Port {
    /// Whether this is the "no port" value 0.
    #[must_use]
    pub const fn is_unspecified(self) -> bool {
        self.0 == 0
    }
}

impl fmt::Display for Port {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for Port {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse::<u16>()
            .map(Self)
            .map_err(|_| invalid("port", "not a number in 0..=65535"))
    }
}

/// Absolute path of a process executable (cheap to clone).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProcessPath(Arc<str>);

impl ProcessPath {
    /// The path as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for ProcessPath {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if !s.starts_with('/') {
            return Err(invalid("process path", "must be absolute"));
        }
        if s.contains('\0') {
            return Err(invalid("process path", "contains NUL"));
        }
        Ok(Self(Arc::from(s)))
    }
}

impl TryFrom<&str> for ProcessPath {
    type Error = DomainError;

    fn try_from(s: &str) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl fmt::Display for ProcessPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A destination host name: lower-cased, no trailing dot, no whitespace or
/// control characters. Non-ASCII (already-decoded IDN) is allowed; IP
/// literals are allowed too (see [`Host::as_ip`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Host(Arc<str>);

impl Host {
    /// The host as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The host as an IP address if it is an IP literal.
    #[must_use]
    pub fn as_ip(&self) -> Option<IpAddr> {
        self.0.parse().ok()
    }
}

impl FromStr for Host {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(invalid("host", "contains whitespace or control characters"));
        }
        let trimmed = s.strip_suffix('.').unwrap_or(s);
        if trimmed.is_empty() || trimmed.starts_with('.') || trimmed.contains("..") {
            return Err(invalid("host", "empty label"));
        }
        Ok(Self(Arc::from(trimmed.to_lowercase())))
    }
}

impl TryFrom<&str> for Host {
    type Error = DomainError;

    fn try_from(s: &str) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl fmt::Display for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Tiny built-in list of common multi-label public suffixes. This is a
/// heuristic, not the Public Suffix List: unlisted suffixes (for example
/// `pvt.k12.ma.us`) are treated as ordinary two-label domains.
const MULTI_LABEL_SUFFIXES: &[&str] = &[
    "co.uk", "org.uk", "ac.uk", "gov.uk", "me.uk", "com.au", "net.au", "org.au", "edu.au",
    "gov.au", "co.jp", "ne.jp", "or.jp", "ac.jp", "co.nz", "org.nz", "co.za", "com.br", "com.cn",
    "com.mx", "co.in", "co.kr", "com.tr", "com.tw", "com.hk", "com.sg", "com.ar",
];

/// Registrable-ish part of a [`Host`]: its last two labels, or last three when
/// the last two form a known multi-label public suffix such as `co.uk`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Domain(Arc<str>);

impl Domain {
    /// Derive the domain of a host. Returns `None` for IP literals.
    #[must_use]
    pub fn from_host(host: &Host) -> Option<Self> {
        if host.as_ip().is_some() {
            return None;
        }
        let text = host.as_str();
        let labels: Vec<&str> = text.split('.').collect();
        let take =
            if labels.len() >= 3 && labels_tail(&labels, 2).is_some_and(|s| is_multi_suffix(&s)) {
                3
            } else {
                2
            };
        let start = labels.len().saturating_sub(take);
        let domain = labels.get(start..)?.join(".");
        Some(Self(Arc::from(domain)))
    }

    /// The domain as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn labels_tail(labels: &[&str], n: usize) -> Option<String> {
    let start = labels.len().checked_sub(n)?;
    Some(labels.get(start..)?.join("."))
}

fn is_multi_suffix(suffix: &str) -> bool {
    MULTI_LABEL_SUFFIXES.contains(&suffix)
}

impl fmt::Display for Domain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Transport protocol exactly as the daemon names it (protocol.md 3.6).
/// The daemon only ever sends these ten values, so there is no `Other`
/// variant; unknown strings are rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[expect(missing_docs, reason = "variants are the protocol names")]
pub enum Protocol {
    Tcp,
    Udp,
    UdpLite,
    Sctp,
    Icmp,
    Tcp6,
    Udp6,
    UdpLite6,
    Sctp6,
    Icmp6,
}

impl Protocol {
    /// The daemon's string for this protocol.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
            Self::UdpLite => "udplite",
            Self::Sctp => "sctp",
            Self::Icmp => "icmp",
            Self::Tcp6 => "tcp6",
            Self::Udp6 => "udp6",
            Self::UdpLite6 => "udplite6",
            Self::Sctp6 => "sctp6",
            Self::Icmp6 => "icmp6",
        }
    }
}

impl FromStr for Protocol {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "tcp" => Self::Tcp,
            "udp" => Self::Udp,
            "udplite" => Self::UdpLite,
            "sctp" => Self::Sctp,
            "icmp" => Self::Icmp,
            "tcp6" => Self::Tcp6,
            "udp6" => Self::Udp6,
            "udplite6" => Self::UdpLite6,
            "sctp6" => Self::Sctp6,
            "icmp6" => Self::Icmp6,
            _ => return Err(invalid("protocol", "unknown protocol")),
        })
    }
}

impl fmt::Display for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Rule action, matching the daemon's `action` strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verdict {
    /// `allow`
    Allow,
    /// `deny` (silently drop)
    Deny,
    /// `reject` (drop and kill the socket)
    Reject,
}

impl Verdict {
    /// The daemon's string for this action.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
            Self::Reject => "reject",
        }
    }
}

impl FromStr for Verdict {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "allow" => Ok(Self::Allow),
            "deny" => Ok(Self::Deny),
            "reject" => Ok(Self::Reject),
            _ => Err(invalid("verdict", "expected allow, deny or reject")),
        }
    }
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Rule lifetime, matching protocol.md section 11.
///
/// `For` holds a Go-style duration in whole seconds. Parsing accepts compound
/// forms such as `2h30m`; fractions and `ms`/`us`/`ns` units are rejected.
/// Display is canonical: whole hours as `Nh`, else whole minutes `Nm`, else `Ns`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuleDuration {
    /// `once`: used for this packet only (`AskRule` replies only).
    Once,
    /// A time-limited rule, in seconds (`30s`, `5m`, `1h`, ...).
    For(NonZeroU32),
    /// `until restart`
    UntilRestart,
    /// `always`: persisted by the daemon.
    Always,
}

impl RuleDuration {
    /// The six durations opensnitch-ui offers besides once/restart/always.
    pub const UI_PRESETS: [u32; 6] = [30, 300, 900, 1800, 3600, 43_200];

    /// Build a time-limited duration; zero is rejected.
    ///
    /// # Errors
    /// Returns an error when `seconds` is zero.
    pub fn seconds(seconds: u32) -> Result<Self, DomainError> {
        NonZeroU32::new(seconds)
            .map(Self::For)
            .ok_or_else(|| invalid("duration", "must be greater than zero"))
    }
}

impl FromStr for RuleDuration {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "once" => return Ok(Self::Once),
            "until restart" => return Ok(Self::UntilRestart),
            "always" => return Ok(Self::Always),
            _ => {}
        }
        if s.is_empty() {
            return Err(invalid("duration", "empty"));
        }
        let mut total: u32 = 0;
        let mut rest = s;
        while !rest.is_empty() {
            let digits_end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            let (num, tail) = rest.split_at(digits_end);
            let n: u32 = num
                .parse()
                .map_err(|_| invalid("duration", "expected a whole number"))?;
            let mut chars = tail.chars();
            let factor: u32 = match chars.next() {
                Some('h') => 3600,
                Some('m') => 60,
                Some('s') => 1,
                _ => return Err(invalid("duration", "expected unit h, m or s")),
            };
            total = n
                .checked_mul(factor)
                .and_then(|v| total.checked_add(v))
                .ok_or_else(|| invalid("duration", "too large"))?;
            rest = chars.as_str();
        }
        Self::seconds(total)
    }
}

impl fmt::Display for RuleDuration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Once => f.write_str("once"),
            Self::UntilRestart => f.write_str("until restart"),
            Self::Always => f.write_str("always"),
            Self::For(secs) => {
                let s = secs.get();
                if s % 3600 == 0 {
                    write!(f, "{}h", s / 3600)
                } else if s % 60 == 0 {
                    write!(f, "{}m", s / 60)
                } else {
                    write!(f, "{s}s")
                }
            }
        }
    }
}

/// Maximum rule name length (opensnitch-ui caps at 128).
pub const RULE_NAME_MAX: usize = 128;

/// A file-name-safe rule name.
///
/// The daemon does not sanitise names, so: only `[A-Za-z0-9._-]`, non-empty, at most 128 chars, no
/// leading dot, no `..`. Spaces are rejected on parse; use
/// [`RuleName::sanitized_from`] to map free text.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RuleName(Box<str>);

impl RuleName {
    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Map arbitrary text to a valid name: disallowed characters (including
    /// spaces) become `-`, runs of `-` or `.` collapse, leading dots/dashes and
    /// trailing dashes are trimmed, the result is cut to 128 chars; empty
    /// input yields `rule`.
    #[must_use]
    pub fn sanitized_from(text: &str) -> Self {
        let mut out = String::with_capacity(text.len().min(RULE_NAME_MAX));
        for c in text.chars() {
            let c = if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            };
            let prev = out.chars().last();
            let skip = match c {
                '-' => prev == Some('-') || out.is_empty(),
                '.' => matches!(prev, Some('.')) || out.is_empty(),
                _ => false,
            };
            if !skip {
                out.push(c);
            }
        }
        out.truncate(RULE_NAME_MAX);
        let trimmed = out.trim_end_matches(['-', '.']);
        if trimmed.is_empty() {
            Self("rule".into())
        } else {
            Self(trimmed.into())
        }
    }
}

impl FromStr for RuleName {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.is_empty() {
            return Err(invalid("rule name", "empty"));
        }
        if s.len() > RULE_NAME_MAX {
            return Err(invalid("rule name", "longer than 128 characters"));
        }
        if !s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        {
            return Err(invalid("rule name", "only A-Z a-z 0-9 . _ - allowed"));
        }
        if s.starts_with('.') || s.contains("..") {
            return Err(invalid("rule name", "leading dot or '..'"));
        }
        Ok(Self(s.into()))
    }
}

impl TryFrom<&str> for RuleName {
    type Error = DomainError;

    fn try_from(s: &str) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl fmt::Display for RuleName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An IP network in CIDR notation, e.g. `142.250.80.0/24` or `2001:db8::/32`.
/// A bare address means a host route (/32 or /128).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Cidr {
    addr: IpAddr,
    prefix: u8,
}

impl Cidr {
    /// The address part as written.
    #[must_use]
    pub const fn addr(&self) -> IpAddr {
        self.addr
    }

    /// The prefix length.
    #[must_use]
    pub const fn prefix(&self) -> u8 {
        self.prefix
    }

    /// Whether `ip` lies inside this network. Address families never mix.
    #[must_use]
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(x)) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                u32::from(net) & mask == u32::from(x) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(x)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                u128::from(net) & mask == u128::from(x) & mask
            }
            _ => false,
        }
    }
}

impl FromStr for Cidr {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (addr_text, prefix_text) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let addr: IpAddr = addr_text
            .parse()
            .map_err(|_| invalid("network", "bad IP address"))?;
        let max: u8 = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix_text {
            None => max,
            Some(p) => p
                .parse::<u8>()
                .ok()
                .filter(|p| *p <= max)
                .ok_or_else(|| invalid("network", "bad prefix length"))?,
        };
        Ok(Self { addr, prefix })
    }
}

impl fmt::Display for Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn host_normalises_and_rejects() -> R {
        assert_eq!(
            "WWW.Example.COM.".parse::<Host>()?.as_str(),
            "www.example.com"
        );
        assert!("".parse::<Host>().is_err());
        assert!(".".parse::<Host>().is_err());
        assert!("a b.com".parse::<Host>().is_err());
        assert!("a\tb.com".parse::<Host>().is_err());
        assert!("a..com".parse::<Host>().is_err());
        assert!("93.184.216.34".parse::<Host>()?.as_ip().is_some());
        Ok(())
    }

    #[test]
    fn domain_heuristic() -> R {
        let d = |h: &str| -> Result<Option<String>, DomainError> {
            Ok(Domain::from_host(&h.parse()?).map(|d| d.as_str().to_owned()))
        };
        assert_eq!(d("www.api.example.com")?.as_deref(), Some("example.com"));
        assert_eq!(d("example.com")?.as_deref(), Some("example.com"));
        assert_eq!(d("localhost")?.as_deref(), Some("localhost"));
        assert_eq!(d("www.bbc.co.uk")?.as_deref(), Some("bbc.co.uk"));
        assert_eq!(d("bbc.co.uk")?.as_deref(), Some("bbc.co.uk"));
        assert_eq!(d("1.2.3.4")?, None);
        Ok(())
    }

    #[test]
    fn process_path_validation() -> R {
        assert!("/usr/bin/x".parse::<ProcessPath>().is_ok());
        assert!("usr/bin/x".parse::<ProcessPath>().is_err());
        assert!("/usr/\0bin".parse::<ProcessPath>().is_err());
        assert!(Pid(u32::MAX).is_unknown());
        assert!(Uid(u32::MAX).is_unknown());
        assert!("0".parse::<Port>()?.is_unspecified());
        assert!("70000".parse::<Port>().is_err());
        Ok(())
    }

    #[test]
    fn protocol_and_verdict_round_trip() -> R {
        for p in [
            Protocol::Tcp,
            Protocol::Udp,
            Protocol::UdpLite,
            Protocol::Sctp,
            Protocol::Icmp,
            Protocol::Tcp6,
            Protocol::Udp6,
            Protocol::UdpLite6,
            Protocol::Sctp6,
            Protocol::Icmp6,
        ] {
            assert_eq!(p.to_string().parse::<Protocol>()?, p);
        }
        for v in [Verdict::Allow, Verdict::Deny, Verdict::Reject] {
            assert_eq!(v.to_string().parse::<Verdict>()?, v);
        }
        assert!("drop".parse::<Verdict>().is_err());
        assert!("raw".parse::<Protocol>().is_err());
        Ok(())
    }

    #[test]
    fn duration_round_trip_full_table() -> R {
        for s in [
            "once",
            "until restart",
            "always",
            "30s",
            "5m",
            "15m",
            "30m",
            "1h",
            "12h",
            "90m",
            "45s",
        ] {
            let d: RuleDuration = s.parse()?;
            assert_eq!(d.to_string(), s);
        }
        for secs in RuleDuration::UI_PRESETS {
            let d = RuleDuration::seconds(secs)?;
            assert_eq!(d.to_string().parse::<RuleDuration>()?, d);
        }
        assert_eq!("2h30m".parse::<RuleDuration>()?.to_string(), "150m");
        for bad in ["", "0s", "5", "m", "1.5h", "5x", "99999999999h", "forever"] {
            assert!(bad.parse::<RuleDuration>().is_err(), "{bad}");
        }
        Ok(())
    }

    #[test]
    fn rule_name_validation() {
        assert!("allow-12h-simple-usr-bin-x".parse::<RuleName>().is_ok());
        assert!("a/b".parse::<RuleName>().is_err());
        assert!("a..b".parse::<RuleName>().is_err());
        assert!(".hidden".parse::<RuleName>().is_err());
        assert!("a b".parse::<RuleName>().is_err());
        assert!("".parse::<RuleName>().is_err());
        assert!("a".repeat(129).parse::<RuleName>().is_err());
        assert!("a".repeat(128).parse::<RuleName>().is_ok());
    }

    #[test]
    fn rule_name_sanitizing() {
        let n = RuleName::sanitized_from("Allow firefox \u{2192} example.com");
        assert_eq!(n.as_str(), "Allow-firefox-example.com");
        assert!(n.as_str().parse::<RuleName>().is_ok());
        for nasty in [
            "../../etc/passwd",
            "...",
            "",
            "   ",
            &"x".repeat(500),
            "/",
            ".a..b",
        ] {
            let n = RuleName::sanitized_from(nasty);
            assert!(n.as_str().parse::<RuleName>().is_ok(), "{nasty:?} -> {n}");
        }
    }

    #[test]
    fn cidr_containment() -> R {
        let net: Cidr = "142.250.80.0/24".parse()?;
        assert!(net.contains("142.250.80.255".parse()?));
        assert!(!net.contains("142.250.81.0".parse()?));
        assert!(!net.contains("::1".parse()?));
        let all: Cidr = "0.0.0.0/0".parse()?;
        assert!(all.contains("8.8.8.8".parse()?));
        let one: Cidr = "10.0.0.1".parse()?;
        assert_eq!(one.prefix(), 32);
        assert!(one.contains("10.0.0.1".parse()?));
        assert!(!one.contains("10.0.0.2".parse()?));
        let v6: Cidr = "2001:db8::/32".parse()?;
        assert!(v6.contains("2001:db8:ffff::1".parse()?));
        assert!(!v6.contains("2001:db9::1".parse()?));
        assert!(!v6.contains("10.0.0.1".parse()?));
        let all6: Cidr = "::/0".parse()?;
        assert!(all6.contains("fe80::1".parse()?));
        let host6: Cidr = "::1/128".parse()?;
        assert!(host6.contains("::1".parse()?));
        assert!(!host6.contains("::2".parse()?));
        for bad in ["1.2.3.4/33", "::/129", "x/8", "1.2.3.4/", "1.2.3.4/-1"] {
            assert!(bad.parse::<Cidr>().is_err(), "{bad}");
        }
        Ok(())
    }
}
