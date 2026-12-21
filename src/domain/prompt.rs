//! Pending connection prompts and their view model.
//!
//! Covers coalescing, deadlines, modes and the view shared by every UI
//! surface. Pure domain code: no traits, no I/O, no clock (time is always a
//! `now_nanos` parameter), no randomness.
//!
//! The daemon calls `AskRule` with a hard-coded 120 s deadline and keeps the
//! packet held while it waits, and only one `AskRule` is in flight at a time.
//! Coalescing is therefore a UI-side nicety, and user-facing timeouts are much
//! shorter than the daemon's. The effective deadline is always clamped to
//! `daemon deadline - safety margin`.
//!
//! All user-visible strings are produced here, once, in [`PromptView`]. UI
//! surfaces (notification, prompt window) must display them verbatim and never
//! re-format.

use std::net::IpAddr;

use crate::domain::connection::Connection;
use crate::domain::rule::RuleScope;
use crate::domain::value::{Domain, Host, Port, ProcessPath, Protocol, RuleDuration, Verdict};

/// The daemon's hard-coded `AskRule` deadline: 120 s.
pub const DAEMON_DEADLINE_NANOS: i64 = 120 * NANOS_PER_SEC;
/// Safety margin kept between our deadline and the daemon's: 10 s.
pub const SAFETY_MARGIN_NANOS: i64 = 10 * NANOS_PER_SEC;

const NANOS_PER_SEC: i64 = 1_000_000_000;
const SECS_PER_DAY: i64 = 86_400;

/// Opaque prompt identifier, allocated from an internal counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PromptId(pub u64);

/// What makes two connection requests "the same" prompt: process, destination
/// host (or IP when unresolved), destination port and protocol.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CoalesceKey {
    /// Executable path, if the daemon knew it.
    pub process: Option<ProcessPath>,
    /// Destination host name, or the IP literal when no host is known.
    pub destination: String,
    /// Destination port.
    pub port: Port,
    /// Transport protocol.
    pub protocol: Protocol,
}

impl CoalesceKey {
    /// Build the key for a connection.
    #[must_use]
    pub fn from_connection(conn: &Connection) -> Self {
        Self {
            process: conn.process_path.clone(),
            destination: destination_host(conn),
            port: conn.dst_port,
            protocol: conn.protocol,
        }
    }
}

/// A verdict together with how long it lasts and what it covers.
///
/// A "default" auto-answer is the configured default verdict with
/// [`RuleDuration::Once`] and [`RuleScope::ProcessAndHost`] (built by
/// [`Decision::once`]); it never creates a persistent rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    /// Allow, deny or reject.
    pub verdict: Verdict,
    /// How long the decision lasts.
    pub duration: RuleDuration,
    /// What the decision covers.
    pub scope: RuleScope,
}

impl Decision {
    /// One-shot decision for this process and host: used for defaults,
    /// silent modes and the deny-all mode.
    #[must_use]
    pub const fn once(verdict: Verdict) -> Self {
        Self {
            verdict,
            duration: RuleDuration::Once,
            scope: RuleScope::ProcessAndHost,
        }
    }
}

/// Who resolved a prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnsweredBy {
    /// The user clicked a button.
    User,
    /// A silent mode answered without showing a prompt.
    Silent,
    /// A default answer was applied by the caller.
    Default,
}

/// Lifecycle of a prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptState {
    /// Waiting for the user.
    Open,
    /// Resolved by an explicit answer.
    Answered {
        /// Who answered.
        by: AnsweredBy,
        /// The answer.
        decision: Decision,
    },
    /// The deadline passed and the default was applied.
    AutoAnswered {
        /// The default decision applied.
        decision: Decision,
        /// When it was applied.
        at_nanos: i64,
    },
}

/// One prompt, standing for one or more identical connection requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPrompt {
    /// Identifier.
    pub id: PromptId,
    /// The first connection seen for this prompt.
    pub connection: Connection,
    /// Coalescing key.
    pub key: CoalesceKey,
    /// When the first request arrived.
    pub first_seen_nanos: i64,
    /// When the latest coalesced request arrived.
    pub last_seen_nanos: i64,
    /// Number of coalesced requests (at least 1).
    pub count: u32,
    /// When the prompt auto-answers. Fixed at creation; never extended.
    pub deadline_nanos: i64,
    /// Current state.
    pub state: PromptState,
    /// When the prompt was resolved (`None` while open). Drives retention.
    pub resolved_nanos: Option<i64>,
}

/// Capacity and timing limits of a [`PromptQueue`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptLimits {
    /// Maximum simultaneously open prompts; further distinct connections are
    /// [`Submit::Rejected`].
    pub max_open: usize,
    /// Maximum answered/auto-answered prompts kept for display.
    pub max_retained_answered: usize,
    /// How long resolved prompts are kept.
    pub retention_nanos: i64,
    /// How long the user gets to answer (clamped, see [`PromptQueue::new`]).
    pub user_timeout_nanos: i64,
}

impl Default for PromptLimits {
    fn default() -> Self {
        Self {
            max_open: 32,
            max_retained_answered: 500,
            retention_nanos: 24 * 3600 * NANOS_PER_SEC,
            user_timeout_nanos: 30 * NANOS_PER_SEC,
        }
    }
}

/// Result of [`PromptQueue::submit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Submit {
    /// A new prompt was opened.
    NewPrompt(PromptId),
    /// Merged into an already open prompt.
    Coalesced {
        /// The existing prompt.
        id: PromptId,
        /// Its new request count.
        count: u32,
    },
    /// The open cap is full: nothing was stored. The caller must apply its
    /// default decision to this connection immediately.
    Rejected,
}

/// Result of [`PromptQueue::answer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerOutcome {
    /// The prompt was open and is now answered (this resolves the whole group).
    Applied,
    /// Already resolved; the existing decision is returned and nothing changed.
    AlreadyAnswered(Decision),
    /// No such prompt (never existed, or evicted).
    NotFound,
}

/// A prompt auto-answered by [`PromptQueue::tick`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expired {
    /// The prompt.
    pub id: PromptId,
    /// The default decision applied.
    pub decision: Decision,
}

/// Bounded queue of prompts. Pure state machine: callers inject `now_nanos`.
#[derive(Debug, Clone)]
pub struct PromptQueue {
    /// Limits in force.
    limits: PromptLimits,
    /// Effective answer timeout after clamping.
    effective_timeout_nanos: i64,
    /// Open and resolved prompts in creation order. Open entries are removed
    /// only by resolution (`answer`/`tick`) and are capped by `max_open`;
    /// resolved entries are removed by `tick`/`answer` eviction once older than
    /// `retention_nanos` or beyond `max_retained_answered` (oldest first).
    prompts: Vec<PendingPrompt>,
    /// Next id to allocate; only ever increases.
    next_id: u64,
}

impl PromptQueue {
    /// Create a queue. The effective answer timeout is
    /// `min(user_timeout, daemon_deadline - safety_margin)` (110 s).
    #[must_use]
    pub fn new(limits: PromptLimits) -> Self {
        let ceiling = DAEMON_DEADLINE_NANOS - SAFETY_MARGIN_NANOS;
        Self {
            effective_timeout_nanos: limits.user_timeout_nanos.min(ceiling),
            limits,
            prompts: Vec::new(),
            next_id: 1,
        }
    }

    /// The clamped answer timeout in nanoseconds.
    #[must_use]
    pub const fn effective_timeout_nanos(&self) -> i64 {
        self.effective_timeout_nanos
    }

    /// Replace the limits in force. The user timeout is re-clamped against the
    /// daemon deadline, and resolved prompts beyond the new retention or count
    /// caps are evicted now; open prompts keep their existing deadlines.
    pub fn set_limits(&mut self, limits: PromptLimits, now_nanos: i64) {
        let ceiling = DAEMON_DEADLINE_NANOS - SAFETY_MARGIN_NANOS;
        self.effective_timeout_nanos = limits.user_timeout_nanos.min(ceiling);
        self.limits = limits;
        self.evict(now_nanos);
    }

    /// Register a connection needing a decision. Identical requests (same
    /// [`CoalesceKey`]) while a prompt is open are merged and do not extend
    /// the deadline.
    pub fn submit(&mut self, conn: Connection, now_nanos: i64) -> Submit {
        let key = CoalesceKey::from_connection(&conn);
        if let Some(p) = self
            .prompts
            .iter_mut()
            .find(|p| p.state == PromptState::Open && p.key == key)
        {
            p.count = p.count.saturating_add(1);
            p.last_seen_nanos = now_nanos;
            return Submit::Coalesced {
                id: p.id,
                count: p.count,
            };
        }
        if self.pending_count() >= self.limits.max_open {
            return Submit::Rejected;
        }
        let id = PromptId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        self.prompts.push(PendingPrompt {
            id,
            connection: conn,
            key,
            first_seen_nanos: now_nanos,
            last_seen_nanos: now_nanos,
            count: 1,
            deadline_nanos: now_nanos.saturating_add(self.effective_timeout_nanos),
            state: PromptState::Open,
            resolved_nanos: None,
        });
        Submit::NewPrompt(id)
    }

    /// Resolve a prompt. Idempotent: an already resolved prompt is untouched.
    pub fn answer(
        &mut self,
        id: PromptId,
        decision: Decision,
        by: AnsweredBy,
        now_nanos: i64,
    ) -> AnswerOutcome {
        let Some(p) = self.prompts.iter_mut().find(|p| p.id == id) else {
            return AnswerOutcome::NotFound;
        };
        match p.state {
            PromptState::Open => {
                p.state = PromptState::Answered { by, decision };
                p.resolved_nanos = Some(now_nanos);
                self.evict(now_nanos);
                AnswerOutcome::Applied
            }
            PromptState::Answered { decision, .. } | PromptState::AutoAnswered { decision, .. } => {
                AnswerOutcome::AlreadyAnswered(decision)
            }
        }
    }

    /// Auto-answer every open prompt whose deadline has passed (`now >=
    /// deadline`) with `default`, then evict old resolved prompts.
    pub fn tick(&mut self, now_nanos: i64, default: Decision) -> Vec<Expired> {
        let mut expired = Vec::new();
        for p in &mut self.prompts {
            if p.state == PromptState::Open && now_nanos >= p.deadline_nanos {
                p.state = PromptState::AutoAnswered {
                    decision: default,
                    at_nanos: now_nanos,
                };
                p.resolved_nanos = Some(now_nanos);
                expired.push(Expired {
                    id: p.id,
                    decision: default,
                });
            }
        }
        self.evict(now_nanos);
        expired
    }

    /// Drop resolved prompts older than retention, then the oldest beyond the cap.
    fn evict(&mut self, now_nanos: i64) {
        let retention = self.limits.retention_nanos;
        self.prompts.retain(|p| {
            p.resolved_nanos
                .is_none_or(|t| now_nanos.saturating_sub(t) < retention)
        });
        let mut resolved: Vec<(i64, PromptId)> = self
            .prompts
            .iter()
            .filter_map(|p| p.resolved_nanos.map(|t| (t, p.id)))
            .collect();
        let excess = resolved
            .len()
            .saturating_sub(self.limits.max_retained_answered);
        if excess > 0 {
            resolved.sort_unstable();
            let doomed: Vec<PromptId> = resolved
                .into_iter()
                .take(excess)
                .map(|(_, id)| id)
                .collect();
            self.prompts.retain(|p| !doomed.contains(&p.id));
        }
    }

    /// Open prompts in creation order.
    pub fn open(&self) -> impl Iterator<Item = &PendingPrompt> {
        self.prompts.iter().filter(|p| p.state == PromptState::Open)
    }

    /// Look a prompt up by id (open or retained).
    #[must_use]
    pub fn get(&self, id: PromptId) -> Option<&PendingPrompt> {
        self.prompts.iter().find(|p| p.id == id)
    }

    /// Number of open prompts.
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.open().count()
    }

    /// Retained auto-answered prompts, in creation order.
    #[cfg(test)]
    pub(crate) fn auto_answered(&self) -> impl Iterator<Item = &PendingPrompt> {
        self.prompts
            .iter()
            .filter(|p| matches!(p.state, PromptState::AutoAnswered { .. }))
    }

    /// Number of stored prompts, open and resolved (for bound checks).
    #[must_use]
    pub const fn len(&self) -> usize {
        self.prompts.len()
    }

    /// Whether nothing is stored.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.prompts.is_empty()
    }

    /// Build the view of a prompt; see [`build_view`].
    #[must_use]
    pub fn view(&self, id: PromptId, now_nanos: i64, utc_offset_secs: i32) -> Option<PromptView> {
        let p = self.get(id)?;
        let others = self
            .pending_count()
            .saturating_sub(usize::from(p.state == PromptState::Open));
        Some(build_view(p, others, now_nanos, utc_offset_secs))
    }
}

/// How connections are handled before any prompt is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Ask the user.
    Alert,
    /// Answer every connection with this verdict, once, without asking.
    Silent(Verdict),
    /// Deny every connection, once, without asking.
    DenyAll,
}

/// The decision the mode makes on its own, or `None` when the user must be asked.
#[must_use]
pub const fn decide_without_prompt(mode: Mode, _conn: &Connection) -> Option<Decision> {
    match mode {
        Mode::Alert => None,
        Mode::Silent(v) => Some(Decision::once(v)),
        Mode::DenyAll => Some(Decision::once(Verdict::Deny)),
    }
}

/// Human relative time. `utc_offset_secs` converts to local time for the
/// "yesterday at HH:MM" and calendar-day forms. Future times read "just now".
#[must_use]
pub fn relative_time(now_nanos: i64, then_nanos: i64, utc_offset_secs: i32) -> String {
    let now = now_nanos.div_euclid(NANOS_PER_SEC);
    let then = then_nanos.div_euclid(NANOS_PER_SEC);
    let diff = now.saturating_sub(then);
    if diff < 45 {
        return "just now".to_owned();
    }
    if diff < 3600 {
        let mins = (diff / 60).max(1);
        return plural(mins, "minute");
    }
    let offset = i64::from(utc_offset_secs);
    let local_then = then.saturating_add(offset);
    let day_diff = now
        .saturating_add(offset)
        .div_euclid(SECS_PER_DAY)
        .saturating_sub(local_then.div_euclid(SECS_PER_DAY));
    match day_diff {
        ..=0 => plural(diff / 3600, "hour"),
        1 => {
            let tod = local_then.rem_euclid(SECS_PER_DAY);
            format!("yesterday at {:02}:{:02}", tod / 3600, tod % 3600 / 60)
        }
        n => format!("{n} days ago"),
    }
}

fn plural(n: i64, unit: &str) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("{n} {unit}{s} ago")
}

/// Label for a duration choice.
#[must_use]
pub fn duration_label(duration: RuleDuration) -> String {
    match duration {
        RuleDuration::Once => "Once".to_owned(),
        RuleDuration::UntilRestart => "Until restart".to_owned(),
        RuleDuration::Always => "Forever".to_owned(),
        RuleDuration::For(secs) => {
            let s = i64::from(secs.get());
            if s % 3600 == 0 {
                unit_label(s / 3600, "hour")
            } else if s % 60 == 0 {
                unit_label(s / 60, "minute")
            } else {
                unit_label(s, "second")
            }
        }
    }
}

fn unit_label(n: i64, unit: &str) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("{n} {unit}{s}")
}

/// One entry of the scope radio group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeOption {
    /// The scope this option selects.
    pub scope: RuleScope,
    /// Display label.
    pub label: String,
    /// Whether it is preselected.
    pub selected: bool,
}

/// One entry of the duration dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurationOption {
    /// The duration this option selects.
    pub duration: RuleDuration,
    /// Display label.
    pub label: String,
    /// Whether it is preselected.
    pub selected: bool,
}

/// Everything a UI surface needs to show a prompt. Built only by
/// [`build_view`]/[`PromptQueue::view`]; surfaces display these strings as-is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptView {
    /// Prompt id.
    pub id: PromptId,
    /// File name of the process path, or `unknown process`.
    pub app_name: String,
    /// Full process path, or `unknown process`.
    pub process_path: String,
    /// `<app> wants to connect to <host or ip>`.
    pub headline: String,
    /// `host:port (protocol)`.
    pub destination: String,
    /// `+N` when N other prompts are open.
    pub pending_badge: Option<String>,
    /// Resolution status, e.g. `auto-answered 3 minutes ago`.
    pub status_line: Option<String>,
    /// Applicable scope radios.
    pub scope_options: Vec<ScopeOption>,
    /// Duration dropdown entries.
    pub duration_options: Vec<DurationOption>,
}

const UNKNOWN_PROCESS: &str = "unknown process";

fn destination_host(conn: &Connection) -> String {
    conn.dst_host
        .as_ref()
        .map_or_else(|| conn.dst_ip.to_string(), ToString::to_string)
}

fn format_destination(conn: &Connection) -> String {
    let host = destination_host(conn);
    let is_v6 = conn
        .dst_host
        .as_ref()
        .map_or(Some(conn.dst_ip), Host::as_ip)
        .is_some_and(|ip| matches!(ip, IpAddr::V6(_)));
    let host = if is_v6 { format!("[{host}]") } else { host };
    if conn.dst_port.is_unspecified() {
        format!("{host} ({})", conn.protocol)
    } else {
        format!("{host}:{} ({})", conn.dst_port, conn.protocol)
    }
}

/// Build the single view model for a prompt. `other_open` is the number of
/// other open prompts (drives the `+N` badge).
#[must_use]
pub fn build_view(
    prompt: &PendingPrompt,
    other_open: usize,
    now_nanos: i64,
    utc_offset_secs: i32,
) -> PromptView {
    let conn = &prompt.connection;
    let (app_name, process_path) = conn.process_path.as_ref().map_or_else(
        || (UNKNOWN_PROCESS.to_owned(), UNKNOWN_PROCESS.to_owned()),
        |p| {
            let path = p.as_str();
            let name = path.rsplit('/').next().filter(|n| !n.is_empty());
            (name.unwrap_or(path).to_owned(), path.to_owned())
        },
    );
    let host = destination_host(conn);
    let status_line = match prompt.state {
        PromptState::Open => None,
        PromptState::Answered { .. } => prompt
            .resolved_nanos
            .map(|t| format!("answered {}", relative_time(now_nanos, t, utc_offset_secs))),
        PromptState::AutoAnswered { at_nanos, .. } => Some(format!(
            "auto-answered {}",
            relative_time(now_nanos, at_nanos, utc_offset_secs)
        )),
    };
    PromptView {
        id: prompt.id,
        headline: format!("{app_name} wants to connect to {host}"),
        destination: format_destination(conn),
        pending_badge: (other_open > 0).then(|| format!("+{other_open}")),
        status_line,
        scope_options: scope_options(conn, &host),
        duration_options: duration_options(),
        app_name,
        process_path,
    }
}

fn scope_options(conn: &Connection, host: &str) -> Vec<ScopeOption> {
    let domain = conn
        .dst_host
        .as_ref()
        .and_then(Domain::from_host)
        .map(|d| d.as_str().to_owned());
    let is_ip = conn.dst_host.as_ref().is_none_or(|h| h.as_ip().is_some());
    let host_label = if is_ip { "IP" } else { "host" };
    let default_scope = if domain.is_some() {
        RuleScope::ProcessAndDomain
    } else {
        RuleScope::ProcessAndHost
    };
    let mut all = vec![(RuleScope::ProcessAny, "Any connection".to_owned())];
    if let Some(d) = domain {
        all.push((RuleScope::ProcessAndDomain, format!("Only domain {d}")));
    }
    all.push((
        RuleScope::ProcessAndHost,
        format!("Only {host_label} {host}"),
    ));
    if !conn.dst_port.is_unspecified() {
        all.push((
            RuleScope::ProcessAndPort,
            format!("Only port {}", conn.dst_port),
        ));
    }
    all.push((RuleScope::HostAnyProcess, format!("Any process to {host}")));
    all.into_iter()
        .map(|(scope, label)| ScopeOption {
            selected: scope == default_scope,
            scope,
            label,
        })
        .collect()
}

fn duration_options() -> Vec<DurationOption> {
    let mut all = vec![RuleDuration::Once];
    all.extend(
        RuleDuration::UI_PRESETS
            .iter()
            .filter_map(|s| RuleDuration::seconds(*s).ok()),
    );
    all.push(RuleDuration::UntilRestart);
    all.push(RuleDuration::Always);
    all.into_iter()
        .map(|duration| DurationOption {
            label: duration_label(duration),
            selected: duration == RuleDuration::Always,
            duration,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::value::Pid;
    use crate::domain::value::Uid;

    type R = Result<(), Box<dyn std::error::Error>>;
    const S: i64 = NANOS_PER_SEC;

    fn conn(
        path: Option<&str>,
        host: Option<&str>,
        ip: &str,
        port: u16,
    ) -> Result<Connection, Box<dyn std::error::Error>> {
        Ok(Connection {
            protocol: Protocol::Tcp,
            src_ip: "10.0.0.2".parse()?,
            src_port: Port(40000),
            dst_ip: ip.parse()?,
            dst_host: host.map(str::parse).transpose()?,
            dst_port: Port(port),
            uid: Uid(1000),
            pid: Pid(42),
            process_path: path.map(str::parse).transpose()?,
            detail: None,
        })
    }

    fn code(host: &str) -> Result<Connection, Box<dyn std::error::Error>> {
        conn(Some("/usr/bin/code"), Some(host), "1.2.3.4", 443)
    }

    fn deny() -> Decision {
        Decision::once(Verdict::Deny)
    }

    fn allow_always() -> Decision {
        Decision {
            verdict: Verdict::Allow,
            duration: RuleDuration::Always,
            scope: RuleScope::ProcessAny,
        }
    }

    fn queue() -> PromptQueue {
        PromptQueue::new(PromptLimits::default())
    }

    #[test]
    fn identical_requests_coalesce_and_one_answer_resolves_all() -> R {
        let mut q = queue();
        let c = code("a.example.com")?;
        let Submit::NewPrompt(id) = q.submit(c.clone(), 0) else {
            return Err("expected new prompt".into());
        };
        assert_eq!(q.submit(c.clone(), S), Submit::Coalesced { id, count: 2 });
        assert_eq!(q.submit(c, 2 * S), Submit::Coalesced { id, count: 3 });
        assert_eq!(q.pending_count(), 1);
        let p = q.get(id).ok_or("missing")?;
        assert_eq!(p.count, 3);
        assert_eq!(p.first_seen_nanos, 0);
        assert_eq!(p.last_seen_nanos, 2 * S);
        assert_eq!(
            p.deadline_nanos,
            30 * S,
            "coalescing must not extend deadline"
        );
        assert_eq!(
            q.answer(id, allow_always(), AnsweredBy::User, 3 * S),
            AnswerOutcome::Applied
        );
        assert_eq!(q.pending_count(), 0);
        Ok(())
    }

    #[test]
    fn different_ports_do_not_coalesce() -> R {
        let mut q = queue();
        let a = conn(Some("/usr/bin/code"), Some("a.com"), "1.1.1.1", 443)?;
        let b = conn(Some("/usr/bin/code"), Some("a.com"), "1.1.1.1", 80)?;
        assert!(matches!(q.submit(a, 0), Submit::NewPrompt(_)));
        assert!(matches!(q.submit(b, 0), Submit::NewPrompt(_)));
        assert_eq!(q.pending_count(), 2);
        Ok(())
    }

    #[test]
    fn deadline_is_clamped() -> R {
        let q = PromptQueue::new(PromptLimits {
            user_timeout_nanos: 300 * S,
            ..PromptLimits::default()
        });
        assert_eq!(q.effective_timeout_nanos(), 110 * S);
        assert_eq!(queue().effective_timeout_nanos(), 30 * S);
        let mut q = q;
        let Submit::NewPrompt(id) = q.submit(code("a.com")?, 5 * S) else {
            return Err("expected new prompt".into());
        };
        let p = q.get(id).ok_or("missing")?;
        assert!(
            p.deadline_nanos - p.first_seen_nanos <= DAEMON_DEADLINE_NANOS - SAFETY_MARGIN_NANOS
        );
        Ok(())
    }

    #[test]
    fn tick_expires_exactly_at_deadline() -> R {
        let mut q = queue();
        let Submit::NewPrompt(id) = q.submit(code("a.com")?, 0) else {
            return Err("expected new prompt".into());
        };
        assert_eq!(q.tick(30 * S - 1, deny()).len(), 0);
        let expired = q.tick(30 * S, deny());
        assert_eq!(
            expired,
            vec![Expired {
                id,
                decision: deny()
            }]
        );
        assert_eq!(q.tick(31 * S, deny()).len(), 0);
        assert_eq!(q.pending_count(), 0);
        assert_eq!(q.auto_answered().count(), 1);
        assert!(matches!(
            q.get(id).ok_or("missing")?.state,
            PromptState::AutoAnswered { at_nanos, .. } if at_nanos == 30 * S
        ));
        Ok(())
    }

    #[test]
    fn answering_twice_is_a_no_op() -> R {
        let mut q = queue();
        let Submit::NewPrompt(id) = q.submit(code("a.com")?, 0) else {
            return Err("expected new prompt".into());
        };
        assert_eq!(
            q.answer(id, allow_always(), AnsweredBy::User, S),
            AnswerOutcome::Applied
        );
        assert_eq!(
            q.answer(id, deny(), AnsweredBy::User, 2 * S),
            AnswerOutcome::AlreadyAnswered(allow_always())
        );
        assert!(matches!(
            q.get(id).ok_or("missing")?.state,
            PromptState::Answered { by: AnsweredBy::User, decision } if decision == allow_always()
        ));
        // Auto-answered prompts are also idempotent.
        let Submit::NewPrompt(id2) = q.submit(code("b.com")?, 0) else {
            return Err("expected new prompt".into());
        };
        q.tick(40 * S, deny());
        assert_eq!(
            q.answer(id2, allow_always(), AnsweredBy::User, 41 * S),
            AnswerOutcome::AlreadyAnswered(deny())
        );
        assert_eq!(
            q.answer(PromptId(999), deny(), AnsweredBy::User, 0),
            AnswerOutcome::NotFound
        );
        Ok(())
    }

    #[test]
    fn open_cap_flood_is_rejected_and_bounded() -> R {
        let limits = PromptLimits {
            max_open: 3,
            max_retained_answered: 2,
            ..PromptLimits::default()
        };
        let mut q = PromptQueue::new(limits);
        let mut rejected = 0_usize;
        for i in 0..1000_u32 {
            let c = code(&format!("h{i}.example.com"))?;
            if q.submit(c, i64::from(i)) == Submit::Rejected {
                rejected += 1;
            }
            assert!(q.len() <= 3 + 2);
        }
        assert_eq!(q.pending_count(), 3);
        assert_eq!(rejected, 997);
        // Repeats of an open key still coalesce when full.
        assert!(matches!(
            q.submit(code("h0.example.com")?, 5000),
            Submit::Coalesced { .. }
        ));
        // Resolve and keep flooding: stored prompts stay at the caps.
        for round in 0..50_i64 {
            q.tick(round * 40 * S, deny());
            for i in 0..10_u32 {
                q.submit(code(&format!("r{round}-{i}.example.com"))?, round * 40 * S);
            }
            assert!(q.len() <= 5);
        }
        Ok(())
    }

    #[test]
    fn retention_by_count_oldest_first_and_by_age() -> R {
        let limits = PromptLimits {
            max_retained_answered: 2,
            retention_nanos: 100 * S,
            ..PromptLimits::default()
        };
        let mut q = PromptQueue::new(limits);
        let mut ids = Vec::new();
        for i in 0..3_i64 {
            let Submit::NewPrompt(id) = q.submit(code(&format!("h{i}.com"))?, i * S) else {
                return Err("expected new prompt".into());
            };
            ids.push(id);
        }
        for (i, id) in (0_i64..).zip(&ids) {
            q.answer(*id, deny(), AnsweredBy::User, 10 * S + i * S);
        }
        let first = ids.first().ok_or("ids")?;
        let second = ids.get(1).ok_or("ids")?;
        let third = ids.get(2).ok_or("ids")?;
        assert!(q.get(*first).is_none(), "oldest evicted");
        assert!(q.get(*second).is_some());
        assert!(q.get(*third).is_some());
        // Age: second resolved at 11 s, third at 12 s; retention 100 s.
        q.tick(111 * S, deny());
        assert!(q.get(*second).is_none());
        assert!(q.get(*third).is_some());
        q.tick(112 * S, deny());
        assert!(q.is_empty());
        Ok(())
    }

    #[test]
    fn prompt_ids_are_monotonic() -> R {
        let mut q = queue();
        let mut last = 0;
        for i in 0..5 {
            let Submit::NewPrompt(id) = q.submit(code(&format!("h{i}.com"))?, 0) else {
                return Err("expected new prompt".into());
            };
            assert!(id.0 > last);
            last = id.0;
        }
        Ok(())
    }

    #[test]
    fn relative_time_table() {
        let t0 = (20_000 * 86_400 + 6 * 3600) * S;
        let cases: [(i64, &str); 11] = [
            (-10, "just now"),
            (0, "just now"),
            (44, "just now"),
            (45, "1 minute ago"),
            (119, "1 minute ago"),
            (300, "5 minutes ago"),
            (3599, "59 minutes ago"),
            (3600, "1 hour ago"),
            (7200, "2 hours ago"),
            (7199, "1 hour ago"),
            (86_400 * 3, "3 days ago"),
        ];
        for (secs, want) in cases {
            assert_eq!(relative_time(t0 + secs * S, t0, 0), want, "diff {secs}");
        }
    }

    #[test]
    fn relative_time_future_is_just_now() {
        assert_eq!(relative_time(0, 500 * S, 0), "just now");
    }

    #[test]
    fn relative_time_yesterday_and_offsets() {
        let day = 20_000 * 86_400;
        // 10:19 local on offset +1 h means 09:19 UTC.
        for offset in [0_i32, 3600, -18_000] {
            let then = day + 10 * 3600 + 19 * 60 - i64::from(offset);
            let now = then + 86_400 + 2 * 3600;
            assert_eq!(
                relative_time(now * S, then * S, offset),
                "yesterday at 10:19",
                "offset {offset}"
            );
        }
        // 23:00 -> 01:00 next local day crosses midnight only in local time.
        let then = day + 23 * 3600;
        let now = then + 2 * 3600;
        assert_eq!(relative_time(now * S, then * S, 0), "yesterday at 23:00");
        assert_eq!(relative_time(now * S, then * S, -3600 * 2), "2 hours ago");
        assert_eq!(relative_time(now * S, then * S, 3600 * 2), "2 hours ago");
        // 23:50 -> 00:10 is minutes, not yesterday.
        let then = day + 23 * 3600 + 50 * 60;
        assert_eq!(
            relative_time((then + 20 * 60) * S, then * S, 0),
            "20 minutes ago"
        );
        // Two calendar days.
        assert_eq!(
            relative_time((then + 25 * 3600) * S, then * S, 0),
            "2 days ago"
        );
    }

    #[test]
    fn modes_decide_without_prompt() -> R {
        let c = code("a.com")?;
        assert_eq!(decide_without_prompt(Mode::Alert, &c), None);
        assert_eq!(
            decide_without_prompt(Mode::Silent(Verdict::Allow), &c),
            Some(Decision {
                verdict: Verdict::Allow,
                duration: RuleDuration::Once,
                scope: RuleScope::ProcessAndHost
            })
        );
        assert_eq!(
            decide_without_prompt(Mode::Silent(Verdict::Reject), &c).map(|d| d.verdict),
            Some(Verdict::Reject)
        );
        assert_eq!(decide_without_prompt(Mode::DenyAll, &c), Some(deny()));
        Ok(())
    }

    #[test]
    fn view_for_domain_host() -> R {
        let mut q = queue();
        let c = conn(
            Some("/usr/share/code/code"),
            Some("main.vscode-cdn.net"),
            "1.2.3.4",
            443,
        )?;
        let Submit::NewPrompt(id) = q.submit(c, 0) else {
            return Err("expected new prompt".into());
        };
        let v = q.view(id, S, 0).ok_or("no view")?;
        assert_eq!(v.app_name, "code");
        assert_eq!(v.process_path, "/usr/share/code/code");
        assert_eq!(v.headline, "code wants to connect to main.vscode-cdn.net");
        assert_eq!(v.destination, "main.vscode-cdn.net:443 (tcp)");
        assert_eq!(v.pending_badge, None);
        assert_eq!(v.status_line, None);
        let labels: Vec<(&str, bool)> = v
            .scope_options
            .iter()
            .map(|o| (o.label.as_str(), o.selected))
            .collect();
        assert_eq!(
            labels,
            vec![
                ("Any connection", false),
                ("Only domain vscode-cdn.net", true),
                ("Only host main.vscode-cdn.net", false),
                ("Only port 443", false),
                ("Any process to main.vscode-cdn.net", false),
            ]
        );
        let durations: Vec<(&str, bool)> = v
            .duration_options
            .iter()
            .map(|o| (o.label.as_str(), o.selected))
            .collect();
        assert_eq!(
            durations,
            vec![
                ("Once", false),
                ("30 seconds", false),
                ("5 minutes", false),
                ("15 minutes", false),
                ("30 minutes", false),
                ("1 hour", false),
                ("12 hours", false),
                ("Until restart", false),
                ("Forever", true),
            ]
        );
        Ok(())
    }

    #[test]
    fn view_for_ip_only_destination() -> R {
        let mut q = queue();
        let c = conn(None, None, "93.184.216.34", 8080)?;
        let Submit::NewPrompt(id) = q.submit(c, 0) else {
            return Err("expected new prompt".into());
        };
        let v = q.view(id, 0, 0).ok_or("no view")?;
        assert_eq!(v.app_name, "unknown process");
        assert_eq!(
            v.headline,
            "unknown process wants to connect to 93.184.216.34"
        );
        assert_eq!(v.destination, "93.184.216.34:8080 (tcp)");
        assert!(
            v.scope_options
                .iter()
                .all(|o| o.scope != RuleScope::ProcessAndDomain)
        );
        let selected: Vec<&ScopeOption> = v.scope_options.iter().filter(|o| o.selected).collect();
        assert_eq!(selected.len(), 1);
        assert_eq!(
            selected.first().map(|o| o.scope),
            Some(RuleScope::ProcessAndHost)
        );
        assert_eq!(
            selected.first().map(|o| o.label.as_str()),
            Some("Only IP 93.184.216.34")
        );
        Ok(())
    }

    #[test]
    fn view_badge_counts_other_open_prompts() -> R {
        let mut q = queue();
        let Submit::NewPrompt(a) = q.submit(code("a.com")?, 0) else {
            return Err("expected new prompt".into());
        };
        q.submit(code("b.com")?, 0);
        q.submit(code("c.com")?, 0);
        assert_eq!(
            q.view(a, 0, 0).ok_or("v")?.pending_badge.as_deref(),
            Some("+2")
        );
        // Coalesced repeats do not add badges.
        q.submit(code("a.com")?, 1);
        assert_eq!(
            q.view(a, 0, 0).ok_or("v")?.pending_badge.as_deref(),
            Some("+2")
        );
        Ok(())
    }

    #[test]
    fn auto_answered_view_status_line() -> R {
        let mut q = PromptQueue::new(PromptLimits::default());
        let Submit::NewPrompt(id) = q.submit(code("a.com")?, 0) else {
            return Err("expected new prompt".into());
        };
        q.tick(30 * S, deny());
        let v = q.view(id, 30 * S + 300 * S, 0).ok_or("no view")?;
        assert_eq!(
            v.status_line.as_deref(),
            Some("auto-answered 5 minutes ago")
        );
        assert_eq!(v.pending_badge, None);
        Ok(())
    }
}
