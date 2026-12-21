//! Use case: answer the daemon's `AskRule` within its deadline.
//!
//! The daemon waits 120 s and then applies its own default without creating a
//! rule. We answer before that: the gateway gets `user_timeout` (never more
//! than the daemon deadline minus a safety margin), and a missed deadline
//! yields the default decision.

use std::future::Future;
use std::time::Duration;

use crate::domain::connection::Connection;
use crate::domain::prompt::{DAEMON_DEADLINE_NANOS, Decision, SAFETY_MARGIN_NANOS};
use crate::domain::rule::{Rule, RuleScope, build_rule};
use crate::domain::value::{DomainError, RuleDuration, Verdict};

/// Obtains the user's (or a mode's) decision for one connection.
///
/// Implementations own all waiting; the handler only bounds it in time.
pub trait PromptGateway: Sync {
    /// Resolve `conn` to a decision. May take as long as it likes: the caller
    /// cancels the future at the deadline.
    fn ask(&self, conn: Connection) -> impl Future<Output = Decision> + Send;
}

/// Source of wall-clock seconds for rule creation stamps.
pub trait Clock: Sync {
    /// Current unix time in seconds.
    fn now_secs(&self) -> i64;
}

/// Timing and fallback policy of the handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AskLimits {
    /// How long the user may take; clamped to the daemon deadline minus margin.
    pub user_timeout: Duration,
    /// Verdict applied (once) when nobody answers in time.
    pub default_verdict: Verdict,
}

impl Default for AskLimits {
    fn default() -> Self {
        Self {
            user_timeout: Duration::from_secs(30),
            default_verdict: Verdict::Deny,
        }
    }
}

/// The ceiling no user timeout may exceed.
#[must_use]
pub fn deadline_ceiling() -> Duration {
    let nanos = DAEMON_DEADLINE_NANOS.saturating_sub(SAFETY_MARGIN_NANOS);
    Duration::from_nanos(u64::try_from(nanos).unwrap_or(0))
}

/// The wait actually applied for a requested `user_timeout`.
#[must_use]
pub fn effective_deadline(user_timeout: Duration) -> Duration {
    user_timeout.min(deadline_ceiling())
}

/// The reply handed back to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The rule to send. Always has an operator and `enabled == true`.
    pub rule: Rule,
    /// What was decided.
    pub decision: Decision,
    /// True when the deadline passed and the default applied.
    pub timed_out: bool,
}

/// Handler for `AskRule`.
#[derive(Debug)]
pub struct AskRule<P: PromptGateway, K: Clock> {
    gateway: P,
    clock: K,
    limits: AskLimits,
}

impl<P: PromptGateway, K: Clock> AskRule<P, K> {
    /// Build the handler.
    pub const fn new(gateway: P, clock: K, limits: AskLimits) -> Self {
        Self {
            gateway,
            clock,
            limits,
        }
    }

    /// Decide and build the rule the daemon will apply.
    ///
    /// # Errors
    /// Fails when no rule can be built from the connection at all (no process
    /// path and no destination); the caller should then fail the RPC and let
    /// the daemon apply its default action.
    pub async fn handle(&self, conn: Connection) -> Result<Answer, DomainError> {
        let deadline = effective_deadline(self.limits.user_timeout);
        let (decision, timed_out) = tokio::time::timeout(deadline, self.gateway.ask(conn.clone()))
            .await
            .map_or_else(
                |_| (Decision::once(self.limits.default_verdict), true),
                |decision| (decision, false),
            );
        let rule = self.rule_for(&conn, decision)?;
        Ok(Answer {
            rule,
            decision,
            timed_out,
        })
    }

    /// Build the rule for `decision`, narrowing the scope step by step when
    /// the connection lacks what the scope needs. Timed-out answers are always
    /// `once`, so a broad fallback never becomes permanent.
    fn rule_for(&self, conn: &Connection, decision: Decision) -> Result<Rule, DomainError> {
        let now = self.clock.now_secs();
        let attempt = |scope| build_rule(conn, scope, decision.verdict, decision.duration, now);
        let fallbacks = [RuleScope::HostAnyProcess, RuleScope::ProcessAny];
        let mut result = attempt(decision.scope);
        for scope in fallbacks {
            if result.is_ok() {
                break;
            }
            // A fallback may only widen a one-shot rule.
            if decision.duration != RuleDuration::Once {
                break;
            }
            result = attempt(scope);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::value::{Host, Pid, Port, ProcessPath, Protocol, Uid};
    use std::net::{IpAddr, Ipv4Addr};

    type R = Result<(), Box<dyn std::error::Error>>;

    struct Fixed(i64);
    impl Clock for Fixed {
        fn now_secs(&self) -> i64 {
            self.0
        }
    }

    struct Never;
    impl PromptGateway for Never {
        async fn ask(&self, _conn: Connection) -> Decision {
            std::future::pending().await
        }
    }

    struct Answers(Decision);
    impl PromptGateway for Answers {
        fn ask(&self, _conn: Connection) -> impl Future<Output = Decision> + Send {
            std::future::ready(self.0)
        }
    }

    fn conn() -> Result<Connection, Box<dyn std::error::Error>> {
        Ok(Connection {
            protocol: Protocol::Tcp,
            src_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            src_port: Port(40000),
            dst_ip: IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
            dst_host: Some("example.com".parse::<Host>()?),
            dst_port: Port(443),
            uid: Uid(1000),
            pid: Pid(42),
            process_path: Some("/usr/bin/curl".parse::<ProcessPath>()?),
            detail: None,
        })
    }

    #[test]
    fn user_timeout_is_clamped_below_the_daemon_deadline() {
        assert_eq!(deadline_ceiling(), Duration::from_secs(110));
        assert_eq!(
            effective_deadline(Duration::from_secs(600)),
            Duration::from_secs(110)
        );
        assert_eq!(
            effective_deadline(Duration::from_secs(5)),
            Duration::from_secs(5)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn silent_gateway_gets_the_default_at_the_clamped_deadline() -> R {
        let limits = AskLimits {
            user_timeout: Duration::from_secs(600),
            default_verdict: Verdict::Allow,
        };
        let handler = AskRule::new(Never, Fixed(1_700_000_000), limits);
        let started = tokio::time::Instant::now();
        let answer = handler.handle(conn()?).await?;
        assert!(answer.timed_out);
        assert_eq!(started.elapsed(), Duration::from_secs(110));
        assert_eq!(answer.rule.verdict, Verdict::Allow);
        assert_eq!(answer.rule.duration, RuleDuration::Once);
        assert!(answer.rule.enabled);
        Ok(())
    }

    #[tokio::test]
    async fn answered_decision_is_used_as_given() -> R {
        let decision = Decision {
            verdict: Verdict::Allow,
            duration: RuleDuration::Always,
            scope: RuleScope::ProcessAny,
        };
        let handler = AskRule::new(Answers(decision), Fixed(7), AskLimits::default());
        let answer = handler.handle(conn()?).await?;
        assert!(!answer.timed_out);
        assert_eq!(answer.decision, decision);
        assert_eq!(answer.rule.duration, RuleDuration::Always);
        assert_eq!(answer.rule.created, 7);
        Ok(())
    }

    #[tokio::test]
    async fn once_rule_narrows_when_the_process_is_unknown() -> R {
        let mut c = conn()?;
        c.process_path = None;
        let handler = AskRule::new(
            Answers(Decision::once(Verdict::Deny)),
            Fixed(1),
            AskLimits::default(),
        );
        let answer = handler.handle(c).await?;
        assert_eq!(answer.rule.verdict, Verdict::Deny);
        Ok(())
    }
}
