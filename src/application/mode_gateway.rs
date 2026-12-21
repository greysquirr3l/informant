//! Gateway decorator that answers at once in Silent and Deny-all mode.
//!
//! In Alert mode the call goes to the inner gateway (the notification flow).
//! Otherwise the mode decides alone: no notification, no queueing, and always
//! a one-shot decision, so Silent mode never creates a permanent rule.

use crate::application::ask_rule::PromptGateway;
use crate::application::set_mode::ModeCell;
use crate::domain::connection::Connection;
use crate::domain::prompt::{Decision, decide_without_prompt};

/// Receives every connection the mode answered without asking.
///
/// The agent wires this to the event store with `DecidedBy::Silent`, so the
/// monitor can list auto-answered connections for review. Implementations must
/// not block: hand the event to a bounded channel and drop on overflow.
pub trait SilentRecorder: Sync {
    /// `conn` was answered with `decision` by the active mode.
    fn recorded(&self, conn: &Connection, decision: &Decision);
}

/// A recorder that discards everything.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoRecorder;

impl SilentRecorder for NoRecorder {
    fn recorded(&self, _conn: &Connection, _decision: &Decision) {}
}

/// Decorates a [`PromptGateway`] with the current mode.
#[derive(Debug)]
pub struct ModeGateway<G: PromptGateway, R: SilentRecorder = NoRecorder> {
    inner: G,
    cell: ModeCell,
    recorder: R,
}

impl<G: PromptGateway, R: SilentRecorder> ModeGateway<G, R> {
    /// Wrap `inner`; `cell` is the same handle [`SetMode`](crate::application::set_mode::SetMode) writes.
    pub const fn new(inner: G, cell: ModeCell, recorder: R) -> Self {
        Self {
            inner,
            cell,
            recorder,
        }
    }
}

impl<G: PromptGateway, R: SilentRecorder> PromptGateway for ModeGateway<G, R> {
    async fn ask(&self, conn: Connection) -> Decision {
        match decide_without_prompt(self.cell.mode(), &conn) {
            Some(decision) => {
                self.recorder.recorded(&conn, &decision);
                decision
            }
            None => self.inner.ask(conn).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::set_mode::ModeSetting;
    use crate::domain::value::{
        Host, Pid, Port, ProcessPath, Protocol, RuleDuration, Uid, Verdict,
    };
    use std::future::Future;
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    type R = Result<(), Box<dyn std::error::Error>>;

    #[derive(Default)]
    struct Inner(AtomicUsize);
    impl PromptGateway for &Inner {
        fn ask(&self, _conn: Connection) -> impl Future<Output = Decision> + Send {
            self.0.fetch_add(1, Ordering::Relaxed);
            std::future::ready(Decision::once(Verdict::Reject))
        }
    }

    #[derive(Default)]
    struct Counter(AtomicUsize);
    impl SilentRecorder for &Counter {
        fn recorded(&self, _conn: &Connection, _decision: &Decision) {
            self.0.fetch_add(1, Ordering::Relaxed);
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

    #[tokio::test]
    async fn silent_allow_answers_fast_without_the_inner_gateway() -> R {
        let (inner, rec) = (Inner::default(), Counter::default());
        let gw = ModeGateway::new(&inner, ModeCell::new(ModeSetting::SilentAllow), &rec);
        let start = Instant::now();
        let d = gw.ask(conn()?).await;
        assert!(start.elapsed() < Duration::from_millis(50));
        assert_eq!(d, Decision::once(Verdict::Allow));
        assert_eq!(inner.0.load(Ordering::Relaxed), 0);
        assert_eq!(rec.0.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[tokio::test]
    async fn deny_all_denies_once() -> R {
        let (inner, rec) = (Inner::default(), Counter::default());
        let gw = ModeGateway::new(&inner, ModeCell::new(ModeSetting::DenyAll), &rec);
        assert_eq!(gw.ask(conn()?).await, Decision::once(Verdict::Deny));
        assert_eq!(inner.0.load(Ordering::Relaxed), 0);
        Ok(())
    }

    #[tokio::test]
    async fn alert_delegates_and_records_nothing() -> R {
        let (inner, rec) = (Inner::default(), Counter::default());
        let gw = ModeGateway::new(&inner, ModeCell::new(ModeSetting::Alert), &rec);
        assert_eq!(gw.ask(conn()?).await, Decision::once(Verdict::Reject));
        assert_eq!(inner.0.load(Ordering::Relaxed), 1);
        assert_eq!(rec.0.load(Ordering::Relaxed), 0);
        Ok(())
    }

    #[tokio::test]
    async fn no_mode_creates_a_permanent_rule_and_each_answer_is_recorded() -> R {
        let (inner, rec) = (Inner::default(), Counter::default());
        let cell = ModeCell::default();
        let gw = ModeGateway::new(&inner, cell.clone(), &rec);
        let mut expected = 0;
        for setting in [
            ModeSetting::Alert,
            ModeSetting::SilentAllow,
            ModeSetting::SilentDeny,
            ModeSetting::DenyAll,
        ] {
            cell.set(setting);
            let d = gw.ask(conn()?).await;
            assert_eq!(d.duration, RuleDuration::Once, "{setting:?}");
            if setting != ModeSetting::Alert {
                expected += 1;
            }
        }
        assert_eq!(rec.0.load(Ordering::Relaxed), expected);
        Ok(())
    }

    #[tokio::test]
    async fn switching_the_cell_takes_effect_on_the_next_call() -> R {
        let inner = Inner::default();
        let cell = ModeCell::default();
        let gw = ModeGateway::new(&inner, cell.clone(), NoRecorder);
        assert_eq!(gw.ask(conn()?).await.verdict, Verdict::Reject);
        cell.set(ModeSetting::SilentAllow);
        assert_eq!(gw.ask(conn()?).await.verdict, Verdict::Allow);
        Ok(())
    }
}
