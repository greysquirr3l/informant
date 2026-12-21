//! Rules, operator trees, and the pure functions that build and evaluate them.
//!
//! Operators are valid by construction: private fields, checked constructors.
//! There is no way to build an empty/nil operator, which matters because the
//! daemon panics on nil operators in enable/disable messages (protocol.md).
//!
//! JSON (de)serialisation is deliberately left to the adapter: the accessors on
//! [`Operator`] expose exactly the daemon's `type/operand/data/sensitive/list`.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use regex::{Regex, RegexBuilder};

use super::connection::Connection;
use super::value::{Cidr, Domain, DomainError, Host, RuleDuration, RuleName, Verdict};

const fn invalid(kind: &'static str, reason: &'static str) -> DomainError {
    DomainError::Invalid { kind, reason }
}

/// What an operator inspects (protocol.md 7.2 / 11).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Operand {
    /// `true`: always matches.
    True,
    /// `process.path`
    ProcessPath,
    /// `process.command`
    ProcessCommand,
    /// `process.id`
    ProcessId,
    /// `process.parent.path`
    ProcessParentPath,
    /// `process.env.<NAME>`
    ProcessEnv(Box<str>),
    /// `process.hash.md5`
    ProcessHashMd5,
    /// `process.hash.sha1`
    ProcessHashSha1,
    /// `user.id`
    UserId,
    /// `user.name`
    UserName,
    /// `source.ip`
    SourceIp,
    /// `source.port`
    SourcePort,
    /// `source.network`
    SourceNetwork,
    /// `dest.ip`
    DestIp,
    /// `dest.host`
    DestHost,
    /// `dest.port`
    DestPort,
    /// `dest.network`
    DestNetwork,
    /// `protocol`
    Protocol,
    /// `iface.in`
    IfaceIn,
    /// `iface.out`
    IfaceOut,
    /// `lists.domains`
    ListsDomains,
    /// `lists.domains_regexp`
    ListsDomainsRegexp,
    /// `lists.ips`
    ListsIps,
    /// `lists.nets`
    ListsNets,
    /// `lists.hash.md5`
    ListsHashMd5,
    /// `list`: container operand of list operators.
    List,
}

impl Operand {
    /// The daemon's operand string.
    #[must_use]
    pub fn as_wire(&self) -> Cow<'static, str> {
        Cow::Borrowed(match self {
            Self::True => "true",
            Self::ProcessPath => "process.path",
            Self::ProcessCommand => "process.command",
            Self::ProcessId => "process.id",
            Self::ProcessParentPath => "process.parent.path",
            Self::ProcessEnv(name) => return Cow::Owned(format!("process.env.{name}")),
            Self::ProcessHashMd5 => "process.hash.md5",
            Self::ProcessHashSha1 => "process.hash.sha1",
            Self::UserId => "user.id",
            Self::UserName => "user.name",
            Self::SourceIp => "source.ip",
            Self::SourcePort => "source.port",
            Self::SourceNetwork => "source.network",
            Self::DestIp => "dest.ip",
            Self::DestHost => "dest.host",
            Self::DestPort => "dest.port",
            Self::DestNetwork => "dest.network",
            Self::Protocol => "protocol",
            Self::IfaceIn => "iface.in",
            Self::IfaceOut => "iface.out",
            Self::ListsDomains => "lists.domains",
            Self::ListsDomainsRegexp => "lists.domains_regexp",
            Self::ListsIps => "lists.ips",
            Self::ListsNets => "lists.nets",
            Self::ListsHashMd5 => "lists.hash.md5",
            Self::List => "list",
        })
    }

    /// Operands usable with `simple` and `regexp` operators.
    const fn is_leaf_value(&self) -> bool {
        !matches!(
            self,
            Self::List
                | Self::DestNetwork
                | Self::SourceNetwork
                | Self::ListsDomains
                | Self::ListsDomainsRegexp
                | Self::ListsIps
                | Self::ListsNets
                | Self::ListsHashMd5
        )
    }

    /// Operands usable with `lists` operators.
    const fn is_lists(&self) -> bool {
        matches!(
            self,
            Self::ListsDomains
                | Self::ListsDomainsRegexp
                | Self::ListsIps
                | Self::ListsNets
                | Self::ListsHashMd5
        )
    }
}

impl FromStr for Operand {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Some(name) = s.strip_prefix("process.env.") {
            return if name.is_empty() {
                Err(invalid("operand", "empty environment variable name"))
            } else {
                Ok(Self::ProcessEnv(name.into()))
            };
        }
        Ok(match s {
            "true" => Self::True,
            "process.path" => Self::ProcessPath,
            "process.command" => Self::ProcessCommand,
            "process.id" => Self::ProcessId,
            "process.parent.path" => Self::ProcessParentPath,
            "process.hash.md5" => Self::ProcessHashMd5,
            "process.hash.sha1" => Self::ProcessHashSha1,
            "user.id" => Self::UserId,
            "user.name" => Self::UserName,
            "source.ip" => Self::SourceIp,
            "source.port" => Self::SourcePort,
            "source.network" => Self::SourceNetwork,
            "dest.ip" => Self::DestIp,
            "dest.host" => Self::DestHost,
            "dest.port" => Self::DestPort,
            "dest.network" => Self::DestNetwork,
            "protocol" => Self::Protocol,
            "iface.in" => Self::IfaceIn,
            "iface.out" => Self::IfaceOut,
            "lists.domains" => Self::ListsDomains,
            "lists.domains_regexp" => Self::ListsDomainsRegexp,
            "lists.ips" => Self::ListsIps,
            "lists.nets" => Self::ListsNets,
            "lists.hash.md5" => Self::ListsHashMd5,
            "list" => Self::List,
            _ => return Err(invalid("operand", "unknown operand")),
        })
    }
}

impl fmt::Display for Operand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_wire())
    }
}

/// Operator type (`range` and `complex` from newer/future daemons are not modelled).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperatorType {
    /// Literal comparison.
    Simple,
    /// AND of sub-operators.
    List,
    /// Regular expression, unanchored.
    Regexp,
    /// CIDR membership of `dest.network`.
    Network,
    /// File-backed lists (evaluated by the daemon only).
    Lists,
}

impl OperatorType {
    /// The daemon's type string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Simple => "simple",
            Self::List => "list",
            Self::Regexp => "regexp",
            Self::Network => "network",
            Self::Lists => "lists",
        }
    }
}

impl FromStr for OperatorType {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "simple" => Ok(Self::Simple),
            "list" => Ok(Self::List),
            "regexp" => Ok(Self::Regexp),
            "network" => Ok(Self::Network),
            "lists" => Ok(Self::Lists),
            _ => Err(invalid("operator type", "unknown operator type")),
        }
    }
}

impl fmt::Display for OperatorType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A regex compiled once at operator construction. Equality is decided by the
/// operator's `data` and `sensitive` fields, so this always compares equal.
#[derive(Debug, Clone)]
struct Compiled(Arc<Regex>);

impl PartialEq for Compiled {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Compiled {}

/// A validated operator node. See the module docs for the invariants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operator {
    kind: OperatorType,
    operand: Operand,
    data: Box<str>,
    sensitive: bool,
    children: Vec<Self>,
    regex: Option<Compiled>,
    cidr: Option<Cidr>,
}

impl Operator {
    const fn leaf(kind: OperatorType, operand: Operand, data: Box<str>, sensitive: bool) -> Self {
        Self {
            kind,
            operand,
            data,
            sensitive,
            children: Vec::new(),
            regex: None,
            cidr: None,
        }
    }

    /// Literal comparison. `data` may only be empty for [`Operand::True`].
    ///
    /// # Errors
    /// Fails for operands that are not plain values or for empty data.
    pub fn simple(operand: Operand, data: &str, sensitive: bool) -> Result<Self, DomainError> {
        if !operand.is_leaf_value() {
            return Err(invalid(
                "operator",
                "operand not valid for a simple operator",
            ));
        }
        if data.is_empty() && operand != Operand::True {
            return Err(invalid("operator", "simple operator needs data"));
        }
        Ok(Self::leaf(
            OperatorType::Simple,
            operand,
            data.into(),
            sensitive,
        ))
    }

    /// Regular-expression operator, compiled once here.
    ///
    /// Unless `sensitive`, matching is case-insensitive (the daemon lowercases
    /// pattern and input). The `regex` crate is close to but not identical to Go RE2.
    ///
    /// # Errors
    /// Fails for non-value operands, empty patterns or patterns that do not compile.
    pub fn regexp(operand: Operand, pattern: &str, sensitive: bool) -> Result<Self, DomainError> {
        if !operand.is_leaf_value() {
            return Err(invalid(
                "operator",
                "operand not valid for a regexp operator",
            ));
        }
        if pattern.is_empty() {
            return Err(invalid("operator", "regexp operator needs a pattern"));
        }
        let regex = RegexBuilder::new(pattern)
            .case_insensitive(!sensitive)
            .build()
            .map_err(|e| DomainError::InvalidRegex {
                pattern: pattern.to_owned(),
                message: e.to_string(),
            })?;
        let mut op = Self::leaf(OperatorType::Regexp, operand, pattern.into(), sensitive);
        op.regex = Some(Compiled(Arc::new(regex)));
        Ok(op)
    }

    /// Network operator on `dest.network` (the only operand the daemon accepts).
    ///
    /// # Errors
    /// Fails when `cidr` is not a valid address or CIDR.
    pub fn network(cidr: &str) -> Result<Self, DomainError> {
        let parsed: Cidr = cidr.parse()?;
        let mut op = Self::leaf(
            OperatorType::Network,
            Operand::DestNetwork,
            cidr.into(),
            false,
        );
        op.cidr = Some(parsed);
        Ok(op)
    }

    /// File-backed list operator; `dir` is a directory on the daemon host.
    ///
    /// # Errors
    /// Fails for non-`lists.*` operands or an empty directory.
    pub fn lists(operand: Operand, dir: &str, sensitive: bool) -> Result<Self, DomainError> {
        if !operand.is_lists() {
            return Err(invalid(
                "operator",
                "operand not valid for a lists operator",
            ));
        }
        if dir.is_empty() {
            return Err(invalid("operator", "lists operator needs a directory"));
        }
        Ok(Self::leaf(
            OperatorType::Lists,
            operand,
            dir.into(),
            sensitive,
        ))
    }

    /// AND of one or more sub-operators.
    ///
    /// # Errors
    /// Fails when `children` is empty.
    pub fn list(children: Vec<Self>) -> Result<Self, DomainError> {
        if children.is_empty() {
            return Err(invalid("operator", "list operator needs sub-operators"));
        }
        let mut op = Self::leaf(OperatorType::List, Operand::List, "".into(), false);
        op.children = children;
        Ok(op)
    }

    /// Operator type.
    #[must_use]
    pub const fn kind(&self) -> OperatorType {
        self.kind
    }

    /// Operand.
    #[must_use]
    pub const fn operand(&self) -> &Operand {
        &self.operand
    }

    /// `data` field (pattern, literal, CIDR text or list directory; empty for lists).
    #[must_use]
    pub fn data(&self) -> &str {
        &self.data
    }

    /// Case-sensitivity flag.
    #[must_use]
    pub const fn sensitive(&self) -> bool {
        self.sensitive
    }

    /// Sub-operators (non-empty only for [`OperatorType::List`]).
    #[must_use]
    pub fn children(&self) -> &[Self] {
        &self.children
    }

    /// Evaluate against a connection. `lists.*` and `iface.*`/`user.name`
    /// need data the domain does not have and evaluate to `false`.
    #[must_use]
    pub fn matches(&self, conn: &Connection) -> bool {
        match self.kind {
            OperatorType::List => self.children.iter().all(|c| c.matches(conn)),
            OperatorType::Lists => false,
            OperatorType::Network => self.cidr.is_some_and(|net| net.contains(conn.dst_ip)),
            OperatorType::Simple | OperatorType::Regexp => self.matches_leaf(conn),
        }
    }

    fn matches_leaf(&self, conn: &Connection) -> bool {
        let candidates = match &self.operand {
            Operand::True => return true,
            Operand::ProcessHashMd5 => return hash_matches(conn, "md5", &self.data),
            Operand::ProcessHashSha1 => return hash_matches(conn, "sha1", &self.data),
            Operand::UserName | Operand::IfaceIn | Operand::IfaceOut => return false,
            other => candidate_values(other, conn),
        };
        candidates.iter().any(|v| self.text_matches(v))
    }

    fn text_matches(&self, value: &str) -> bool {
        match (&self.regex, self.kind) {
            (Some(re), OperatorType::Regexp) => re.0.is_match(value),
            _ if self.sensitive => value == &*self.data,
            _ => value.eq_ignore_ascii_case(&self.data),
        }
    }
}

/// Vacuous truth when the connection carries no checksum (daemon behaviour).
fn hash_matches(conn: &Connection, algo: &str, wanted: &str) -> bool {
    conn.detail
        .as_ref()
        .and_then(|d| d.checksum(algo))
        .is_none_or(|have| have.eq_ignore_ascii_case(wanted))
}

fn candidate_values<'a>(operand: &Operand, conn: &'a Connection) -> Vec<Cow<'a, str>> {
    let one = |s: Cow<'a, str>| vec![s];
    match operand {
        Operand::ProcessPath => one(Cow::Borrowed(
            conn.process_path.as_ref().map_or("", |p| p.as_str()),
        )),
        Operand::ProcessCommand => one(Cow::Owned(conn.command_line().unwrap_or_default())),
        Operand::ProcessId => one(Cow::Owned(conn.pid.to_string())),
        Operand::ProcessParentPath => conn.detail.as_ref().map_or_else(Vec::new, |d| {
            d.tree
                .iter()
                .map(|(p, _)| Cow::Borrowed(p.as_str()))
                .collect()
        }),
        Operand::ProcessEnv(name) => one(Cow::Borrowed(
            conn.detail
                .as_ref()
                .and_then(|d| d.env_value(name))
                .unwrap_or(""),
        )),
        Operand::UserId => one(Cow::Owned(conn.uid.to_string())),
        Operand::SourceIp => one(Cow::Owned(conn.src_ip.to_string())),
        Operand::SourcePort => one(Cow::Owned(conn.src_port.to_string())),
        Operand::DestIp => one(Cow::Owned(conn.dst_ip.to_string())),
        Operand::DestHost => one(Cow::Borrowed(
            conn.dst_host.as_ref().map_or("", Host::as_str),
        )),
        Operand::DestPort => one(Cow::Owned(conn.dst_port.to_string())),
        Operand::Protocol => one(Cow::Borrowed(conn.protocol.as_str())),
        _ => Vec::new(),
    }
}

/// A complete rule. `created` is unix seconds supplied by the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// File-name-safe rule name.
    pub name: RuleName,
    /// Free-text description.
    pub description: String,
    /// Disabled rules are never evaluated.
    pub enabled: bool,
    /// A matching precedence rule wins immediately.
    pub precedence: bool,
    /// Suppress logging of matches.
    pub nolog: bool,
    /// Action.
    pub verdict: Verdict,
    /// Lifetime.
    pub duration: RuleDuration,
    /// Condition; always valid, never empty.
    pub operator: Operator,
    /// Creation time, unix seconds.
    pub created: i64,
}

/// Which parts of a connection a prompt-built rule pins down (protocol.md 9.1/9.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuleScope {
    /// This executable talking to this destination host (or IP if unresolved).
    ProcessAndHost,
    /// This executable talking to any subdomain of the destination's domain.
    ProcessAndDomain,
    /// This executable talking to this destination port.
    ProcessAndPort,
    /// This executable, any destination.
    ProcessAny,
    /// Any process talking to this destination host (or IP if unresolved).
    HostAnyProcess,
}

/// Lower-case; every run of non-alphanumerics becomes one `-`; trimmed.
fn slugify(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

/// Regex-escape each label like opensnitch-ui: dots become `\.`, `-` stays.
fn escape_domain(domain: &str) -> String {
    let mut out = String::with_capacity(domain.len() + 4);
    for c in domain.chars() {
        match c {
            '.' => out.push_str("\\."),
            '-' => out.push('-'),
            other => out.push_str(&regex::escape(other.encode_utf8(&mut [0; 4]))),
        }
    }
    out
}

fn host_operator(conn: &Connection) -> Result<Operator, DomainError> {
    conn.dst_host.as_ref().map_or_else(
        || Operator::simple(Operand::DestIp, &conn.dst_ip.to_string(), false),
        |h| Operator::simple(Operand::DestHost, h.as_str(), false),
    )
}

/// Build the rule opensnitch-ui would create for `scope` (protocol.md 9.1-9.3).
///
/// Shapes: single-scope rules are `simple`; combined scopes are a `list` whose
/// extra sub-operator comes first and the process operator last (9.2).
/// The name follows `<action>-<duration>-<simple|list>-<slugified data...>`,
/// capped at 128 characters and passed through [`RuleName::sanitized_from`].
/// `description` is empty, `enabled` true, `precedence`/`nolog` false.
/// (Deviation: list names also append the process path so that rules for
/// different programs do not share a name.) Time is a parameter; nothing is read.
///
/// # Errors
/// Fails with [`DomainError::Missing`] when the scope needs a process path or
/// host the connection lacks, or when the host has no derivable domain.
pub fn build_rule(
    conn: &Connection,
    scope: RuleScope,
    verdict: Verdict,
    duration: RuleDuration,
    now: i64,
) -> Result<Rule, DomainError> {
    let process = || -> Result<Operator, DomainError> {
        let path = conn
            .process_path
            .as_ref()
            .ok_or(DomainError::Missing("process path"))?;
        Operator::simple(Operand::ProcessPath, path.as_str(), false)
    };
    let (operator, extras): (Operator, Vec<String>) = match scope {
        RuleScope::ProcessAny => {
            let p = process()?;
            let d = p.data().to_owned();
            (p, vec![d])
        }
        RuleScope::HostAnyProcess => {
            let h = host_operator(conn)?;
            let d = h.data().to_owned();
            (h, vec![d])
        }
        RuleScope::ProcessAndHost => {
            let h = host_operator(conn)?;
            let p = process()?;
            let extras = vec![h.data().to_owned(), p.data().to_owned()];
            (Operator::list(vec![h, p])?, extras)
        }
        RuleScope::ProcessAndDomain => {
            let host = conn
                .dst_host
                .as_ref()
                .ok_or(DomainError::Missing("destination host"))?;
            let domain =
                Domain::from_host(host).ok_or(DomainError::Missing("registrable domain"))?;
            let pattern = format!("^(|.*\\.){}$", escape_domain(domain.as_str()));
            let d = Operator::regexp(Operand::DestHost, &pattern, false)?;
            let p = process()?;
            let extras = vec![d.data().to_owned(), p.data().to_owned()];
            (Operator::list(vec![d, p])?, extras)
        }
        RuleScope::ProcessAndPort => {
            let d = Operator::simple(Operand::DestPort, &conn.dst_port.to_string(), false)?;
            let p = process()?;
            let extras = vec![d.data().to_owned(), p.data().to_owned()];
            (Operator::list(vec![d, p])?, extras)
        }
    };
    let kind = if operator.kind() == OperatorType::List {
        "list"
    } else {
        "simple"
    };
    let mut name = format!("{}-{kind}", slugify(&format!("{verdict} {duration}")));
    for extra in &extras {
        name = slugify(&format!("{name} {extra}"));
    }
    let name = RuleName::sanitized_from(
        &name
            .chars()
            .take(super::value::RULE_NAME_MAX)
            .collect::<String>(),
    );
    Ok(Rule {
        name,
        description: String::new(),
        enabled: true,
        precedence: false,
        nolog: false,
        verdict,
        duration,
        operator,
        created: now,
    })
}

/// Whether `rule` applies to `conn`: enabled and its operator tree matches.
/// Pure; see [`Operator::matches`] for operands that cannot be evaluated here.
#[must_use]
pub fn rule_matches(rule: &Rule, conn: &Connection) -> bool {
    rule.enabled && rule.operator.matches(conn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::connection::ProcessDetail;
    use crate::domain::value::{Pid, Port, Protocol, Uid};
    use serde_json::{Value, json};

    type R = Result<(), Box<dyn std::error::Error>>;

    fn conn() -> Result<Connection, Box<dyn std::error::Error>> {
        Ok(Connection {
            protocol: Protocol::Tcp,
            src_ip: "192.168.1.10".parse()?,
            src_port: Port(51234),
            dst_ip: "93.184.216.34".parse()?,
            dst_host: Some("www.example.com".parse()?),
            dst_port: Port(443),
            uid: Uid(1000),
            pid: Pid(4242),
            process_path: Some("/usr/bin/firefox".parse()?),
            detail: Some(Box::new(ProcessDetail {
                args: vec!["firefox".into(), "--new-window".into()],
                env: Some(vec![("HOME".into(), "/home/u".into())]),
                tree: vec![("/usr/bin/bash".parse()?, Pid(100))],
                ..ProcessDetail::default()
            })),
        })
    }

    fn operator_json(op: &Operator) -> Value {
        json!({
            "type": op.kind().as_str(),
            "operand": op.operand().as_wire(),
            "sensitive": op.sensitive(),
            "data": op.data(),
            "list": op.children().iter().map(operator_json).collect::<Vec<_>>(),
        })
    }

    fn rule_json(r: &Rule) -> Value {
        json!({
            "created": r.created,
            "name": r.name.as_str(),
            "description": r.description,
            "action": r.verdict.as_str(),
            "duration": r.duration.to_string(),
            "operator": operator_json(&r.operator),
            "enabled": r.enabled,
            "precedence": r.precedence,
            "nolog": r.nolog,
        })
    }

    fn check(scope: RuleScope, fixture: &str) -> R {
        let rule = build_rule(
            &conn()?,
            scope,
            Verdict::Allow,
            RuleDuration::seconds(43_200)?,
            1_700_000_000,
        )?;
        let expected: Value = serde_json::from_str(fixture)?;
        assert_eq!(rule_json(&rule), expected);
        Ok(())
    }

    #[test]
    fn fixture_process_and_host() -> R {
        check(
            RuleScope::ProcessAndHost,
            include_str!("../../tests/fixtures/rules/process_and_host.json"),
        )
    }

    #[test]
    fn fixture_process_and_domain() -> R {
        check(
            RuleScope::ProcessAndDomain,
            include_str!("../../tests/fixtures/rules/process_and_domain.json"),
        )
    }

    #[test]
    fn fixture_process_and_port() -> R {
        check(
            RuleScope::ProcessAndPort,
            include_str!("../../tests/fixtures/rules/process_and_port.json"),
        )
    }

    #[test]
    fn fixture_process_any() -> R {
        check(
            RuleScope::ProcessAny,
            include_str!("../../tests/fixtures/rules/process_any.json"),
        )
    }

    #[test]
    fn fixture_host_any_process() -> R {
        check(
            RuleScope::HostAnyProcess,
            include_str!("../../tests/fixtures/rules/host_any_process.json"),
        )
    }

    #[test]
    fn built_rules_match_their_own_connection() -> R {
        let c = conn()?;
        for scope in [
            RuleScope::ProcessAndHost,
            RuleScope::ProcessAndDomain,
            RuleScope::ProcessAndPort,
            RuleScope::ProcessAny,
            RuleScope::HostAnyProcess,
        ] {
            let r = build_rule(&c, scope, Verdict::Deny, RuleDuration::Always, 0)?;
            assert!(rule_matches(&r, &c), "{scope:?}");
        }
        Ok(())
    }

    #[test]
    fn domain_scope_matches_subdomains_only() -> R {
        let c = conn()?;
        let r = build_rule(
            &c,
            RuleScope::ProcessAndDomain,
            Verdict::Allow,
            RuleDuration::Once,
            0,
        )?;
        let mut other = c;
        other.dst_host = Some("api.example.com".parse()?);
        assert!(rule_matches(&r, &other));
        other.dst_host = Some("example.com".parse()?);
        assert!(rule_matches(&r, &other));
        other.dst_host = Some("badexample.com".parse()?);
        assert!(!rule_matches(&r, &other));
        Ok(())
    }

    #[test]
    fn missing_data_is_an_error() -> R {
        let mut c = conn()?;
        c.process_path = None;
        assert!(
            build_rule(
                &c,
                RuleScope::ProcessAny,
                Verdict::Allow,
                RuleDuration::Once,
                0
            )
            .is_err()
        );
        let mut c = conn()?;
        c.dst_host = None;
        assert!(
            build_rule(
                &c,
                RuleScope::ProcessAndDomain,
                Verdict::Allow,
                RuleDuration::Once,
                0
            )
            .is_err()
        );
        let r = build_rule(
            &c,
            RuleScope::HostAnyProcess,
            Verdict::Allow,
            RuleDuration::Once,
            0,
        )?;
        assert_eq!(r.operator.operand(), &Operand::DestIp);
        Ok(())
    }

    #[test]
    fn empty_operators_are_impossible() {
        assert!(Operator::list(Vec::new()).is_err());
        assert!(Operator::simple(Operand::ProcessPath, "", false).is_err());
        assert!(Operator::simple(Operand::List, "x", false).is_err());
        assert!(Operator::simple(Operand::DestNetwork, "1.2.3.4/8", false).is_err());
        assert!(Operator::regexp(Operand::DestHost, "", false).is_err());
        assert!(Operator::regexp(Operand::DestHost, "(", false).is_err());
        assert!(Operator::network("").is_err());
        assert!(Operator::lists(Operand::DestHost, "/x", false).is_err());
        assert!(Operator::lists(Operand::ListsIps, "", false).is_err());
        assert!(Operator::simple(Operand::True, "", false).is_ok());
    }

    #[test]
    fn operand_wire_names_round_trip() -> R {
        for s in [
            "true",
            "process.path",
            "process.command",
            "process.id",
            "process.parent.path",
            "process.env.HOME",
            "process.hash.md5",
            "process.hash.sha1",
            "user.id",
            "user.name",
            "source.ip",
            "source.port",
            "source.network",
            "dest.ip",
            "dest.host",
            "dest.port",
            "dest.network",
            "protocol",
            "iface.in",
            "iface.out",
            "lists.domains",
            "lists.domains_regexp",
            "lists.ips",
            "lists.nets",
            "lists.hash.md5",
            "list",
        ] {
            assert_eq!(s.parse::<Operand>()?.to_string(), s);
        }
        assert!("process.env.".parse::<Operand>().is_err());
        assert!("bogus".parse::<Operand>().is_err());
        for t in ["simple", "list", "regexp", "network", "lists"] {
            assert_eq!(t.parse::<OperatorType>()?.to_string(), t);
        }
        Ok(())
    }

    #[test]
    fn list_operator_requires_all() -> R {
        let c = conn()?;
        let both = Operator::list(vec![
            Operator::simple(Operand::ProcessPath, "/usr/bin/firefox", false)?,
            Operator::simple(Operand::DestHost, "WWW.example.com", false)?,
        ])?;
        assert!(both.matches(&c));
        let one_wrong = Operator::list(vec![
            Operator::simple(Operand::ProcessPath, "/usr/bin/firefox", false)?,
            Operator::simple(Operand::DestHost, "other.com", false)?,
        ])?;
        assert!(!one_wrong.matches(&c));
        Ok(())
    }

    #[test]
    fn sensitivity_and_regex_semantics() -> R {
        let c = conn()?;
        assert!(Operator::simple(Operand::ProcessPath, "/USR/bin/firefox", false)?.matches(&c));
        assert!(!Operator::simple(Operand::ProcessPath, "/USR/bin/firefox", true)?.matches(&c));
        // unanchored, case-insensitive by default
        assert!(Operator::regexp(Operand::DestHost, "EXAMPLE", false)?.matches(&c));
        assert!(!Operator::regexp(Operand::DestHost, "EXAMPLE", true)?.matches(&c));
        assert!(Operator::regexp(Operand::DestIp, r"^93\.184\.", false)?.matches(&c));
        Ok(())
    }

    #[test]
    fn other_operands() -> R {
        let c = conn()?;
        let t = |op, data: &str| -> Result<bool, DomainError> {
            Ok(Operator::simple(op, data, false)?.matches(&c))
        };
        assert!(t(Operand::DestPort, "443")?);
        assert!(t(Operand::SourcePort, "51234")?);
        assert!(t(Operand::Protocol, "tcp")?);
        assert!(t(Operand::UserId, "1000")?);
        assert!(t(Operand::ProcessId, "4242")?);
        assert!(t(Operand::ProcessCommand, "firefox --new-window")?);
        assert!(t(Operand::ProcessParentPath, "/usr/bin/bash")?);
        assert!(t(Operand::ProcessEnv("HOME".into()), "/home/u")?);
        assert!(!t(Operand::ProcessEnv("NOPE".into()), "x")?);
        // no checksum on the connection: vacuously true like the daemon
        assert!(t(Operand::ProcessHashMd5, "abc")?);
        // unsupported without I/O or extra data
        assert!(!t(Operand::UserName, "bob")?);
        assert!(!t(Operand::IfaceIn, "eth0")?);
        assert!(!Operator::lists(Operand::ListsDomains, "/tmp/x", false)?.matches(&c));
        Ok(())
    }

    #[test]
    fn network_operator_membership() -> R {
        let c = conn()?;
        assert!(Operator::network("93.184.216.0/24")?.matches(&c));
        assert!(!Operator::network("93.184.217.0/24")?.matches(&c));
        assert!(!Operator::network("2001:db8::/32")?.matches(&c));
        let mut v6 = c;
        v6.dst_ip = "2001:db8::1".parse()?;
        assert!(Operator::network("2001:db8::/32")?.matches(&v6));
        Ok(())
    }

    #[test]
    fn disabled_rules_never_match() -> R {
        let c = conn()?;
        let mut r = build_rule(
            &c,
            RuleScope::ProcessAny,
            Verdict::Allow,
            RuleDuration::Always,
            0,
        )?;
        r.enabled = false;
        assert!(!rule_matches(&r, &c));
        Ok(())
    }

    #[test]
    fn names_are_capped_and_valid() -> R {
        let mut c = conn()?;
        c.process_path = Some(format!("/{}", "a/".repeat(200)).parse()?);
        let r = build_rule(
            &c,
            RuleScope::ProcessAny,
            Verdict::Reject,
            RuleDuration::UntilRestart,
            0,
        )?;
        assert!(r.name.as_str().len() <= 128);
        assert!(r.name.as_str().starts_with("reject-until-restart-simple-"));
        Ok(())
    }

    #[test]
    fn rule_equality_compares_patterns() -> R {
        let a = Operator::regexp(Operand::DestHost, "a", false)?;
        let b = Operator::regexp(Operand::DestHost, "b", false)?;
        assert_eq!(a, a.clone());
        assert_ne!(a, b);
        Ok(())
    }
}
