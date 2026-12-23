use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use crate::application::prompt_notify::{ActivationToken, NotificationSpec, NotifyError};
use crate::domain::rule::RuleScope;
use crate::domain::value::{Host, Pid, Port, ProcessPath, Protocol, RuleDuration, Uid, Verdict};

type R = Result<(), Box<dyn std::error::Error>>;
const SEC: i64 = 1_000_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    Show(String, Option<NotificationId>),
    Close(NotificationId),
}

#[derive(Debug, Default)]
struct FakeNotifier {
    calls: Mutex<Vec<Call>>,
    next: AtomicU32,
    no_actions: bool,
    fail_show: bool,
}

impl FakeNotifier {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().map_or_default(|c| c.clone())
    }
    fn record(&self, c: Call) {
        if let Ok(mut g) = self.calls.lock() {
            g.push(c);
        }
    }
}

impl Notifier for Arc<FakeNotifier> {
    fn show(
        &self,
        spec: NotificationSpec,
        replaces: Option<NotificationId>,
    ) -> impl Future<Output = Result<NotificationId, NotifyError>> + Send {
        if self.fail_show {
            return std::future::ready(Err(NotifyError::Unavailable("test".into())));
        }
        self.record(Call::Show(spec.body, replaces));
        let id = replaces
            .unwrap_or_else(|| NotificationId(self.next.fetch_add(1, Ordering::SeqCst) + 100));
        std::future::ready(Ok(id))
    }
    fn close(&self, id: NotificationId) -> impl Future<Output = Result<(), NotifyError>> + Send {
        self.record(Call::Close(id));
        std::future::ready(Ok(()))
    }
    fn supports_actions(&self) -> impl Future<Output = bool> + Send {
        std::future::ready(!self.no_actions)
    }
}

#[derive(Debug, Default)]
struct FakeLauncher {
    opened: Mutex<Vec<PromptId>>,
    tokens: Mutex<Vec<Option<String>>>,
    fail: bool,
}

impl FakeLauncher {
    fn tokens(&self) -> Vec<Option<String>> {
        self.tokens.lock().map_or_default(|v| v.clone())
    }

    fn opened(&self) -> Vec<PromptId> {
        self.opened.lock().map_or_default(|v| v.clone())
    }
}

impl WindowLauncher for Arc<FakeLauncher> {
    fn open_prompt(
        &self,
        id: PromptId,
        activation: Option<&ActivationToken>,
    ) -> Result<(), LaunchError> {
        if self.fail {
            return Err(LaunchError("test".into()));
        }
        self.tokens
            .lock()
            .map_err(|e| LaunchError(e.to_string()))?
            .push(activation.map(|t| t.as_str().to_owned()));
        self.opened
            .lock()
            .map_err(|e| LaunchError(e.to_string()))?
            .push(id);
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
struct FakeTone(Arc<AtomicU32>);

impl FakeTone {
    fn count(&self) -> u32 {
        self.0.load(Ordering::SeqCst)
    }
}

impl PromptTone for FakeTone {
    fn prompt_presented(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, Default)]
struct TestClock(Arc<AtomicI64>);

impl NanoClock for TestClock {
    fn now_nanos(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

const DEFAULT: Decision = Decision::once(Verdict::Deny);

type Flow = PromptFlow<Arc<FakeNotifier>, Arc<FakeLauncher>, TestClock, FakeTone>;

struct Rig {
    flow: Arc<Flow>,
    notifier: Arc<FakeNotifier>,
    launcher: Arc<FakeLauncher>,
    clock: TestClock,
    tone: FakeTone,
}

fn rig(no_actions: bool, max_open: usize) -> Rig {
    rig_with(no_actions, max_open, false, false)
}

fn rig_with(no_actions: bool, max_open: usize, fail_show: bool, fail_launch: bool) -> Rig {
    let notifier = Arc::new(FakeNotifier {
        no_actions,
        fail_show,
        ..FakeNotifier::default()
    });
    let launcher = Arc::new(FakeLauncher {
        fail: fail_launch,
        ..FakeLauncher::default()
    });
    let clock = TestClock::default();
    let tone = FakeTone::default();
    let limits = PromptLimits {
        max_open,
        ..PromptLimits::default()
    };
    let flow = Arc::new(PromptFlow::new(
        Arc::clone(&notifier),
        Arc::clone(&launcher),
        clock.clone(),
        limits,
        FlowConfig {
            default_decision: DEFAULT,
            utc_offset_secs: 0,
        },
        tone.clone(),
    ));
    Rig {
        flow,
        notifier,
        launcher,
        clock,
        tone,
    }
}

fn conn(host: &str, port: u16) -> Result<Connection, Box<dyn std::error::Error>> {
    Ok(Connection {
        protocol: Protocol::Tcp,
        src_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        src_port: Port(40000),
        dst_ip: IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
        dst_host: Some(host.parse::<Host>()?),
        dst_port: Port(port),
        uid: Uid(1000),
        pid: Pid(42),
        process_path: Some("/usr/bin/curl".parse::<ProcessPath>()?),
        detail: None,
    })
}

fn spawn_ask(rig: &Rig, c: Connection) -> tokio::task::JoinHandle<Decision> {
    let flow = Arc::clone(&rig.flow);
    tokio::spawn(async move { flow.ask(c).await })
}

async fn settle() {
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
}

fn shown_count(n: &FakeNotifier) -> usize {
    n.calls()
        .iter()
        .filter(|c| matches!(c, Call::Show(..)))
        .count()
}

#[tokio::test(start_paused = true)]
async fn ask_shows_one_notification_with_view_text() -> R {
    let r = rig(false, 8);
    let h = spawn_ask(&r, conn("example.com", 443)?);
    settle().await;
    let calls = r.notifier.calls();
    assert_eq!(calls.len(), 1);
    assert!(matches!(
        calls.first(),
        Some(Call::Show(body, None)) if body.contains("curl wants to connect to example.com")
    ));
    h.abort();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn duplicates_replace_and_one_answer_resolves_all() -> R {
    let r = rig(false, 8);
    let a = spawn_ask(&r, conn("example.com", 443)?);
    settle().await;
    let b = spawn_ask(&r, conn("example.com", 443)?);
    settle().await;
    assert_eq!(r.flow.pending_count(), 1);
    assert_eq!(r.tone.count(), 1, "one tone for the newly raised prompt");
    let calls = r.notifier.calls();
    assert!(matches!(
        calls.get(1),
        Some(Call::Show(body, Some(NotificationId(100)))) if body.contains("example.com")
    ));
    let out = r
        .flow
        .on_action(NotificationId(100), ActionKey::AllowAlways)
        .await;
    assert_eq!(out, ActionOutcome::Answered);
    let (da, db) = (a.await?, b.await?);
    assert_eq!(da, db);
    assert_eq!(
        (da.verdict, da.duration),
        (Verdict::Allow, RuleDuration::Always)
    );
    assert_eq!(da.scope, RuleScope::ProcessAndDomain);
    assert_eq!(r.flow.slot_count(), 0);
    assert!(
        r.notifier
            .calls()
            .contains(&Call::Close(NotificationId(100)))
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn unknown_notification_is_ignored() -> R {
    let r = rig(false, 8);
    let out = r.flow.on_action(NotificationId(9), ActionKey::Deny).await;
    assert_eq!(out, ActionOutcome::Ignored);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn double_action_is_idempotent() -> R {
    let r = rig(false, 8);
    let a = spawn_ask(&r, conn("example.com", 443)?);
    settle().await;
    let first = r
        .flow
        .on_action(NotificationId(100), ActionKey::AllowOnce)
        .await;
    let second = r.flow.on_action(NotificationId(100), ActionKey::Deny).await;
    assert_eq!(first, ActionOutcome::Answered);
    assert_eq!(second, ActionOutcome::Ignored);
    assert_eq!(a.await?.verdict, Verdict::Allow);
    let closes = r
        .notifier
        .calls()
        .iter()
        .filter(|c| matches!(c, Call::Close(_)))
        .count();
    assert_eq!(closes, 1);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn tick_past_deadline_applies_default_and_closes() -> R {
    let r = rig(false, 8);
    let a = spawn_ask(&r, conn("example.com", 443)?);
    settle().await;
    r.flow.on_tick().await;
    assert_eq!(r.flow.pending_count(), 1);
    r.clock.0.store(31 * SEC, Ordering::SeqCst);
    r.flow.on_tick().await;
    assert_eq!(a.await?, DEFAULT);
    assert_eq!(r.flow.pending_count(), 0);
    assert_eq!(r.flow.slot_count(), 0);
    assert!(
        r.notifier
            .calls()
            .contains(&Call::Close(NotificationId(100)))
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn flood_beyond_max_open_gets_default_without_growth() -> R {
    let r = rig(false, 3);
    let mut held = Vec::new();
    for i in 0..3 {
        held.push(spawn_ask(&r, conn(&format!("h{i}.example.com"), 443)?));
    }
    settle().await;
    for i in 3..50 {
        let d = r.flow.ask(conn(&format!("h{i}.example.com"), 443)?).await;
        assert_eq!(d, DEFAULT);
    }
    assert_eq!(r.flow.pending_count(), 3);
    assert_eq!(r.flow.slot_count(), 3);
    assert_eq!(shown_count(&r.notifier), 3);
    assert_eq!(r.tone.count(), 3, "only the raised prompts tone");
    for h in held {
        h.abort();
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn waiter_cap_is_sixteen() -> R {
    let r = rig(false, 8);
    let mut held = Vec::new();
    for _ in 0..MAX_WAITERS {
        held.push(spawn_ask(&r, conn("example.com", 443)?));
        settle().await;
    }
    let extra = r.flow.ask(conn("example.com", 443)?).await;
    assert_eq!(extra, DEFAULT);
    let waiters = r
        .flow
        .lock()
        .slots
        .iter()
        .map(|s| s.waiters.len())
        .sum::<usize>();
    assert_eq!(waiters, MAX_WAITERS);
    assert_eq!(
        r.tone.count(),
        1,
        "coalesced and immediate asks do not tone"
    );
    for h in held {
        h.abort();
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn closed_without_action_leaves_prompt_open_and_next_duplicate_reshows() -> R {
    let r = rig(false, 8);
    let a = spawn_ask(&r, conn("example.com", 443)?);
    settle().await;
    r.flow.closed(NotificationId(100));
    assert_eq!(r.flow.pending_count(), 1);
    assert!(!a.is_finished());
    let b = spawn_ask(&r, conn("example.com", 443)?);
    settle().await;
    assert!(matches!(
        r.notifier.calls().get(1),
        Some(Call::Show(_, None))
    ));
    assert_eq!(r.tone.count(), 1, "reshowing a prompt does not re-tone");
    a.abort();
    b.abort();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn details_opens_window_and_does_not_answer() -> R {
    let r = rig(false, 8);
    let a = spawn_ask(&r, conn("example.com", 443)?);
    settle().await;
    let out = r
        .flow
        .on_action(NotificationId(100), ActionKey::Details)
        .await;
    assert_eq!(out, ActionOutcome::WindowRequested);
    assert_eq!(r.launcher.opened(), vec![PromptId(1)]);
    assert_eq!(r.flow.pending_count(), 1);
    assert_eq!(r.tone.count(), 1, "reopening the window does not re-tone");
    assert!(!a.is_finished());
    a.abort();
    Ok(())
}

fn token(text: &str) -> Result<ActivationToken, Box<dyn std::error::Error>> {
    Ok(ActivationToken::try_from(text.to_owned())?)
}

#[tokio::test(start_paused = true)]
async fn details_passes_the_activation_token_once() -> R {
    let r = rig(false, 8);
    let a = spawn_ask(&r, conn("example.com", 443)?);
    settle().await;
    r.flow
        .activation_token(NotificationId(100), token("tok-1")?);
    let _ = r
        .flow
        .on_action(NotificationId(100), ActionKey::Details)
        .await;
    let _ = r
        .flow
        .on_action(NotificationId(100), ActionKey::Details)
        .await;
    assert_eq!(
        r.launcher.tokens(),
        vec![Some("tok-1".to_owned()), None],
        "a token serves one click"
    );
    a.abort();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_token_for_another_notification_is_not_used() -> R {
    let r = rig(false, 8);
    let a = spawn_ask(&r, conn("example.com", 443)?);
    settle().await;
    r.flow
        .activation_token(NotificationId(999), token("other")?);
    let _ = r
        .flow
        .on_action(NotificationId(100), ActionKey::Details)
        .await;
    assert_eq!(r.launcher.tokens(), vec![None]);
    a.abort();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn closing_a_notification_drops_its_token() -> R {
    let r = rig(false, 8);
    let a = spawn_ask(&r, conn("example.com", 443)?);
    settle().await;
    r.flow
        .activation_token(NotificationId(100), token("stale")?);
    assert!(r.flow.lock().activation.is_some());
    r.flow.closed(NotificationId(7));
    assert!(
        r.flow.lock().activation.is_some(),
        "another notification closing keeps it"
    );
    r.flow.closed(NotificationId(100));
    assert!(r.flow.lock().activation.is_none());
    a.abort();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn server_without_actions_opens_the_window_instead() -> R {
    let r = rig(true, 8);
    let a = spawn_ask(&r, conn("example.com", 443)?);
    settle().await;
    assert_eq!(shown_count(&r.notifier), 0);
    assert_eq!(r.launcher.opened(), vec![PromptId(1)]);
    assert_eq!(r.tone.count(), 1, "the launched window presents the prompt");
    assert!(!a.is_finished());
    a.abort();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn notification_failure_falls_back_to_window_and_tones_once() -> R {
    let r = rig_with(false, 8, true, false);
    let a = spawn_ask(&r, conn("example.com", 443)?);
    settle().await;
    assert_eq!(shown_count(&r.notifier), 0);
    assert_eq!(r.launcher.opened(), vec![PromptId(1)]);
    assert_eq!(r.tone.count(), 1);
    assert!(!a.is_finished());
    a.abort();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn both_presentation_failures_play_no_tone() -> R {
    let r = rig_with(false, 8, true, true);
    let a = spawn_ask(&r, conn("example.com", 443)?);
    settle().await;
    assert_eq!(shown_count(&r.notifier), 0);
    assert_eq!(r.launcher.opened(), Vec::new());
    assert_eq!(r.tone.count(), 0);
    a.abort();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn window_only_launch_failure_plays_no_tone() -> R {
    let r = rig_with(true, 8, false, true);
    let a = spawn_ask(&r, conn("example.com", 443)?);
    settle().await;
    assert_eq!(r.tone.count(), 0);
    a.abort();
    Ok(())
}
