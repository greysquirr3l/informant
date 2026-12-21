//! Integration tests for the assembled agent runtime.
//!
//! Each test starts `run_with` on temp-dir sockets with a fake notifier and
//! launcher, plays the daemon over the gRPC socket and a window over the IPC
//! socket, then stops the agent and checks what it left behind.

use std::error::Error;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hyper_util::rt::TokioIo;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot};
use tokio_stream::Stream;
use tokio_stream::wrappers::ReceiverStream;
use tonic::Request as TonicRequest;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

use super::config::AgentConfig;
use super::core::AgentLauncher;
use super::ports::default_verdict;
use super::runtime::{ActionWiring, AgentServices, run_with};
use crate::adapters::primary::grpc::test_support as pb;
use crate::adapters::primary::grpc::test_support::ui_client::UiClient;
use crate::adapters::primary::notification_actions::RawSignal;
use crate::adapters::secondary::blocklist_store::BlocklistPaths;
use crate::adapters::secondary::network_manager::NetworkError;
use crate::adapters::secondary::sqlite::{Mode as SqliteMode, SqliteStore};
use crate::application::ipc::{
    Envelope, NoArgs, Request, Response, SettingsUpdateDto, SnapshotDto, encode_line, mode, scope,
};
use crate::application::prompt_flow::{LaunchError, WindowLauncher};
use crate::application::prompt_notify::{
    ActionKey, NotificationId, NotificationSpec, Notifier, NotifyError,
};
use crate::application::query_events::{EventFilter, EventQuery};
use crate::domain::prompt::PromptId;
use crate::domain::value::{ProcessPath, Verdict};

type R = Result<(), Box<dyn Error>>;

#[derive(Debug)]
struct FakeNotifier {
    next_id: AtomicU32,
    shown: Mutex<Vec<(NotificationId, NotificationSpec)>>,
    closed: Mutex<Vec<NotificationId>>,
}

impl FakeNotifier {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            next_id: AtomicU32::new(42),
            shown: Mutex::new(Vec::new()),
            closed: Mutex::new(Vec::new()),
        })
    }

    fn shown_len(&self) -> usize {
        self.shown.lock().map_or(0, |shown| shown.len())
    }

    fn shown(&self) -> Result<Vec<(NotificationId, NotificationSpec)>, String> {
        self.shown
            .lock()
            .map(|shown| shown.clone())
            .map_err(|error| error.to_string())
    }

    fn closed(&self) -> Result<Vec<NotificationId>, String> {
        self.closed
            .lock()
            .map(|closed| closed.clone())
            .map_err(|error| error.to_string())
    }
}

impl Notifier for FakeNotifier {
    fn show(
        &self,
        spec: NotificationSpec,
        _replaces: Option<NotificationId>,
    ) -> impl std::future::Future<Output = Result<NotificationId, NotifyError>> + Send {
        let id = NotificationId(self.next_id.fetch_add(1, Ordering::Relaxed));
        if let Ok(mut shown) = self.shown.lock() {
            shown.push((id, spec));
        }
        std::future::ready(Ok(id))
    }

    fn close(
        &self,
        id: NotificationId,
    ) -> impl std::future::Future<Output = Result<(), NotifyError>> + Send {
        if let Ok(mut closed) = self.closed.lock() {
            closed.push(id);
        }
        std::future::ready(Ok(()))
    }

    fn supports_actions(&self) -> impl std::future::Future<Output = bool> + Send {
        std::future::ready(true)
    }
}

#[derive(Debug, Default)]
struct FakeLauncher {
    prompts: Mutex<Vec<PromptId>>,
    monitors: Mutex<u32>,
    monitor_rules: Mutex<u32>,
    control_centers: Mutex<u32>,
    settings: Mutex<u32>,
    closed: AtomicBool,
}

impl FakeLauncher {
    fn prompts(&self) -> Result<Vec<PromptId>, String> {
        self.prompts
            .lock()
            .map(|prompts| prompts.clone())
            .map_err(|error| error.to_string())
    }

    fn monitors(&self) -> Result<u32, String> {
        self.monitors
            .lock()
            .map(|count| *count)
            .map_err(|error| error.to_string())
    }

    fn settings_launches(&self) -> Result<u32, String> {
        self.settings
            .lock()
            .map(|count| *count)
            .map_err(|error| error.to_string())
    }
}

impl WindowLauncher for FakeLauncher {
    fn open_prompt(&self, id: PromptId) -> Result<(), LaunchError> {
        if let Ok(mut prompts) = self.prompts.lock() {
            prompts.push(id);
        }
        Ok(())
    }
}

impl AgentLauncher for FakeLauncher {
    fn launch_monitor(&self) -> Result<(), LaunchError> {
        if let Ok(mut count) = self.monitors.lock() {
            *count = count.saturating_add(1);
        }
        Ok(())
    }

    fn launch_monitor_rules(&self) -> Result<(), LaunchError> {
        if let Ok(mut count) = self.monitor_rules.lock() {
            *count = count.saturating_add(1);
        }
        Ok(())
    }

    fn launch_control_center(&self) -> Result<(), LaunchError> {
        if let Ok(mut count) = self.control_centers.lock() {
            *count = count.saturating_add(1);
        }
        Ok(())
    }

    fn launch_settings(&self) -> Result<(), LaunchError> {
        if let Ok(mut count) = self.settings.lock() {
            *count = count.saturating_add(1);
        }
        Ok(())
    }

    fn close_children(&self) {
        self.closed.store(true, Ordering::Relaxed);
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    config: AgentConfig,
    notifier: Arc<FakeNotifier>,
    launcher: Arc<FakeLauncher>,
    sound_log: PathBuf,
    signals: mpsc::Sender<RawSignal>,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<Result<(), super::config::AgentError>>>,
}

impl Harness {
    fn start() -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let daemon_dir = dir.path().join("daemon");
        std::fs::create_dir(&daemon_dir)?;
        let runtime_dir = dir.path().join("runtime");
        std::fs::create_dir(&runtime_dir)?;
        let config = AgentConfig {
            daemon_socket: daemon_dir.join("osui.sock"),
            ipc_socket: runtime_dir.join("informant").join("agent.sock"),
            history_path: dir.path().join("data/informant/history.db"),
            config_path: dir.path().join("config/informant/config.toml"),
            profiles_path: dir.path().join("config/informant/profiles.toml"),
            blocklist_paths: BlocklistPaths {
                metadata: dir.path().join("config/informant/blocklists.toml"),
                data_dir: dir.path().join("data/informant/blocklists"),
            },
            utc_offset_secs: 0,
            shutdown_grace: Duration::from_secs(2),
        };
        let notifier = FakeNotifier::new();
        let launcher = Arc::new(FakeLauncher::default());
        // A fake player records the WAV path it was asked to play, so no real
        // audio device is touched and counts are exact.
        let scripts = dir.path().join("scripts");
        std::fs::create_dir(&scripts)?;
        let sound_log = scripts.join("sound.log");
        let fake_player = scripts.join("fake-player");
        std::fs::write(
            &fake_player,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$1\" >> {:?}\n",
                sound_log.display().to_string()
            ),
        )?;
        std::fs::set_permissions(&fake_player, std::fs::Permissions::from_mode(0o755))?;
        let (signals, signal_rx) = mpsc::channel::<RawSignal>(16);
        let services = AgentServices {
            notifier: Arc::clone(&notifier),
            launcher: Arc::clone(&launcher),
            sound_command: Some(fake_player),
        };
        let (shutdown, shutdown_rx) = oneshot::channel::<()>();
        let stream: Pin<Box<dyn Stream<Item = RawSignal> + Send + 'static>> =
            Box::pin(ReceiverStream::new(signal_rx));
        // Integration tests stay off the host's system bus: auto-switch must
        // degrade to off without disturbing the agent.
        let network_bus = Err(NetworkError::SystemBus(
            "system bus is not opened in integration tests".to_owned(),
        ));
        let task = tokio::spawn(run_with(
            config.clone(),
            services,
            ActionWiring::Stream(stream),
            network_bus,
            async move {
                let _ = shutdown_rx.await;
            },
        ));
        Ok(Self {
            _dir: dir,
            config,
            notifier,
            launcher,
            sound_log,
            signals,
            shutdown: Some(shutdown),
            task: Some(task),
        })
    }

    fn sound_paths(&self) -> Result<Vec<String>, String> {
        match std::fs::read_to_string(&self.sound_log) {
            Ok(text) => Ok(text.lines().map(str::to_owned).collect()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error.to_string()),
        }
    }

    fn clear_sound_log(&self) -> Result<(), String> {
        match std::fs::remove_file(&self.sound_log) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }

    async fn wait_ready(&mut self) -> R {
        let start = Instant::now();
        loop {
            if self.config.daemon_socket.exists() && self.config.ipc_socket.exists() {
                return Ok(());
            }
            let finished = self
                .task
                .as_ref()
                .is_some_and(tokio::task::JoinHandle::is_finished);
            if finished {
                let task = self.task.take().ok_or("agent task missing")?;
                let outcome = task.await?;
                return Err(format!("agent exited before serving: {outcome:?}").into());
            }
            if start.elapsed() > Duration::from_secs(5) {
                return Err("agent did not bind its sockets within 5s".into());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn stop(&mut self) -> Result<Result<(), super::config::AgentError>, Box<dyn Error>> {
        if let Some(sender) = self.shutdown.take() {
            let _ = sender.send(());
        }
        let task = self.task.take().ok_or("agent task missing")?;
        match tokio::time::timeout(Duration::from_secs(5), task).await {
            Ok(joined) => Ok(joined?),
            Err(_) => Err("agent did not stop within 5s".into()),
        }
    }
}

async fn wait_until(mut check: impl FnMut() -> bool) -> R {
    let start = Instant::now();
    while !check() {
        if start.elapsed() > Duration::from_secs(5) {
            return Err("condition not reached within 5s".into());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok(())
}

async fn connect_grpc(path: &Path) -> Result<Channel, Box<dyn Error>> {
    let path = path.to_owned();
    let channel = Endpoint::try_from("http://daemon.invalid")?
        .connect_with_connector(service_fn(move |_: Uri| {
            let path = path.clone();
            async move { Ok::<_, io::Error>(TokioIo::new(UnixStream::connect(path).await?)) }
        }))
        .await?;
    Ok(channel)
}

async fn attach_daemon(
    path: &Path,
) -> Result<
    (
        mpsc::Sender<pb::NotificationReply>,
        tonic::Streaming<pb::Notification>,
    ),
    Box<dyn Error>,
> {
    let mut client = UiClient::new(connect_grpc(path).await?);
    let (tx, rx) = mpsc::channel(8);
    // The daemon's first reply is the hello (id 0), matching the protocol.
    tx.send(pb::NotificationReply::default()).await?;
    let stream = client
        .notifications(TonicRequest::new(ReceiverStream::new(rx)))
        .await?
        .into_inner();
    Ok((tx, stream))
}

fn wire_conn() -> pb::Connection {
    pb::Connection {
        protocol: "tcp".into(),
        src_ip: "192.168.1.5".into(),
        src_port: 41000,
        dst_ip: "93.184.216.34".into(),
        dst_host: "example.com".into(),
        dst_port: 443,
        user_id: 1000,
        process_id: 99,
        process_path: "/usr/bin/curl".into(),
        ..pb::Connection::default()
    }
}

fn wire_rule() -> pb::Rule {
    pb::Rule {
        name: "allow-curl".into(),
        action: "allow".into(),
        duration: "always".into(),
        enabled: true,
        operator: Some(pb::Operator {
            r#type: "simple".into(),
            operand: "process.path".into(),
            data: "/usr/bin/curl".into(),
            ..pb::Operator::default()
        }),
        ..pb::Rule::default()
    }
}

struct IpcPeer {
    rd: BufReader<OwnedReadHalf>,
    wr: OwnedWriteHalf,
    scratch: Vec<u8>,
}

impl IpcPeer {
    async fn connect(path: &Path) -> Result<Self, Box<dyn Error>> {
        let (rd, wr) = UnixStream::connect(path).await?.into_split();
        Ok(Self {
            rd: BufReader::new(rd),
            wr,
            scratch: Vec::new(),
        })
    }

    async fn request(&mut self, id: u64, body: Request) -> Result<Response, Box<dyn Error>> {
        let envelope = Envelope::new(id, body);
        encode_line(&envelope, &mut self.scratch)?;
        self.wr.write_all(&self.scratch).await?;
        self.wr.flush().await?;
        let mut line = String::new();
        let read =
            tokio::time::timeout(Duration::from_secs(3), self.rd.read_line(&mut line)).await??;
        if read == 0 {
            return Err("IPC connection closed before a reply".into());
        }
        let reply: Envelope<Response> = serde_json::from_str(&line)?;
        assert_eq!(reply.id, id);
        Ok(reply.body)
    }
}

#[tokio::test]
async fn agent_prompts_through_notifications_and_answers_ask_rule() -> R {
    let mut h = Harness::start()?;
    h.wait_ready().await?;
    let mut client = UiClient::new(connect_grpc(&h.config.daemon_socket).await?);
    let config = "{\"DefaultAction\":\"deny\"}";
    let reply = client
        .subscribe(pb::ClientConfig {
            name: "host".into(),
            config: config.into(),
            rules: vec![wire_rule()],
            ..pb::ClientConfig::default()
        })
        .await?
        .into_inner();
    assert_eq!(reply.config, config);

    let mut asker = UiClient::new(connect_grpc(&h.config.daemon_socket).await?);
    let ask = tokio::spawn(async move {
        asker
            .ask_rule(wire_conn())
            .await
            .map(tonic::Response::into_inner)
    });
    wait_until(|| h.notifier.shown_len() > 0).await?;
    let shown = h.notifier.shown()?;
    let (id, spec) = shown.first().ok_or("notification shown")?;
    assert_eq!(id.0, 42);
    assert!(
        spec.actions
            .iter()
            .any(|(key, _)| *key == ActionKey::AllowAlways),
        "prompt notification offers Allow always"
    );
    h.signals
        .send(RawSignal::Action(
            id.0,
            ActionKey::AllowAlways.as_str().to_owned(),
        ))
        .await?;

    let rule = tokio::time::timeout(Duration::from_secs(5), ask).await???;
    assert_eq!(rule.action, "allow");
    assert_eq!(rule.duration, "always");
    assert!(rule.enabled);
    assert!(rule.operator.is_some());
    assert_eq!(h.launcher.prompts()?, Vec::new());
    assert_eq!(h.launcher.monitors()?, 0);
    h.stop().await??;
    Ok(())
}

async fn ipc_snapshot(peer: &mut IpcPeer, id: u64) -> Result<SnapshotDto, Box<dyn Error>> {
    match peer.request(id, Request::snapshot()).await? {
        Response::Snapshot(snapshot) => Ok(snapshot),
        other => Err(format!("expected snapshot, got {other:?}").into()),
    }
}

async fn start_agent_with_rule_and_stats() -> Result<
    (
        Harness,
        mpsc::Sender<pb::NotificationReply>,
        tonic::Streaming<pb::Notification>,
    ),
    Box<dyn Error>,
> {
    let mut h = Harness::start()?;
    h.wait_ready().await?;
    let daemon_socket = h.config.daemon_socket.clone();
    let mut client = UiClient::new(connect_grpc(&daemon_socket).await?);
    client
        .subscribe(pb::ClientConfig {
            name: "host".into(),
            config: "{\"DefaultAction\":\"deny\"}".into(),
            rules: vec![wire_rule()],
            ..pb::ClientConfig::default()
        })
        .await?;
    let (replies, notifications) = attach_daemon(&daemon_socket).await?;
    client
        .ping(pb::PingRequest {
            id: 7,
            stats: Some(pb::Statistics {
                rules: 3,
                connections: 9,
                accepted: 7,
                dropped: 2,
                ..pb::Statistics::default()
            }),
        })
        .await?;
    Ok((h, replies, notifications))
}

async fn toggle_rule_and_settle_from_daemon(
    peer: &mut IpcPeer,
    id: u64,
    replies: &mpsc::Sender<pb::NotificationReply>,
    notifications: &mut tonic::Streaming<pb::Notification>,
) -> Result<Response, Box<dyn Error>> {
    // Disabling a rule reaches the daemon as a full ENABLE/DISABLE payload;
    // the daemon's reply is what settles the IPC request.
    let toggle = async {
        let reply = peer
            .request(
                id,
                Request::ToggleRule {
                    name: "allow-curl".into(),
                    enabled: false,
                },
            )
            .await
            .map_err(|error| -> Box<dyn Error + Send + Sync> { error.to_string().into() })?;
        Ok::<_, Box<dyn Error + Send + Sync>>(reply)
    };
    let daemon_side = async {
        let note = tokio::time::timeout(Duration::from_secs(3), notifications.message())
            .await??
            .ok_or("notification")?;
        assert_eq!(note.r#type, pb::Action::DisableRule as i32);
        let wire = note.rules.first().ok_or("rule on the wire")?;
        assert_eq!(wire.name, "allow-curl");
        assert!(
            wire.operator.is_some(),
            "ENABLE/DISABLE must carry the operator"
        );
        replies
            .send(pb::NotificationReply {
                id: note.id,
                code: 0,
                data: String::new(),
            })
            .await?;
        Ok::<_, Box<dyn Error + Send + Sync>>(())
    };
    let (reply, ()) =
        tokio::try_join!(toggle, daemon_side).map_err(|error| -> Box<dyn Error> { error })?;
    Ok(reply)
}

#[tokio::test]
async fn agent_ipc_drives_snapshot_mode_and_rule_toggle() -> R {
    let (mut h, replies, mut notifications) = start_agent_with_rule_and_stats().await?;
    let mut peer = IpcPeer::connect(&h.config.ipc_socket).await?;
    let snapshot = ipc_snapshot(&mut peer, 1).await?;
    assert_eq!(snapshot.mode, "alert");
    assert!(snapshot.daemon_online);
    assert_eq!(snapshot.counts.connections, 9);
    assert_eq!(snapshot.counts.allowed, 7);
    assert_eq!(snapshot.counts.denied, 2);
    assert_eq!(snapshot.rules, 3);
    assert!(snapshot.profile.is_none());
    assert_eq!(snapshot.pending, Vec::new());

    let mode_reply = peer
        .request(
            2,
            Request::SetMode {
                mode: mode::SILENT_DENY.into(),
            },
        )
        .await?;
    assert_eq!(mode_reply, Response::Ok);
    let snapshot = ipc_snapshot(&mut peer, 3).await?;
    assert_eq!(snapshot.mode, "silent-deny");

    let toggle_reply =
        toggle_rule_and_settle_from_daemon(&mut peer, 4, &replies, &mut notifications).await?;
    assert_eq!(toggle_reply, Response::Ok);

    // Toggling to the state it already has is a no-op: no second daemon message.
    let repeat = peer
        .request(
            5,
            Request::ToggleRule {
                name: "allow-curl".into(),
                enabled: false,
            },
        )
        .await?;
    assert_eq!(repeat, Response::Ok);
    let unexpected =
        tokio::time::timeout(Duration::from_millis(200), notifications.message()).await;
    assert!(
        unexpected.is_err(),
        "an idempotent toggle must not notify the daemon"
    );

    let rules = match peer.request(6, Request::list_rules()).await? {
        Response::Rules(list) => list.rules,
        other => return Err(format!("expected rules, got {other:?}").into()),
    };
    let rule = rules.first().ok_or("listed rule")?;
    assert_eq!(rule.name, "allow-curl");
    assert!(!rule.enabled);
    assert_eq!(rule.action, "allow");
    assert_eq!(rule.operator.kind, "simple");
    assert_eq!(rule.operator.data, "/usr/bin/curl");

    let profile = peer
        .request(
            7,
            Request::SwitchProfile {
                name: "home".into(),
            },
        )
        .await?;
    assert!(
        matches!(&profile, Response::Error { code, .. } if code == crate::application::ipc::code::NOT_FOUND),
        "{profile:?}"
    );

    h.stop().await??;
    Ok(())
}

#[tokio::test]
async fn agent_ipc_updates_settings_and_persists_them() -> R {
    use crate::adapters::secondary::config_file::ConfigFile;
    use crate::application::set_mode::{ModeSetting, ModeStore};
    use crate::application::settings::{SettingsStore, ThemeSetting};

    let mut h = Harness::start()?;
    h.wait_ready().await?;
    let mut peer = IpcPeer::connect(&h.config.ipc_socket).await?;

    let snapshot = ipc_snapshot(&mut peer, 1).await?;
    assert_eq!(snapshot.settings.prompt_timeout_secs, 30);
    assert_eq!(snapshot.settings.theme, "system");
    assert_eq!(snapshot.settings.blocklist_refresh, "daily");
    assert!(!snapshot.settings.sound_alerts);
    assert_eq!(snapshot.settings.sound_events, vec!["prompt", "denied"]);
    assert_eq!(snapshot.settings.sound_tone, "chime");

    let reply = peer
        .request(
            2,
            Request::UpdateSettings {
                settings: SettingsUpdateDto {
                    geoip_database: Some("/home/u/Geo.mmdb".into()),
                    map_home_lat: None,
                    map_home_lon: None,
                    splash: Some(false),
                    theme: Some("light".into()),
                    reduce_motion: Some(Some(true)),
                    prompt_timeout_secs: Some(45),
                    history_max_rows: Some(1_000),
                    history_max_age_days: Some(7),
                    blocklist_refresh: Some("weekly".into()),
                    sound_alerts: Some(true),
                    sound_events: Some(vec!["prompt".into(), "allowed".into()]),
                    sound_tone: Some("blip".into()),
                },
            },
        )
        .await?;
    let Response::Settings(saved) = reply else {
        return Err(format!("expected settings, got {reply:?}").into());
    };
    assert_eq!(saved.geoip_database.as_deref(), Some("/home/u/Geo.mmdb"));
    assert!(!saved.splash);
    assert_eq!(saved.theme, "light");
    assert_eq!(saved.reduce_motion, Some(true));
    assert_eq!(saved.prompt_timeout_secs, 45);
    assert_eq!(saved.history_max_rows, 1_000);
    assert_eq!(saved.history_max_age_days, 7);
    assert_eq!(saved.blocklist_refresh, "weekly");
    assert!(saved.sound_alerts);
    assert_eq!(saved.sound_events, vec!["prompt", "allowed"]);
    assert_eq!(saved.sound_tone, "blip");

    let snapshot = ipc_snapshot(&mut peer, 3).await?;
    assert_eq!(snapshot.settings, saved);

    // The agent is the single writer: the values are in config.toml and the
    // prompting mode the agent already holds is untouched.
    let file = ConfigFile::new(&h.config.config_path)?;
    let stored = file.load_settings()?;
    assert_eq!(stored.prompt_timeout_secs, 45);
    assert_eq!(stored.theme, ThemeSetting::Light);
    assert_eq!(stored.geoip_database.as_deref(), Some("/home/u/Geo.mmdb"));
    assert!(stored.sound_alerts);
    assert_eq!(stored.sound_tone.as_str(), "blip");
    assert_eq!(file.load()?.mode, ModeSetting::Alert);

    // Clearing reduce_motion removes the key; out-of-range values are refused
    // and leave the stored file alone.
    let cleared = peer
        .request(
            4,
            Request::UpdateSettings {
                settings: SettingsUpdateDto {
                    reduce_motion: Some(None),
                    ..SettingsUpdateDto::default()
                },
            },
        )
        .await?;
    assert!(
        matches!(&cleared, Response::Settings(settings) if settings.reduce_motion.is_none()),
        "{cleared:?}"
    );
    let refused = peer
        .request(
            5,
            Request::UpdateSettings {
                settings: SettingsUpdateDto {
                    prompt_timeout_secs: Some(0),
                    ..SettingsUpdateDto::default()
                },
            },
        )
        .await?;
    assert!(
        matches!(&refused, Response::Error { code, .. } if code == crate::application::ipc::code::INVALID),
        "{refused:?}"
    );
    let stored = file.load_settings()?;
    assert_eq!(stored.prompt_timeout_secs, 45);
    assert_eq!(stored.reduce_motion, None);

    h.stop().await??;
    Ok(())
}

#[tokio::test]
async fn agent_ipc_add_blocklist_defaults_cadence_from_settings() -> R {
    let mut h = Harness::start()?;
    h.wait_ready().await?;
    let mut peer = IpcPeer::connect(&h.config.ipc_socket).await?;
    let reply = peer
        .request(
            1,
            Request::UpdateSettings {
                settings: SettingsUpdateDto {
                    blocklist_refresh: Some("weekly".into()),
                    ..SettingsUpdateDto::default()
                },
            },
        )
        .await?;
    assert!(
        matches!(&reply, Response::Settings(settings) if settings.blocklist_refresh == "weekly"),
        "{reply:?}"
    );

    // An add with no cadence resolves from the live settings; an explicit
    // cadence is kept concrete.
    let added = peer
        .request(
            2,
            Request::AddBlocklist {
                name: "My List".into(),
                url: "https://example.com/list.txt".into(),
                kind: "hosts".into(),
                refresh: None,
            },
        )
        .await?;
    assert_eq!(added, Response::Ok);
    let explicit = peer
        .request(
            3,
            Request::AddBlocklist {
                name: "Hourly List".into(),
                url: "https://example.com/hourly.txt".into(),
                kind: "domains".into(),
                refresh: Some("hourly".into()),
            },
        )
        .await?;
    assert_eq!(explicit, Response::Ok);
    let Response::Blocklists(blocklists) =
        peer.request(4, Request::ListBlocklists(NoArgs {})).await?
    else {
        return Err("expected blocklists".into());
    };
    let stored = blocklists
        .subscriptions
        .iter()
        .find(|sub| sub.name == "My-List")
        .ok_or("missing blocklist")?;
    assert_eq!(stored.refresh, "weekly");
    let hourly = blocklists
        .subscriptions
        .iter()
        .find(|sub| sub.name == "Hourly-List")
        .ok_or("missing explicit blocklist")?;
    assert_eq!(hourly.refresh, "hourly");

    h.stop().await??;
    Ok(())
}

#[tokio::test]
async fn agent_ipc_opens_the_settings_window_through_the_launcher() -> R {
    let mut h = Harness::start()?;
    h.wait_ready().await?;
    let mut peer = IpcPeer::connect(&h.config.ipc_socket).await?;
    let reply = peer
        .request(
            1,
            Request::OpenWindow {
                target: "settings".into(),
            },
        )
        .await?;
    assert_eq!(reply, Response::Ok);
    assert_eq!(h.launcher.settings_launches()?, 1);
    let reply = peer
        .request(
            2,
            Request::OpenWindow {
                target: "rules".into(),
            },
        )
        .await?;
    assert_eq!(reply, Response::Ok);
    assert_eq!(h.launcher.settings_launches()?, 1);
    h.stop().await??;
    Ok(())
}

#[tokio::test]
async fn agent_allow_denied_prunes_the_recently_denied_entry() -> R {
    let (mut h, replies, mut notifications) = start_agent_with_rule_and_stats().await?;
    let mut daemon = UiClient::new(connect_grpc(&h.config.daemon_socket).await?);
    let event = pb::Event {
        connection: Some(wire_conn()),
        rule: Some(pb::Rule {
            name: "deny-curl".into(),
            action: "deny".into(),
            ..pb::Rule::default()
        }),
        unixnano: 1_700_000_000_000_000_000,
        ..pb::Event::default()
    };
    let reply = daemon
        .ping(pb::PingRequest {
            id: 9,
            stats: Some(pb::Statistics {
                rules: 1,
                connections: 1,
                dropped: 1,
                events: vec![event],
                ..pb::Statistics::default()
            }),
        })
        .await?
        .into_inner();
    assert_eq!(reply.id, 9);

    let mut peer = IpcPeer::connect(&h.config.ipc_socket).await?;
    let Response::RecentlyDenied(denied) =
        peer.request(1, Request::RecentlyDenied(NoArgs {})).await?
    else {
        return Err("expected recently denied".into());
    };
    let entry = denied.items.first().ok_or("denied entry")?;
    assert_eq!(entry.label, "curl -> example.com:443");
    let id = entry.id;

    let (allow, daemon_side) = tokio::join!(
        peer.request(
            2,
            Request::AllowDenied {
                id,
                duration: "always".into(),
            },
        ),
        async {
            let note = tokio::time::timeout(Duration::from_secs(3), notifications.message())
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| error.to_string())?
                .ok_or("notification")?;
            assert_eq!(note.r#type, pb::Action::ChangeRule as i32);
            replies
                .send(pb::NotificationReply {
                    id: note.id,
                    code: 0,
                    data: String::new(),
                })
                .await
                .map_err(|error| error.to_string())?;
            Ok::<(), Box<dyn Error>>(())
        }
    );
    assert_eq!(allow?, Response::Ok);
    daemon_side?;

    let Response::RecentlyDenied(after) =
        peer.request(3, Request::RecentlyDenied(NoArgs {})).await?
    else {
        return Err("expected recently denied".into());
    };
    assert!(
        after.items.is_empty(),
        "the allowed entry must not reappear: {after:?}"
    );
    h.stop().await??;
    Ok(())
}

#[tokio::test]
async fn agent_ipc_edits_profiles_bindings_and_auto_switch() -> R {
    let mut h = Harness::start()?;
    h.wait_ready().await?;
    let mut peer = IpcPeer::connect(&h.config.ipc_socket).await?;

    let reply = peer
        .request(
            1,
            Request::SaveProfile {
                name: "Home".into(),
                rules: vec!["allow-curl".into()],
            },
        )
        .await?;
    assert_eq!(reply, Response::Ok);

    let profiles = match peer.request(2, Request::list_profiles()).await? {
        Response::Profiles(profiles) => profiles,
        other => return Err(format!("expected profiles, got {other:?}").into()),
    };
    assert_eq!(profiles.profiles.len(), 1);
    let profile = profiles.profiles.first().ok_or("saved profile")?;
    assert_eq!(profile.name, "Home");
    assert_eq!(profile.rules, vec!["allow-curl".to_owned()]);
    assert!(!profile.active);
    assert!(!profiles.auto_switch);
    assert_eq!(profiles.bindings, Vec::new());

    let reply = peer
        .request(
            3,
            Request::SetNetworkBinding {
                connection_id: "HomeWiFi".into(),
                profile: "Home".into(),
            },
        )
        .await?;
    assert_eq!(reply, Response::Ok);
    let reply = peer
        .request(4, Request::SetAutoSwitch { enabled: true })
        .await?;
    assert_eq!(reply, Response::Ok);

    let profiles = match peer.request(5, Request::list_profiles()).await? {
        Response::Profiles(profiles) => profiles,
        other => return Err(format!("expected profiles, got {other:?}").into()),
    };
    assert!(profiles.auto_switch);
    let binding = profiles.bindings.first().ok_or("binding")?;
    assert_eq!(binding.connection_id, "HomeWiFi");
    assert_eq!(binding.profile, "Home");

    let reply = peer
        .request(
            6,
            Request::RemoveNetworkBinding {
                connection_id: "HomeWiFi".into(),
            },
        )
        .await?;
    assert_eq!(reply, Response::Ok);
    let reply = peer
        .request(
            7,
            Request::DeleteProfile {
                name: "Home".into(),
            },
        )
        .await?;
    assert_eq!(reply, Response::Ok);
    let profiles = match peer.request(8, Request::list_profiles()).await? {
        Response::Profiles(profiles) => profiles,
        other => return Err(format!("expected profiles, got {other:?}").into()),
    };
    assert_eq!(profiles.profiles, Vec::new());
    assert_eq!(profiles.bindings, Vec::new());

    h.stop().await??;
    Ok(())
}

#[tokio::test]
async fn agent_ipc_reads_and_answers_a_prompt() -> R {
    let mut h = Harness::start()?;
    h.wait_ready().await?;
    let mut client = UiClient::new(connect_grpc(&h.config.daemon_socket).await?);
    client
        .subscribe(pb::ClientConfig {
            name: "host".into(),
            config: "{\"DefaultAction\":\"deny\"}".into(),
            rules: vec![wire_rule()],
            ..pb::ClientConfig::default()
        })
        .await?;
    let mut asker = UiClient::new(connect_grpc(&h.config.daemon_socket).await?);
    let ask = tokio::spawn(async move {
        asker
            .ask_rule(wire_conn())
            .await
            .map(tonic::Response::into_inner)
    });
    wait_until(|| h.notifier.shown_len() > 0).await?;

    let mut peer = IpcPeer::connect(&h.config.ipc_socket).await?;
    let snapshot = match peer.request(1, Request::snapshot()).await? {
        Response::Snapshot(snapshot) => snapshot,
        other => return Err(format!("expected snapshot, got {other:?}").into()),
    };
    let pending = snapshot.pending.first().ok_or("pending prompt")?;
    let prompt_id = pending.prompt_id;
    assert_ne!(pending.process, "");
    assert!(
        pending.destination.contains("example.com"),
        "{}",
        pending.destination
    );

    let view = match peer.request(2, Request::prompt_view(prompt_id)).await? {
        Response::PromptView(view) => view,
        other => return Err(format!("expected prompt view, got {other:?}").into()),
    };
    assert_eq!(view.prompt_id, prompt_id);
    assert!(
        view.destination.contains("example.com"),
        "{}",
        view.destination
    );

    let answer = Request::AnswerPrompt {
        prompt_id,
        scope: scope::PROCESS_AND_HOST.into(),
        verdict: "allow".into(),
        duration: "always".into(),
    };
    assert_eq!(peer.request(3, answer.clone()).await?, Response::Ok);
    let rule = tokio::time::timeout(Duration::from_secs(5), ask).await???;
    assert_eq!(rule.action, "allow");
    assert_eq!(rule.duration, "always");
    assert!(rule.operator.is_some());

    // Answering again is idempotent: Ok, and the notification is closed once.
    assert_eq!(peer.request(4, answer).await?, Response::Ok);
    let closed = h.notifier.closed()?;
    assert_eq!(closed.len(), 1);
    assert_eq!(closed.first().map(|id| id.0), Some(42));

    h.stop().await??;
    Ok(())
}

#[tokio::test]
async fn stopping_the_agent_releases_sockets_and_flushes_history() -> R {
    let mut h = Harness::start()?;
    h.wait_ready().await?;
    let daemon_socket = h.config.daemon_socket.clone();
    let ipc_socket = h.config.ipc_socket.clone();
    let history_path = h.config.history_path.clone();
    let launcher = Arc::clone(&h.launcher);
    let mut client = UiClient::new(connect_grpc(&daemon_socket).await?);
    let event = pb::Event {
        connection: Some(wire_conn()),
        rule: Some(pb::Rule {
            name: "allow-curl".into(),
            action: "allow".into(),
            ..pb::Rule::default()
        }),
        unixnano: 1_700_000_000_000_000_000,
        ..pb::Event::default()
    };
    let reply = client
        .ping(pb::PingRequest {
            id: 5,
            stats: Some(pb::Statistics {
                rules: 1,
                connections: 1,
                accepted: 1,
                events: vec![event],
                ..pb::Statistics::default()
            }),
        })
        .await?
        .into_inner();
    assert_eq!(reply.id, 5);

    h.stop().await??;
    assert!(
        !daemon_socket.exists(),
        "daemon socket file was not removed"
    );
    assert!(
        !ipc_socket.exists(),
        "window IPC socket file was not removed"
    );
    assert!(
        UnixStream::connect(&daemon_socket).await.is_err(),
        "daemon socket still answers after shutdown"
    );
    assert!(
        UnixStream::connect(&ipc_socket).await.is_err(),
        "window IPC socket still answers after shutdown"
    );
    assert!(
        launcher.closed.load(Ordering::Relaxed),
        "child windows were not closed on shutdown"
    );

    let store = SqliteStore::open(&history_path, SqliteMode::ReadOnly)?;
    let page = store.page(&EventFilter::default(), None, 10)?;
    assert_eq!(page.rows.len(), 1);
    let stored = page.rows.first().ok_or("stored event")?;
    assert_eq!(
        stored.row.process.as_ref().map(ProcessPath::as_str),
        Some("/usr/bin/curl")
    );
    assert_eq!(stored.row.verdict, Verdict::Allow);
    assert_eq!(stored.row.timestamp_nanos, 1_700_000_000_000_000_000);
    assert_eq!(
        stored
            .rule
            .as_ref()
            .map(crate::domain::value::RuleName::as_str),
        Some("allow-curl")
    );
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end flow covers enable, prompt, disable and silence in order"
)]
async fn agent_plays_prompt_sound_once_when_enabled_and_none_when_disabled() -> R {
    let mut h = Harness::start()?;
    h.wait_ready().await?;
    let mut peer = IpcPeer::connect(&h.config.ipc_socket).await?;
    let enabled = peer
        .request(
            1,
            Request::UpdateSettings {
                settings: SettingsUpdateDto {
                    sound_alerts: Some(true),
                    ..SettingsUpdateDto::default()
                },
            },
        )
        .await?;
    assert!(
        matches!(&enabled, Response::Settings(settings) if settings.sound_alerts),
        "{enabled:?}"
    );

    let mut client = UiClient::new(connect_grpc(&h.config.daemon_socket).await?);
    client
        .subscribe(pb::ClientConfig {
            name: "host".into(),
            config: "{\"DefaultAction\":\"deny\"}".into(),
            rules: vec![wire_rule()],
            ..pb::ClientConfig::default()
        })
        .await?;
    let mut asker = UiClient::new(connect_grpc(&h.config.daemon_socket).await?);
    let ask = tokio::spawn(async move {
        asker
            .ask_rule(wire_conn())
            .await
            .map(tonic::Response::into_inner)
    });
    wait_until(|| h.notifier.shown_len() > 0).await?;
    wait_until(|| h.sound_paths().is_ok_and(|paths| !paths.is_empty())).await?;
    let shown = h.notifier.shown()?;
    let (id, _) = shown.first().ok_or("notification shown")?;
    h.signals
        .send(RawSignal::Action(
            id.0,
            ActionKey::AllowAlways.as_str().to_owned(),
        ))
        .await?;
    let _ = tokio::time::timeout(Duration::from_secs(5), ask).await???;
    let paths = h
        .sound_paths()
        .map_err(|e| -> Box<dyn Error> { e.into() })?;
    assert_eq!(
        paths.len(),
        1,
        "expected exactly one prompt sound: {paths:?}"
    );
    let wav = paths.first().ok_or("sound path")?;
    assert!(wav.ends_with("sound-chime.wav"), "{wav}");
    let sound_dir = h
        .config
        .ipc_socket
        .parent()
        .ok_or("runtime informant dir")?;
    assert_eq!(Path::new(wav), sound_dir.join("sound-chime.wav"));
    assert!(Path::new(wav).exists());

    // Turning sounds off through the same IPC key silences the next prompt.
    let disabled = peer
        .request(
            2,
            Request::UpdateSettings {
                settings: SettingsUpdateDto {
                    sound_alerts: Some(false),
                    ..SettingsUpdateDto::default()
                },
            },
        )
        .await?;
    assert!(
        matches!(&disabled, Response::Settings(settings) if !settings.sound_alerts),
        "{disabled:?}"
    );
    h.clear_sound_log()
        .map_err(|e| -> Box<dyn Error> { e.into() })?;
    let mut asker = UiClient::new(connect_grpc(&h.config.daemon_socket).await?);
    let ask = tokio::spawn(async move {
        asker
            .ask_rule(wire_conn())
            .await
            .map(tonic::Response::into_inner)
    });
    wait_until(|| h.notifier.shown_len() > 1).await?;
    let shown = h.notifier.shown()?;
    let (id, _) = shown.last().ok_or("second notification")?;
    h.signals
        .send(RawSignal::Action(
            id.0,
            ActionKey::AllowAlways.as_str().to_owned(),
        ))
        .await?;
    let _ = tokio::time::timeout(Duration::from_secs(5), ask).await???;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let paths = h
        .sound_paths()
        .map_err(|e| -> Box<dyn Error> { e.into() })?;
    assert!(
        paths.is_empty(),
        "disabled sounds must stay silent: {paths:?}"
    );
    h.stop().await??;
    Ok(())
}

#[tokio::test]
async fn agent_plays_one_denied_sound_per_burst_and_honours_event_selection() -> R {
    let mut h = Harness::start()?;
    h.wait_ready().await?;
    let mut peer = IpcPeer::connect(&h.config.ipc_socket).await?;
    let reply = peer
        .request(
            1,
            Request::UpdateSettings {
                settings: SettingsUpdateDto {
                    sound_alerts: Some(true),
                    sound_events: Some(vec!["denied".into()]),
                    sound_tone: Some("blip".into()),
                    ..SettingsUpdateDto::default()
                },
            },
        )
        .await?;
    assert!(
        matches!(&reply, Response::Settings(settings) if settings.sound_tone == "blip" && settings.sound_events == ["denied"]),
        "{reply:?}"
    );
    let mut client = UiClient::new(connect_grpc(&h.config.daemon_socket).await?);
    let denied_event = || pb::Event {
        connection: Some(wire_conn()),
        rule: Some(pb::Rule {
            name: "deny-curl".into(),
            action: "deny".into(),
            ..pb::Rule::default()
        }),
        unixnano: 1_700_000_000_000_000_000,
        ..pb::Event::default()
    };
    client
        .ping(pb::PingRequest {
            id: 5,
            stats: Some(pb::Statistics {
                rules: 1,
                connections: 2,
                dropped: 2,
                events: vec![denied_event(), denied_event()],
                ..pb::Statistics::default()
            }),
        })
        .await?;
    wait_until(|| h.sound_paths().is_ok_and(|paths| !paths.is_empty())).await?;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let paths = h
        .sound_paths()
        .map_err(|e| -> Box<dyn Error> { e.into() })?;
    assert_eq!(paths.len(), 1, "a burst must play one sound: {paths:?}");
    assert!(
        paths
            .first()
            .is_some_and(|path| path.ends_with("sound-blip.wav")),
        "{paths:?}"
    );

    // Allowed sounds are off by default, and an event outside sound_events
    // stays silent even with alerts on.
    h.clear_sound_log()
        .map_err(|e| -> Box<dyn Error> { e.into() })?;
    let allowed_event = pb::Event {
        connection: Some(wire_conn()),
        rule: Some(pb::Rule {
            name: "allow-curl".into(),
            action: "allow".into(),
            ..pb::Rule::default()
        }),
        unixnano: 1_700_000_001_000_000_000,
        ..pb::Event::default()
    };
    client
        .ping(pb::PingRequest {
            id: 6,
            stats: Some(pb::Statistics {
                rules: 1,
                connections: 1,
                accepted: 1,
                events: vec![allowed_event],
                ..pb::Statistics::default()
            }),
        })
        .await?;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let paths = h
        .sound_paths()
        .map_err(|e| -> Box<dyn Error> { e.into() })?;
    assert!(paths.is_empty(), "allowed must not sound here: {paths:?}");
    h.stop().await??;
    Ok(())
}

/// A silent mode answers without raising a prompt, so the prompt tone must
/// stay silent and the verdict tone must play instead.
#[tokio::test]
async fn silent_mode_never_plays_the_prompt_tone() -> R {
    let mut h = Harness::start()?;
    h.wait_ready().await?;
    let mut peer = IpcPeer::connect(&h.config.ipc_socket).await?;
    let reply = peer
        .request(
            1,
            Request::UpdateSettings {
                settings: SettingsUpdateDto {
                    sound_alerts: Some(true),
                    sound_events: Some(vec!["prompt".into()]),
                    ..SettingsUpdateDto::default()
                },
            },
        )
        .await?;
    assert!(
        matches!(&reply, Response::Settings(settings) if settings.sound_events == ["prompt"]),
        "{reply:?}"
    );
    let mode_reply = peer
        .request(
            2,
            Request::SetMode {
                mode: mode::SILENT_DENY.into(),
            },
        )
        .await?;
    assert_eq!(mode_reply, Response::Ok);

    let mut client = UiClient::new(connect_grpc(&h.config.daemon_socket).await?);
    client
        .subscribe(pb::ClientConfig {
            name: "host".into(),
            config: "{\"DefaultAction\":\"deny\"}".into(),
            rules: vec![wire_rule()],
            ..pb::ClientConfig::default()
        })
        .await?;
    let mut asker = UiClient::new(connect_grpc(&h.config.daemon_socket).await?);
    let _ = asker
        .ask_rule(wire_conn())
        .await
        .map(tonic::Response::into_inner)?;
    assert_eq!(h.notifier.shown_len(), 0, "silent deny raises no prompt");
    tokio::time::sleep(Duration::from_millis(150)).await;
    let paths = h
        .sound_paths()
        .map_err(|e| -> Box<dyn Error> { e.into() })?;
    assert!(
        paths.is_empty(),
        "no prompt was raised, so no prompt tone: {paths:?}"
    );

    // The same silent decision plays its verdict tone once the event is on.
    let reply = peer
        .request(
            3,
            Request::UpdateSettings {
                settings: SettingsUpdateDto {
                    sound_events: Some(vec!["denied".into()]),
                    ..SettingsUpdateDto::default()
                },
            },
        )
        .await?;
    assert!(matches!(&reply, Response::Settings(_)), "{reply:?}");
    let mut asker = UiClient::new(connect_grpc(&h.config.daemon_socket).await?);
    let _ = asker
        .ask_rule(wire_conn())
        .await
        .map(tonic::Response::into_inner)?;
    wait_until(|| h.sound_paths().is_ok_and(|paths| !paths.is_empty())).await?;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let paths = h
        .sound_paths()
        .map_err(|e| -> Box<dyn Error> { e.into() })?;
    assert_eq!(paths.len(), 1, "one verdict tone: {paths:?}");
    assert!(
        paths
            .first()
            .is_some_and(|path| path.ends_with("sound-chime.wav")),
        "{paths:?}"
    );
    h.stop().await??;
    Ok(())
}

#[test]
fn default_verdict_reads_the_daemons_default_action() {
    assert_eq!(
        default_verdict(r#"{"DefaultAction":"allow"}"#),
        Verdict::Allow
    );
    assert_eq!(
        default_verdict(r#"{"defaultAction":"deny"}"#),
        Verdict::Deny
    );
    assert_eq!(default_verdict("not json"), Verdict::Deny);
    assert_eq!(default_verdict("{}"), Verdict::Deny);
    assert_eq!(
        default_verdict(r#"{"DefaultAction":"nonsense"}"#),
        Verdict::Deny
    );
}
