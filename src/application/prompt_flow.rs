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
//! [`WindowLauncher`] port.

use std::future::Future;
use std::sync::{Mutex, MutexGuard, PoisonError};

use thiserror::Error;
use tokio::sync::oneshot;

use crate::application::ask_rule::PromptGateway;
use crate::application::prompt_notify::{
    ActionKey, NotificationId, Notifier, Presentation, decision_for, presentation, spec_for,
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
    /// Open (or focus) the window for `id`.
    ///
    /// # Errors
    /// When the window process cannot be started.
    fn open_prompt(&self, id: PromptId) -> Result<(), LaunchError>;
}

/// Port: nanosecond wall clock, injected so tests control time.
pub trait NanoClock: Sync {
    /// Current time in nanoseconds since the unix epoch.
    fn now_nanos(&self) -> i64;
}

/// Receiver of raw notification events, implemented by the flow and driven by
/// the D-Bus listener.
pub trait ActionSink: Send + Sync {
    /// A button was clicked.
    fn action(&self, id: NotificationId, key: ActionKey) -> impl Future<Output = ()> + Send;
    /// A notification went away (dismissed, expired or closed by us).
    fn closed(&self, id: NotificationId);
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
pub struct PromptFlow<N: Notifier, W: WindowLauncher, K: NanoClock> {
    notifier: N,
    launcher: W,
    clock: K,
    config: FlowConfig,
    state: Mutex<State>,
}

impl<N: Notifier, W: WindowLauncher, K: NanoClock> PromptFlow<N, W, K> {
    /// Build a flow with an empty queue.
    pub fn new(
        notifier: N,
        launcher: W,
        clock: K,
        limits: PromptLimits,
        config: FlowConfig,
    ) -> Self {
        Self {
            notifier,
            launcher,
            clock,
            config,
            state: Mutex::new(State {
                queue: PromptQueue::new(limits),
                slots: Vec::new(),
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

    /// Number of live slots (open prompts with a registered waiter list).
    #[must_use]
    pub fn slot_count(&self) -> usize {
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
        let default = self.config.default_decision;
        let mut st = self.lock();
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
            if new_prompt {
                // A launch failure leaves the prompt to the deadline default.
                let _ = self.launcher.open_prompt(prompt);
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
                let _ = self.launcher.open_prompt(prompt);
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
                drop(st);
                let _ = self.launcher.open_prompt(prompt);
                return ActionOutcome::WindowRequested;
            };
            let applied = match st.queue.answer(prompt, decision, AnsweredBy::User, now) {
                AnswerOutcome::Applied => decision,
                AnswerOutcome::AlreadyAnswered(existing) => existing,
                AnswerOutcome::NotFound => self.config.default_decision,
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
        let default = self.config.default_decision;
        let (waiters, to_close) = {
            let mut st = self.lock();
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
            (waiters, to_close)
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

impl<N: Notifier, W: WindowLauncher, K: NanoClock> PromptGateway for PromptFlow<N, W, K> {
    async fn ask(&self, conn: Connection) -> Decision {
        let default = self.config.default_decision;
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
                rx.await.unwrap_or(default)
            }
        }
    }
}

impl<N: Notifier + Send, W: WindowLauncher + Send, K: NanoClock + Send> ActionSink
    for PromptFlow<N, W, K>
{
    async fn action(&self, id: NotificationId, key: ActionKey) {
        let _ = self.on_action(id, key).await;
    }

    fn closed(&self, id: NotificationId) {
        self.mark_closed(id);
    }
}

#[cfg(test)]
mod tests;
