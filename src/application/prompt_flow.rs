//! Use case: run prompts end to end. A connection from `AskRule` becomes a
//! notification, a click becomes an answer, and every waiting `AskRule` call
//! that was merged into the prompt gets that one answer.
//!
//! Bounds, and what removes each entry:
//! * `slots` holds one entry per open prompt, so it is capped by the queue's
//!   `max_open`; a slot is removed when the prompt is answered or auto-answered.
//! * waiters per slot are capped at [`MAX_WAITERS`]; extra callers get the
//!   default decision at once. Waiters leave with their slot.
//! * the lock is never held across an `.await`.
//!
//! The periodic timer that calls [`PromptFlow::on_tick`] is owned by the agent
//! wiring, not by this module. The real window launcher (spawning
//! `informant prompt <id>`) is also wired there; this module only declares the
//! [`WindowLauncher`] and [`PromptTone`] ports.

use std::future::Future;
use std::sync::{Mutex, MutexGuard, PoisonError};

use thiserror::Error;
use tokio::sync::oneshot;

use crate::application::ask_rule::PromptGateway;
use crate::application::prompt_notify::{
    ActionKey, ActivationToken, NotificationId, Notifier, Presentation, decision_for, presentation,
    spec_for,
};
use crate::domain::connection::Connection;
use crate::domain::prompt::{
    AnswerOutcome, AnsweredBy, Decision, PromptId, PromptLimits, PromptQueue, PromptView, Submit,
};

/// Most `AskRule` calls that may wait on one prompt.
pub const MAX_WAITERS: usize = 16;

/// Failure to open the prompt window.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("could not open the prompt window: {0}")]
pub struct LaunchError(pub String);

/// Port: open the detailed prompt window for a prompt id.
pub trait WindowLauncher: Sync {
    /// Open (or focus) the window for `id`. `activation` is the token the
    /// notification server issued for the click that asked for this window,
    /// when there was one.
    ///
    /// # Errors
    /// When the window process cannot be started.
    fn open_prompt(
        &self,
        id: PromptId,
        activation: Option<&ActivationToken>,
    ) -> Result<(), LaunchError>;
}

/// Port: nanosecond wall clock, injected so tests control time.
pub trait NanoClock: Sync {
    /// Current time in nanoseconds since the unix epoch.
    fn now_nanos(&self) -> i64;
}

/// Port: play the prompt tone when a newly raised prompt is presented.
pub trait PromptTone: Sync {
    /// A new prompt was actually shown to the user. Must not block.
    fn prompt_presented(&self);
}

/// Receiver of raw notification events, implemented by the flow and driven by
/// the D-Bus listener.
pub trait ActionSink: Send + Sync {
    /// A button was clicked.
    fn action(&self, id: NotificationId, key: ActionKey) -> impl Future<Output = ()> + Send;
    /// A notification went away (dismissed, expired or closed by us).
    fn closed(&self, id: NotificationId);
    /// The server issued an activation token for the next click on `id`.
    fn activation_token(&self, id: NotificationId, token: ActivationToken);
}

/// Behaviour settings of the flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowConfig {
    /// Applied when nobody answers, and when the queue is full. Comes from the
    /// daemon's default action; always a one-shot decision.
    pub default_decision: Decision,
    /// Local offset used by view strings.
    pub utc_offset_secs: i32,
}

/// One open prompt as listed to windows and the tray.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPrompt {
    /// Prompt id.
    pub id: PromptId,
    /// Rendered view text.
    pub view: PromptView,
    /// Seconds since the prompt was first opened.
    pub age_secs: u64,
}

/// What [`PromptFlow::on_action`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionOutcome {
    /// Unknown notification, or the prompt was already resolved.
    Ignored,
    /// The prompt was answered.
    Answered,
    /// The prompt window was requested; the prompt stays open.
    WindowRequested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotifState {
    /// `show` is in flight.
    Pending,
    Visible(NotificationId),
    /// The user dismissed it; the next duplicate shows a fresh one.
    Dismissed,
}

#[derive(Debug)]
struct Slot {
    prompt: PromptId,
    shown: NotifState,
    waiters: Vec<oneshot::Sender<Decision>>,
}

#[derive(Debug)]
struct State {
    queue: PromptQueue,
    slots: Vec<Slot>,
    /// Applied on timeout, on queue overflow and when a waiter's sender is
    /// lost. Updated when `Subscribe` announces the daemon's `DefaultAction`.
    default_decision: Decision,
    /// The latest activation token and the notification it belongs to. One
    /// slot: a newer token replaces it and a click consumes it.
    activation: Option<(NotificationId, ActivationToken)>,
}

/// What `ask` must do after the lock is released.
enum Plan {
    Immediate(Decision),
    Wait {
        rx: oneshot::Receiver<Decision>,
        prompt: PromptId,
        view: Box<PromptView>,
        replaces: Option<NotificationId>,
        show: bool,
        new_prompt: bool,
    },
}

/// Owns the prompt queue and drives notifications for it.
#[derive(Debug)]
pub struct PromptFlow<N: Notifier, W: WindowLauncher, K: NanoClock, T: PromptTone> {
    notifier: N,
    launcher: W,
    clock: K,
    tone: T,
    config: FlowConfig,
    state: Mutex<State>,
}

impl<N: Notifier, W: WindowLauncher, K: NanoClock, T: PromptTone> PromptFlow<N, W, K, T> {
    /// Build a flow with an empty queue.
    pub fn new(
        notifier: N,
        launcher: W,
        clock: K,
        limits: PromptLimits,
        config: FlowConfig,
        tone: T,
    ) -> Self {
        Self {
            notifier,
            launcher,
            clock,
            tone,
            config,
            state: Mutex::new(State {
                queue: PromptQueue::new(limits),
                slots: Vec::new(),
                default_decision: config.default_decision,
                activation: None,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Number of open prompts.
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.lock().queue.pending_count()
    }

    /// Replace the decision applied on timeout, on queue overflow and when a
    /// waiter's sender is lost. The daemon's `DefaultAction` only arrives
    /// with `Subscribe`, after the flow exists, so this can change at runtime.
    pub fn set_default_decision(&self, decision: Decision) {
        self.lock().default_decision = decision;
    }

    /// Replace the prompt queue limits (the user timeout comes from the
    /// settings); the queue clamps the timeout and evicts resolved prompts
    /// beyond the new caps now.
    pub fn set_limits(&self, limits: PromptLimits) {
        let now = self.clock.now_nanos();
        self.lock().queue.set_limits(limits, now);
    }

    /// Open prompts, oldest first, with the view text the domain built and
    /// how long each has been open.
    #[must_use]
    pub fn open_prompts(&self) -> Vec<OpenPrompt> {
        let now = self.clock.now_nanos();
        let offset = self.config.utc_offset_secs;
        let st = self.lock();
        st.queue
            .open()
            .filter_map(|prompt| {
                let view = st.queue.view(prompt.id, now, offset)?;
                let age_nanos = now.saturating_sub(prompt.first_seen_nanos).max(0);
                let age_secs = u64::try_from(age_nanos / 1_000_000_000).unwrap_or(u64::MAX);
                Some(OpenPrompt {
                    id: prompt.id,
                    view,
                    age_secs,
                })
            })
            .collect()
    }

    /// Answer `id` with `decision` from a window or a direct command.
    /// Idempotent: an already resolved prompt keeps its first answer and its
    /// waiters are not woken again. Closes the shown notification only when
    /// the answer was applied.
    pub async fn answer(&self, id: PromptId, decision: Decision) -> AnswerOutcome {
        let now = self.clock.now_nanos();
        let (outcome, waiters, shown) = {
            let mut st = self.lock();
            let outcome = st.queue.answer(id, decision, AnsweredBy::User, now);
            let mut waiters = Vec::new();
            let mut shown = None;
            if matches!(outcome, AnswerOutcome::Applied)
                && let Some(pos) = st.slots.iter().position(|s| s.prompt == id)
            {
                let slot = st.slots.swap_remove(pos);
                if let NotifState::Visible(notification) = slot.shown {
                    shown = Some(notification);
                }
                waiters = slot.waiters;
            }
            drop(st);
            (outcome, waiters, shown)
        };
        for waiter in waiters {
            let _ = waiter.send(decision);
        }
        if let Some(notification) = shown {
            let _ = self.notifier.close(notification).await;
        }
        outcome
    }

    /// Number of live slots (open prompts with a registered waiter list).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn slot_count(&self) -> usize {
        self.lock().slots.len()
    }

    /// The view of a prompt, for the prompt window.
    #[must_use]
    pub fn view(&self, id: PromptId) -> Option<PromptView> {
        let now = self.clock.now_nanos();
        self.lock().queue.view(id, now, self.config.utc_offset_secs)
    }

    fn plan(&self, conn: Connection) -> Plan {
        let now = self.clock.now_nanos();
        let offset = self.config.utc_offset_secs;
        let mut st = self.lock();
        let default = st.default_decision;
        let (id, new_prompt) = match st.queue.submit(conn, now) {
            Submit::Rejected => return Plan::Immediate(default),
            Submit::NewPrompt(id) => {
                st.slots.push(Slot {
                    prompt: id,
                    shown: NotifState::Pending,
                    waiters: Vec::new(),
                });
                (id, true)
            }
            Submit::Coalesced { id, .. } => (id, false),
        };
        let (tx, rx) = oneshot::channel();
        let Some(slot) = st.slots.iter_mut().find(|s| s.prompt == id) else {
            return Plan::Immediate(default);
        };
        if slot.waiters.len() >= MAX_WAITERS {
            return Plan::Immediate(default);
        }
        slot.waiters.push(tx);
        let (replaces, show) = match slot.shown {
            NotifState::Pending => (None, new_prompt),
            NotifState::Visible(n) => (Some(n), true),
            NotifState::Dismissed => (None, true),
        };
        let view = st.queue.view(id, now, offset);
        drop(st);
        let Some(view) = view else {
            return Plan::Immediate(default);
        };
        Plan::Wait {
            rx,
            prompt: id,
            view: Box::new(view),
            replaces,
            show,
            new_prompt,
        }
    }

    async fn present(
        &self,
        prompt: PromptId,
        view: &PromptView,
        replaces: Option<NotificationId>,
        new_prompt: bool,
    ) {
        let mode = presentation(self.notifier.supports_actions().await);
        if mode == Presentation::WindowOnly {
            if new_prompt && self.launcher.open_prompt(prompt, None).is_ok() {
                self.tone.prompt_presented();
            }
            return;
        }
        let timeout_ms = i32::try_from(self.lock().queue.effective_timeout_nanos() / 1_000_000)
            .unwrap_or(i32::MAX);
        match self
            .notifier
            .show(spec_for(view, timeout_ms), replaces)
            .await
        {
            Ok(nid) => {
                if new_prompt {
                    self.tone.prompt_presented();
                }
                let stale = {
                    let mut st = self.lock();
                    st.slots
                        .iter_mut()
                        .find(|s| s.prompt == prompt)
                        .is_none_or(|s| {
                            s.shown = NotifState::Visible(nid);
                            false
                        })
                };
                if stale {
                    let _ = self.notifier.close(nid).await;
                }
            }
            Err(_) if new_prompt => {
                // The notification server failed; a window launch is the
                // fallback presentation and only then does the prompt tone play.
                if self.launcher.open_prompt(prompt, None).is_ok() {
                    self.tone.prompt_presented();
                }
            }
            Err(_) => {}
        }
    }

    /// Handle a clicked notification button.
    pub async fn on_action(&self, id: NotificationId, key: ActionKey) -> ActionOutcome {
        let now = self.clock.now_nanos();
        let offset = self.config.utc_offset_secs;
        let resolved = {
            let mut st = self.lock();
            let Some(pos) = st
                .slots
                .iter()
                .position(|s| s.shown == NotifState::Visible(id))
            else {
                return ActionOutcome::Ignored;
            };
            let Some(slot) = st.slots.get(pos) else {
                return ActionOutcome::Ignored;
            };
            let prompt = slot.prompt;
            let Some(view) = st.queue.view(prompt, now, offset) else {
                return ActionOutcome::Ignored;
            };
            let Some(decision) = decision_for(key, &view) else {
                let token = match st.activation.take() {
                    Some((owner, token)) if owner == id => Some(token),
                    other => {
                        st.activation = other;
                        None
                    }
                };
                drop(st);
                let _ = self.launcher.open_prompt(prompt, token.as_ref());
                return ActionOutcome::WindowRequested;
            };
            let applied = match st.queue.answer(prompt, decision, AnsweredBy::User, now) {
                AnswerOutcome::Applied => decision,
                AnswerOutcome::AlreadyAnswered(existing) => existing,
                AnswerOutcome::NotFound => st.default_decision,
            };
            let slot = st.slots.swap_remove(pos);
            drop(st);
            (slot.waiters, applied)
        };
        for w in resolved.0 {
            let _ = w.send(resolved.1);
        }
        let _ = self.notifier.close(id).await;
        ActionOutcome::Answered
    }

    /// Auto-answer prompts past their deadline with the default decision.
    /// Call this about once a second; it is idempotent.
    pub async fn on_tick(&self) {
        let now = self.clock.now_nanos();
        let (waiters, to_close, default) = {
            let mut st = self.lock();
            let default = st.default_decision;
            let expired = st.queue.tick(now, default);
            let mut waiters = Vec::new();
            let mut to_close = Vec::new();
            for e in expired {
                if let Some(pos) = st.slots.iter().position(|s| s.prompt == e.id) {
                    let slot = st.slots.swap_remove(pos);
                    if let NotifState::Visible(n) = slot.shown {
                        to_close.push(n);
                    }
                    waiters.extend(slot.waiters);
                }
            }
            drop(st);
            (waiters, to_close, default)
        };
        for w in waiters {
            let _ = w.send(default);
        }
        for n in to_close {
            let _ = self.notifier.close(n).await;
        }
    }

    fn mark_closed(&self, id: NotificationId) {
        let mut st = self.lock();
        if let Some(slot) = st
            .slots
            .iter_mut()
            .find(|s| s.shown == NotifState::Visible(id))
        {
            slot.shown = NotifState::Dismissed;
        }
    }
}

impl<N: Notifier, W: WindowLauncher, K: NanoClock, T: PromptTone> PromptGateway
    for PromptFlow<N, W, K, T>
{
    async fn ask(&self, conn: Connection) -> Decision {
        match self.plan(conn) {
            Plan::Immediate(d) => d,
            Plan::Wait {
                rx,
                prompt,
                view,
                replaces,
                show,
                new_prompt,
            } => {
                if show {
                    self.present(prompt, &view, replaces, new_prompt).await;
                }
                rx.await.unwrap_or_else(|_| self.lock().default_decision)
            }
        }
    }
}

impl<N: Notifier + Send, W: WindowLauncher + Send, K: NanoClock + Send, T: PromptTone + Send>
    ActionSink for PromptFlow<N, W, K, T>
{
    async fn action(&self, id: NotificationId, key: ActionKey) {
        let _ = self.on_action(id, key).await;
    }

    fn closed(&self, id: NotificationId) {
        self.mark_closed(id);
        let mut st = self.lock();
        if st
            .activation
            .as_ref()
            .is_some_and(|(owner, _)| *owner == id)
        {
            st.activation = None;
        }
    }

    fn activation_token(&self, id: NotificationId, token: ActivationToken) {
        self.lock().activation = Some((id, token));
    }
}

#[cfg(test)]
mod tests;
