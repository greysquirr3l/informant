//! Agent runtime assembly: build every adapter around the shared state, bind
//! both sockets, run until a shutdown signal (or the tray's Quit), then cancel
//! every owned task and release the sockets this process bound.

use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::UnixListener;
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc};
#[cfg(test)]
use tokio_stream::Stream;
use tracing::{debug, info, warn};

use crate::adapters::primary::blocklist_scheduler::BlocklistScheduler;
use crate::adapters::primary::grpc::{self, ServerHandle, UiService};
use crate::adapters::primary::ipc::{self, IpcConfig, IpcHandle, Subscribers};
use crate::adapters::primary::notification_actions::ActionListener;
#[cfg(test)]
use crate::adapters::primary::notification_actions::RawSignal;
use crate::adapters::secondary::blocklist_fetch::BlocklistFetcher;
use crate::adapters::secondary::blocklist_rules::BlocklistRuleLink;
use crate::adapters::secondary::blocklist_store::BlocklistStore;
use crate::adapters::secondary::config_file::{ConfigFile, ConfigWarning};
use crate::adapters::secondary::daemon_link::{DaemonLinkAdapter, LinkLimits};
use crate::adapters::secondary::network_manager::{NetworkError, connect_system_bus};
use crate::adapters::secondary::notifier::DbusNotifier;
use crate::adapters::secondary::profiles_store::ProfilesStore;
use crate::adapters::secondary::sound::SoundPlayer;
use crate::adapters::secondary::sqlite::{Mode as SqliteMode, SqliteStore};
use crate::adapters::secondary::window_launcher::ChildWindowLauncher;
use crate::application::ask_rule::{AskLimits, AskRule};
use crate::application::blocklist_commands::BlocklistController;
use crate::application::ingest_stats::{IngestStats, StatsSnapshot};
use crate::application::ipc_commands::Dispatcher;
use crate::application::mode_gateway::ModeGateway;
use crate::application::pause_filtering::{ModeController, PauseFiltering, Startup};
use crate::application::profiles::ProfileService;
use crate::application::prompt_flow::{FlowConfig, LaunchError, PromptFlow};
use crate::application::prompt_notify::Notifier;
use crate::application::record_alert::RecordAlert;
use crate::application::set_mode::{ModeCell, SetMode};
use crate::application::settings::Settings;
use crate::application::sound::SoundConfig;
use crate::application::sync_config::SyncConfig;
use crate::domain::prompt::{Decision, PromptLimits};
use crate::domain::rule::Rule;
use crate::domain::value::Verdict;

use super::clock::SystemClock;
use super::config::{AgentConfig, AgentError};
use super::core::{
    AgentCore, AgentLauncher, BlocklistControllerOf, CoreInner, Flow, FlowGateway,
    ModeControllerOf, SharedLauncher, SharedNotifier, SilentEvents, SoundGateway,
};
use super::history::{EventIngress, HistoryWriter, RetentionPolicy};
use super::profiles::{AgentRuleLink, NetworkAutoSwitch, spawn_network_auto_switch};
use super::sound::SoundAlerts;
use super::state::{RecentDenied, lock};
use super::tasks::{OwnedTask, spawn_periodic};

/// How often open prompts are ticked for their deadlines.
const PROMPT_TICK: Duration = Duration::from_secs(1);
/// How often a due pause is checked; a second-precision timer does not need
/// a tighter loop.
const PAUSE_TICK: Duration = Duration::from_secs(5);

/// The shared notifier and launcher the runtime hands to the prompt flow.
pub(crate) struct AgentServices<N, W> {
    /// Desktop notification sender.
    pub(crate) notifier: Arc<N>,
    /// Window launcher shared by prompt and monitor opens.
    pub(crate) launcher: Arc<W>,
    /// Explicit player command; `None` resolves the first player on `PATH`.
    pub(crate) sound_command: Option<PathBuf>,
}

/// Where notification action signals come from.
pub(crate) enum ActionWiring {
    /// The session bus connection already opened for the notifier.
    Bus(zbus::Connection),
    /// A stream of raw signals (tests feed the real listener this way).
    #[cfg(test)]
    Stream(Pin<Box<dyn Stream<Item = RawSignal> + Send + 'static>>),
    /// The session bus could not be reached at startup; logged once sockets
    /// are bound so a bind failure stays the only startup error.
    Unavailable(String),
}

/// The server and task handles shutdown has to stop.
struct RunningHandles {
    ipc: IpcHandle,
    server: ServerHandle,
    flow_tick: OwnedTask,
    pause_tick: OwnedTask,
    scheduler: BlocklistScheduler,
    #[cfg(feature = "tray")]
    tray: OwnedTask,
    profiles_network: Option<NetworkAutoSwitch>,
    actions: Option<ActionListener>,
    history: HistoryWriter,
}

impl RunningHandles {
    async fn shutdown(self, grace: Duration) {
        self.ipc.shutdown(grace).await;
        if let Err(error) = self.server.shutdown(grace).await {
            warn!(%error, "grpc server stopped with an error");
        }
        self.flow_tick.shutdown(grace).await;
        self.pause_tick.shutdown(grace).await;
        self.scheduler.shutdown(grace).await;
        #[cfg(feature = "tray")]
        self.tray.shutdown(grace).await;
        if let Some(network) = self.profiles_network {
            network.shutdown(grace).await;
        }
        if let Some(actions) = self.actions {
            actions.shutdown();
        }
        self.history.shutdown(grace).await;
    }
}

fn env_var(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

/// Build the current-thread runtime and run the agent to completion.
///
/// # Errors
/// Any `AgentError` from resolving paths, binding sockets or opening the
/// history store. The runtime itself never uses GPUI or a display stack.
pub(crate) fn run(daemon_socket: &Path) -> Result<(), AgentError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|error| AgentError::Runtime(error.to_string()))?;
    runtime.block_on(run_default(daemon_socket))
}

/// Resolve the production adapters and run until a signal stops the agent.
///
/// # Errors
/// Paths, sockets, settings, history and blocklist adapters can fail to
/// start; see `AgentError`.
pub(crate) async fn run_default(daemon_socket: &Path) -> Result<(), AgentError> {
    let config = AgentConfig::resolve(daemon_socket.to_path_buf(), env_var)?;
    let prebound = grpc::from_activation(env_var, std::process::id()).map_err(|source| {
        AgentError::Socket {
            what: "daemon",
            source,
        }
    })?;
    let notifier = Arc::new(DbusNotifier::new());
    let launcher = Arc::new(
        ChildWindowLauncher::from_current_exe(Some(config.ipc_socket.clone()))
            .map_err(|error| AgentError::Launcher(error.to_string()))?,
    );
    let wiring = match notifier.connection().await {
        Ok(connection) => ActionWiring::Bus(connection.clone()),
        Err(error) => ActionWiring::Unavailable(error.to_string()),
    };
    let services = AgentServices {
        notifier,
        launcher,
        sound_command: None,
    };
    let network_bus = connect_system_bus().await;
    run_with_listener(
        config,
        services,
        wiring,
        network_bus,
        prebound,
        shutdown_signal(),
    )
    .await
}

/// Run the agent with explicit services and shutdown trigger. Used by the
/// integration tests and by `run_default`.
///
/// # Errors
/// The same startup failures as `run_default`.
#[cfg(test)]
pub(crate) async fn run_with<N, W, F>(
    config: AgentConfig,
    services: AgentServices<N, W>,
    wiring: ActionWiring,
    network_bus: Result<zbus::Connection, NetworkError>,
    shutdown: F,
) -> Result<(), AgentError>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
    F: Future<Output = ()>,
{
    run_with_listener(config, services, wiring, network_bus, None, shutdown).await
}

async fn run_with_listener<N, W, F>(
    config: AgentConfig,
    services: AgentServices<N, W>,
    wiring: ActionWiring,
    network_bus: Result<zbus::Connection, NetworkError>,
    prebound: Option<UnixListener>,
    shutdown: F,
) -> Result<(), AgentError>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
    F: Future<Output = ()>,
{
    let (settings_file, settings) = open_settings(&config)?;
    let clock = SystemClock;
    let link = DaemonLinkAdapter::new(LinkLimits::default());
    let (cell, mode) = build_mode(&settings_file, &link, clock);
    let retention = Arc::new(Mutex::new(RetentionPolicy::from_settings(&settings)));
    let (ingress, history) = open_history(&config, clock, Arc::clone(&retention)).await?;
    let flow = build_flow(&config, &services, clock, settings.prompt_limits());
    let sound = build_sound(&config, &services, &settings);
    let (blocklists, scheduler) = build_blocklists(&config, &link, clock)?;
    let subscribers = Subscribers::new();
    let recent = RecentDenied::new();
    let (refresh_tx, refresh_rx) = mpsc::channel::<()>(8);
    let quit = Arc::new(Notify::new());
    let ProfileWiring {
        profiles,
        rules,
        rules_lock,
    } = open_profiles(&config, &link)?;
    let core = AgentCore {
        inner: Arc::new(CoreInner {
            link: link.clone(),
            mode: Arc::clone(&mode),
            settings: settings_file,
            retention,
            cell: cell.clone(),
            flow: Arc::clone(&flow),
            clock,
            ingress: Arc::clone(&ingress),
            subscribers: Arc::clone(&subscribers),
            stats: Mutex::new(StatsSnapshot::default()),
            rules,
            rules_lock,
            profiles,
            recent: Arc::clone(&recent),
            alerts: Mutex::new(VecDeque::new()),
            blocklists: Arc::clone(&blocklists),
            launcher: Arc::clone(&services.launcher),
            quit: Arc::clone(&quit),
            tray_refresh: refresh_tx,
            sound: Arc::clone(&sound),
        }),
    };
    let silent = SilentEvents {
        ingress: Arc::clone(&ingress),
        subscribers: Arc::clone(&subscribers),
        recent,
        clock,
        sound: Arc::clone(&sound),
    };
    let gateway = build_gateway(&flow, cell.clone(), silent, &sound);
    let service = UiService::new(
        AskRule::new(gateway, clock, AskLimits::default()),
        IngestStats::new(core.clone()),
        SyncConfig::new(core.clone()),
        RecordAlert::new(core.clone()),
        link.clone(),
    );
    let (daemon_listener, ipc_listener, bound_daemon) = bind_listeners(&config, prebound)?;
    let actions = start_actions(wiring, &flow).await;
    let server = grpc::serve(daemon_listener, service, link.clone());
    let ipc_handle = ipc::serve(
        ipc_listener,
        Arc::new(Dispatcher::new(core.clone())),
        Arc::clone(&subscribers),
        IpcConfig::for_current_user(),
    );
    let flow_tick = spawn_prompt_tick(&flow);
    let pause_tick = spawn_pause_tick(&mode);
    settle_pause(&mode).await;
    log_started(&config, bound_daemon);
    #[cfg(feature = "tray")]
    let tray = super::tray::spawn_tray_task(core.clone(), refresh_rx);
    #[cfg(not(feature = "tray"))]
    drop(refresh_rx);
    let profiles_network = spawn_network_auto_switch(core.clone(), network_bus).await;
    wait_for_stop(shutdown, &quit).await;
    let handles = RunningHandles {
        ipc: ipc_handle,
        server,
        flow_tick,
        pause_tick,
        scheduler,
        #[cfg(feature = "tray")]
        tray,
        profiles_network,
        actions,
        history,
    };
    handles.shutdown(config.shutdown_grace).await;
    services.launcher.close_children();
    release_sockets(&config, bound_daemon);
    let alerts = lock(&core.inner.alerts).len();
    debug!(alerts, "informant agent stopped");
    Ok(())
}

type ProfilesOf = ProfileService<ProfilesStore, AgentRuleLink>;

struct ProfileWiring {
    profiles: Arc<ProfilesOf>,
    rules: Arc<Mutex<Vec<Rule>>>,
    rules_lock: Arc<AsyncMutex<()>>,
}

fn open_profiles(
    config: &AgentConfig,
    link: &DaemonLinkAdapter,
) -> Result<ProfileWiring, AgentError> {
    let store =
        ProfilesStore::new(&config.profiles_path).map_err(|error| AgentError::Profiles {
            path: config.profiles_path.clone(),
            reason: error.to_string(),
        })?;
    let rules = Arc::new(Mutex::new(Vec::new()));
    let rules_lock = Arc::new(AsyncMutex::new(()));
    let profile_link =
        AgentRuleLink::new(link.clone(), Arc::clone(&rules), Arc::clone(&rules_lock));
    let profiles = Arc::new(ProfileService::new(store, profile_link));
    Ok(ProfileWiring {
        profiles,
        rules,
        rules_lock,
    })
}

fn open_settings(config: &AgentConfig) -> Result<(ConfigFile, Settings), AgentError> {
    let file = ConfigFile::new(&config.config_path).map_err(|error| AgentError::Settings {
        path: config.config_path.clone(),
        reason: error.to_string(),
    })?;
    let settings = match file.load_settings_checked() {
        Ok((settings, warnings)) => {
            for warning in warnings {
                match warning {
                    ConfigWarning::UnknownMode(mode) => {
                        warn!(mode, "settings named an unknown mode; using Alert");
                    }
                    ConfigWarning::UnknownTheme(theme) => {
                        warn!(
                            theme,
                            "settings named an unknown theme; following the environment"
                        );
                    }
                    ConfigWarning::UnknownBlocklistRefresh(refresh) => {
                        warn!(
                            refresh,
                            "settings named an unknown blocklist cadence; using daily"
                        );
                    }
                    ConfigWarning::UnknownSoundTone(tone) => {
                        warn!(tone, "settings named an unknown sound tone; using chime");
                    }
                    ConfigWarning::UnknownSoundEvent(event) => {
                        warn!(event, "settings named an unknown sound event; ignoring it");
                    }
                }
            }
            settings
        }
        Err(error) => {
            warn!(%error, "cannot read settings; using defaults");
            Settings::default()
        }
    };
    Ok((file, settings))
}

fn build_mode(
    settings: &ConfigFile,
    link: &DaemonLinkAdapter,
    clock: SystemClock,
) -> (ModeCell, Arc<ModeControllerOf>) {
    let cell = ModeCell::default();
    let set_mode = SetMode::new(settings.clone(), cell.clone());
    if let Err(error) = set_mode.restore() {
        debug!(%error, "mode not restored from settings; starting in Alert mode");
    }
    let pause = PauseFiltering::new(link.clone(), settings.clone(), clock);
    let mode: Arc<ModeControllerOf> = Arc::new(ModeController::new(set_mode, pause));
    (cell, mode)
}

async fn open_history(
    config: &AgentConfig,
    clock: SystemClock,
    retention: Arc<Mutex<RetentionPolicy>>,
) -> Result<(Arc<EventIngress>, HistoryWriter), AgentError> {
    let history_path = config.history_path.clone();
    let failure = |reason: String| AgentError::History {
        path: config.history_path.clone(),
        reason,
    };
    let store = tokio::task::spawn_blocking(move || {
        SqliteStore::open(&history_path, SqliteMode::ReadWrite)
    })
    .await
    .map_err(|error| failure(error.to_string()))?
    .map_err(|error| failure(error.to_string()))?;
    let ingress = EventIngress::new();
    let writer = HistoryWriter::spawn(store, Arc::clone(&ingress), clock, retention);
    Ok((ingress, writer))
}

/// Build the shared sound gate for this agent's runtime directory.
fn build_sound<N, W>(
    config: &AgentConfig,
    services: &AgentServices<N, W>,
    settings: &Settings,
) -> Arc<SoundAlerts> {
    let sound_dir = config
        .ipc_socket
        .parent()
        .map_or_else(|| PathBuf::from("/tmp/informant"), Path::to_path_buf);
    let player = services.sound_command.as_ref().map_or_else(
        || SoundPlayer::from_env(sound_dir.clone()),
        |command| SoundPlayer::with_command(sound_dir.clone(), command.clone()),
    );
    SoundAlerts::new(SoundConfig::from_settings(settings), player)
}

/// Wire the gateway that answers `AskRule`.
///
/// The prompt tone decorates the prompt flow rather than the mode gateway, so
/// it means "a prompt was raised": a silent mode answers without a prompt and
/// plays its verdict tone instead.
fn build_gateway<N, W>(
    flow: &Arc<Flow<N, W>>,
    cell: ModeCell,
    silent: SilentEvents,
    sound: &Arc<SoundAlerts>,
) -> ModeGateway<SoundGateway<FlowGateway<N, W>>, SilentEvents>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    ModeGateway::new(
        SoundGateway {
            inner: FlowGateway(Arc::clone(flow)),
            sound: Arc::clone(sound),
        },
        cell,
        silent,
    )
}

fn build_flow<N, W>(
    config: &AgentConfig,
    services: &AgentServices<N, W>,
    clock: SystemClock,
    limits: PromptLimits,
) -> Arc<Flow<N, W>>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    Arc::new(PromptFlow::new(
        SharedNotifier(Arc::clone(&services.notifier)),
        SharedLauncher(Arc::clone(&services.launcher)),
        clock,
        limits,
        FlowConfig {
            default_decision: Decision::once(Verdict::Deny),
            utc_offset_secs: config.utc_offset_secs,
        },
    ))
}

fn build_blocklists(
    config: &AgentConfig,
    link: &DaemonLinkAdapter,
    clock: SystemClock,
) -> Result<(Arc<BlocklistControllerOf>, BlocklistScheduler), AgentError> {
    let store = BlocklistStore::new(config.blocklist_paths.clone())
        .map_err(|error| AgentError::BlocklistStore(error.to_string()))?;
    let fetcher =
        BlocklistFetcher::new().map_err(|error| AgentError::BlocklistFetch(error.to_string()))?;
    let controller: Arc<BlocklistControllerOf> = Arc::new(BlocklistController::new(
        store,
        fetcher,
        BlocklistRuleLink::new(link.clone()),
        clock,
    ));
    let scheduler = BlocklistScheduler::spawn(Arc::clone(&controller));
    Ok((controller, scheduler))
}

fn bind_listeners(
    config: &AgentConfig,
    prebound: Option<UnixListener>,
) -> Result<(UnixListener, UnixListener, bool), AgentError> {
    let (daemon_listener, bound_daemon) = if let Some(listener) = prebound {
        (listener, false)
    } else {
        let listener = grpc::bind(&config.daemon_socket).map_err(|source| AgentError::Socket {
            what: "daemon",
            source,
        })?;
        (listener, true)
    };
    let ipc_listener = match ipc::bind_private(&config.ipc_socket) {
        Ok(listener) => listener,
        Err(source) => {
            if bound_daemon {
                remove_socket(&config.daemon_socket, "daemon");
            }
            return Err(AgentError::Socket {
                what: "window IPC",
                source,
            });
        }
    };
    Ok((daemon_listener, ipc_listener, bound_daemon))
}

async fn start_actions<N, W>(wiring: ActionWiring, flow: &Arc<Flow<N, W>>) -> Option<ActionListener>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    match wiring {
        ActionWiring::Bus(connection) => {
            match ActionListener::connect(&connection, Arc::clone(flow)).await {
                Ok(listener) => Some(listener),
                Err(error) => {
                    warn!(%error, "cannot listen for notification actions; prompt buttons will not work");
                    None
                }
            }
        }
        #[cfg(test)]
        ActionWiring::Stream(stream) => Some(ActionListener::spawn(stream, Arc::clone(flow))),
        ActionWiring::Unavailable(reason) => {
            warn!(%reason, "session bus unavailable; notification actions are disabled");
            None
        }
    }
}

fn spawn_prompt_tick<N, W>(flow: &Arc<Flow<N, W>>) -> OwnedTask
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    let flow_source = Arc::clone(flow);
    spawn_periodic(PROMPT_TICK, move || {
        let flow = Arc::clone(&flow_source);
        async move { flow.on_tick().await }
    })
}

fn spawn_pause_tick(mode: &Arc<ModeControllerOf>) -> OwnedTask {
    let pause_source = Arc::clone(mode);
    spawn_periodic(PAUSE_TICK, move || {
        let mode = Arc::clone(&pause_source);
        async move {
            match mode.pause_handler().resume_if_due().await {
                Ok(true) => info!("filtering resumed after a pause"),
                Ok(false) => {}
                Err(error) => warn!(%error, "could not resume filtering after a pause"),
            }
        }
    })
}

async fn settle_pause(mode: &Arc<ModeControllerOf>) {
    match mode.pause_handler().on_startup().await {
        Ok(Startup::NotPaused) => {}
        Ok(Startup::Resumed) => {
            info!("a pause ended while the agent was stopped; filtering resumed");
        }
        Ok(Startup::Waiting { remaining_secs, .. }) => {
            info!(remaining_secs, "filtering is still paused");
        }
        Err(error) => warn!(%error, "cannot settle a pause from a previous run"),
    }
}

fn log_started(config: &AgentConfig, bound_daemon: bool) {
    let daemon_label = if bound_daemon {
        config.daemon_socket.display().to_string()
    } else {
        String::from("<socket activation>")
    };
    info!(
        daemon = %daemon_label,
        ipc = %config.ipc_socket.display(),
        "informant agent started"
    );
}

async fn wait_for_stop<F: Future<Output = ()>>(shutdown: F, quit: &Notify) {
    let mut shutdown = std::pin::pin!(shutdown);
    let mut quit_signal = std::pin::pin!(quit.notified());
    tokio::select! {
        () = &mut shutdown => {}
        () = &mut quit_signal => info!("quit requested from the tray"),
    }
}

fn release_sockets(config: &AgentConfig, bound_daemon: bool) {
    if bound_daemon {
        remove_socket(&config.daemon_socket, "daemon");
    }
    remove_socket(&config.ipc_socket, "window IPC");
}

fn remove_socket(path: &Path, what: &str) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            warn!(%error, path = %path.display(), "cannot remove the {what} socket");
        }
    }
}

impl AgentLauncher for ChildWindowLauncher {
    fn launch_monitor(&self) -> Result<(), LaunchError> {
        self.open_monitor()
    }

    fn launch_monitor_rules(&self) -> Result<(), LaunchError> {
        self.open_monitor_rules()
    }

    fn launch_control_center(&self) -> Result<(), LaunchError> {
        self.open_control_center()
    }

    fn launch_settings(&self) -> Result<(), LaunchError> {
        self.open_settings()
    }

    fn close_children(&self) {
        self.shutdown();
    }
}

async fn shutdown_signal() {
    match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(mut terminate) => {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        }
        Err(error) => {
            warn!(%error, "cannot listen for SIGTERM; stopping on SIGINT only");
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}
