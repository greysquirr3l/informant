//! Shared agent state and the wrappers that let one flow be both the prompt
//! gateway and the notification action sink.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex};

use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc};

use crate::adapters::primary::ipc::Subscribers;
use crate::adapters::secondary::blocklist_fetch::BlocklistFetcher;
use crate::adapters::secondary::blocklist_rules::BlocklistRuleLink;
use crate::adapters::secondary::blocklist_store::BlocklistStore;
use crate::adapters::secondary::config_file::ConfigFile;
use crate::adapters::secondary::daemon_link::DaemonLinkAdapter;
use crate::adapters::secondary::profiles_store::ProfilesStore;
use crate::application::blocklist_commands::BlocklistController;
use crate::application::ingest_stats::StatsSnapshot;
use crate::application::mode_gateway::SilentRecorder;
use crate::application::pause_filtering::ModeController;
use crate::application::profiles::ProfileService;
use crate::application::prompt_flow::{LaunchError, NanoClock, PromptFlow, WindowLauncher};
use crate::application::prompt_notify::{NotificationId, NotificationSpec, Notifier, NotifyError};
use crate::application::record_alert::AlertRecord;
use crate::application::record_event::NewEvent;
use crate::application::set_mode::ModeCell;
use crate::application::sound::SoundEvent;
use crate::domain::connection::{Connection, EventRow};
use crate::domain::prompt::{Decision, PromptId};
use crate::domain::rule::Rule;
use crate::domain::search::DecidedBy;
use crate::domain::value::Verdict;

use super::clock::SystemClock;
use super::history::{EventIngress, RetentionPolicy};
use super::profiles::AgentRuleLink;
use super::sound::SoundAlerts;
use super::state::{RecentDenied, event_dto};

/// `ModeController` over the concrete agent adapters.
pub(crate) type ModeControllerOf = ModeController<DaemonLinkAdapter, ConfigFile, SystemClock>;
/// `BlocklistController` over the concrete agent adapters.
pub(crate) type BlocklistControllerOf = BlocklistController<
    BlocklistStore,
    BlocklistFetcher,
    BlocklistRuleLink<DaemonLinkAdapter>,
    SystemClock,
>;
/// `ProfileService` over the concrete agent adapters.
pub(crate) type ProfileServiceOf = ProfileService<ProfilesStore, AgentRuleLink>;

/// Sends a desktop notification and, on a `Details…` click, opens a window.
pub(crate) trait AgentLauncher: WindowLauncher + Send + Sync {
    /// Open the monitor window as a child process.
    ///
    /// # Errors
    /// When the child process cannot be started.
    fn launch_monitor(&self) -> Result<(), LaunchError>;
    /// Open the monitor window on its Rules tab.
    ///
    /// # Errors
    /// When the child process cannot be started.
    fn launch_monitor_rules(&self) -> Result<(), LaunchError>;
    /// Open the Control Center popover window.
    ///
    /// # Errors
    /// When the child process cannot be started.
    fn launch_control_center(&self) -> Result<(), LaunchError>;
    /// Open the settings window.
    ///
    /// # Errors
    /// When the child process cannot be started.
    fn launch_settings(&self) -> Result<(), LaunchError>;
    /// Kill and reap every child window still running.
    fn close_children(&self);
}

/// Shared handle to a notifier, so tests and the runtime use one object.
#[derive(Debug)]
pub(crate) struct SharedNotifier<N>(pub(crate) Arc<N>);

impl<N: Notifier + Send + Sync> Notifier for SharedNotifier<N> {
    fn show(
        &self,
        spec: NotificationSpec,
        replaces: Option<NotificationId>,
    ) -> impl Future<Output = Result<NotificationId, NotifyError>> + Send {
        let inner = Arc::clone(&self.0);
        async move { inner.show(spec, replaces).await }
    }

    fn close(&self, id: NotificationId) -> impl Future<Output = Result<(), NotifyError>> + Send {
        let inner = Arc::clone(&self.0);
        async move { inner.close(id).await }
    }

    fn supports_actions(&self) -> impl Future<Output = bool> + Send {
        let inner = Arc::clone(&self.0);
        async move { inner.supports_actions().await }
    }
}

/// Shared handle to a window launcher.
#[derive(Debug)]
pub(crate) struct SharedLauncher<W>(pub(crate) Arc<W>);

impl<W: WindowLauncher + Send + Sync> WindowLauncher for SharedLauncher<W> {
    fn open_prompt(&self, id: PromptId) -> Result<(), LaunchError> {
        self.0.open_prompt(id)
    }
}

/// The concrete prompt flow type of the agent.
pub(crate) type Flow<N, W> = PromptFlow<SharedNotifier<N>, SharedLauncher<W>, SystemClock>;

/// `PromptGateway` adapter over the shared flow handle.
pub(crate) struct FlowGateway<N, W>(pub(crate) Arc<Flow<N, W>>)
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static;

impl<N, W> std::fmt::Debug for FlowGateway<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FlowGateway").finish_non_exhaustive()
    }
}

impl<N, W> crate::application::ask_rule::PromptGateway for FlowGateway<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    fn ask(&self, conn: Connection) -> impl Future<Output = Decision> + Send {
        let flow = Arc::clone(&self.0);
        async move { flow.ask(conn).await }
    }
}

/// A [`PromptGateway`] that triggers the prompt sound, then delegates to the
/// prompt flow.
///
/// It decorates the flow rather than the mode gateway on purpose: a silent
/// mode answers without raising a prompt, and that decision plays its verdict
/// tone instead.
pub(crate) struct SoundGateway<G> {
    /// The gateway that answers or prompts.
    pub(crate) inner: G,
    /// Shared sound gate.
    pub(crate) sound: Arc<SoundAlerts>,
}

impl<G> std::fmt::Debug for SoundGateway<G> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SoundGateway").finish_non_exhaustive()
    }
}

impl<G: crate::application::ask_rule::PromptGateway> crate::application::ask_rule::PromptGateway
    for SoundGateway<G>
{
    fn ask(&self, conn: Connection) -> impl Future<Output = Decision> + Send {
        self.sound.trigger(SoundEvent::Prompt);
        self.inner.ask(conn)
    }
}

/// Records silently decided connections with `decided_by = silent`.
#[derive(Debug, Clone)]
pub(crate) struct SilentEvents {
    /// Shared event ingress.
    pub(crate) ingress: Arc<EventIngress>,
    /// Live event subscribers.
    pub(crate) subscribers: Arc<Subscribers>,
    /// Recently denied connections for the tray.
    pub(crate) recent: Arc<RecentDenied>,
    /// Wall clock.
    pub(crate) clock: SystemClock,
    /// Shared sound gate.
    pub(crate) sound: Arc<SoundAlerts>,
}

impl SilentRecorder for SilentEvents {
    fn recorded(&self, conn: &Connection, decision: &Decision) {
        let event = NewEvent {
            row: EventRow::new(conn, decision.verdict, self.clock.now_nanos()),
            decided_by: DecidedBy::Silent,
            rule: None,
            uid: conn.uid,
            incoming: false,
        };
        if decision.verdict != Verdict::Allow {
            self.recent.push(conn);
        }
        self.sound.play_verdict(decision.verdict);
        self.subscribers.publish(event_dto(&event));
        self.ingress.push(event);
    }
}

/// Everything the ports share. Bounded collections each name what removes an
/// entry: `rules` is replaced by every `Subscribe`; `alerts` is capped at
/// 32 and drops its oldest; `recent` is capped at the tray's limit; `stats`
/// is one value. `quit` carries one permit from the tray's Quit action.
pub(crate) struct CoreInner<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    /// The daemon `Notifications` link.
    pub(crate) link: DaemonLinkAdapter,
    /// Mode and pause controller (implements `ModeCommands`).
    pub(crate) mode: Arc<ModeControllerOf>,
    /// Persisted settings file; this agent is its only writer.
    pub(crate) settings: ConfigFile,
    /// History retention caps, shared with the history writer task.
    pub(crate) retention: Arc<Mutex<RetentionPolicy>>,
    /// The shared current mode.
    pub(crate) cell: ModeCell,
    /// Prompt queue and notifications.
    pub(crate) flow: Arc<Flow<N, W>>,
    /// Wall clock.
    pub(crate) clock: SystemClock,
    /// Event ingress for the history writer.
    pub(crate) ingress: Arc<EventIngress>,
    /// Live event fan-out.
    pub(crate) subscribers: Arc<Subscribers>,
    /// Latest Ping counters and rule count.
    pub(crate) stats: Mutex<StatsSnapshot>,
    /// The daemon's rules as of the last Subscribe or accepted edit.
    pub(crate) rules: Arc<Mutex<Vec<Rule>>>,
    /// Serialises rule edits so the cached list matches the daemon's replies.
    pub(crate) rules_lock: Arc<AsyncMutex<()>>,
    /// Profile storage, switching and network bindings.
    pub(crate) profiles: Arc<ProfileServiceOf>,
    /// Recently denied connections.
    pub(crate) recent: Arc<RecentDenied>,
    /// Recent daemon alerts, oldest first, capped.
    pub(crate) alerts: Mutex<VecDeque<AlertRecord>>,
    /// Blocklist refresh, list and edit controller.
    pub(crate) blocklists: Arc<BlocklistControllerOf>,
    /// Launcher for prompt and monitor child processes.
    pub(crate) launcher: Arc<W>,
    /// Tray Quit signal.
    pub(crate) quit: Arc<Notify>,
    /// Wake the tray refresh task after a state change.
    pub(crate) tray_refresh: mpsc::Sender<()>,
    /// Notification-sound gate.
    pub(crate) sound: Arc<SoundAlerts>,
}

impl<N, W> std::fmt::Debug for CoreInner<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreInner").finish_non_exhaustive()
    }
}

/// Cheap handle to the shared state; implements every port the adapters need.
pub(crate) struct AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    /// Shared inner state.
    pub(crate) inner: Arc<CoreInner<N, W>>,
}

impl<N, W> Clone for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<N, W> std::fmt::Debug for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentCore").finish_non_exhaustive()
    }
}
