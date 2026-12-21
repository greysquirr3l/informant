//! End-to-end tests over temp-dir sockets.

use std::collections::BTreeSet;
use std::fs;
use std::future::{Future, ready};
use std::io;
use std::num::NonZeroU32;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use super::{IpcConfig, IpcHandle, MAX_CONNECTIONS, Subscribers, bind_private, serve, socket_path};
use crate::adapters::secondary::agent_client::AgentClient;
use crate::application::blocklist_manage::NewBlocklist;
use crate::application::ipc::{
    BlocklistDto, BlocklistsDto, DeniedDto, DeniedListDto, Envelope, EventDto, ProfilesDto,
    Request, Response, RuleDto, RuleListDto, SettingsDto, SnapshotDto, code,
};
use crate::application::ipc_commands::{
    BlocklistAdmin, BlocklistCommands, BlocklistQuery, CommandError, DeniedCommands, Dispatcher,
    ModeCommands, ProfileCommands, ProfileEditor, ProfileListSource, ProfileNetworkAdmin,
    PromptCommands, PromptViewSource, RuleCommands, RuleListSource, SettingsCommands,
    SnapshotSource, WindowCommands,
};
use crate::application::ipc_parse::WindowTarget;
use crate::application::set_mode::ModeSetting;
use crate::application::settings::{Settings, SettingsPatch};
use crate::domain::blocklist::SubscriptionName;
use crate::domain::profile::ProfileName;
use crate::domain::prompt::{Decision, Mode, PromptId};
use crate::domain::rule::Rule;
use crate::domain::value::{RuleDuration, RuleName};

type R = Result<(), Box<dyn std::error::Error>>;

#[derive(Debug, Default)]
struct Counters {
    answers: AtomicUsize,
    modes: AtomicUsize,
    settings: AtomicUsize,
}

#[derive(Debug, Clone, Default)]
struct Fake(Arc<Counters>);

impl PromptCommands for Fake {
    fn answer(
        &self,
        _id: PromptId,
        _decision: Decision,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        self.0.answers.fetch_add(1, Ordering::SeqCst);
        ready(Ok(()))
    }
}

impl ModeCommands for Fake {
    fn set_mode(&self, _mode: Mode) -> impl Future<Output = Result<(), CommandError>> + Send {
        self.0.modes.fetch_add(1, Ordering::SeqCst);
        ready(Ok(()))
    }

    fn pause_filtering(
        &self,
        _minutes: NonZeroU32,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        ready(Err(CommandError::Unavailable("daemon offline".into())))
    }

    fn resume_filtering(&self) -> impl Future<Output = Result<(), CommandError>> + Send {
        ready(Err(CommandError::Unavailable("daemon offline".into())))
    }
}

impl SettingsCommands for Fake {
    fn update_settings(
        &self,
        patch: SettingsPatch,
    ) -> impl Future<Output = Result<SettingsDto, CommandError>> + Send {
        self.0.settings.fetch_add(1, Ordering::SeqCst);
        ready(
            Settings::default()
                .with_patch(&patch)
                .map(|settings| settings.to_dto(ModeSetting::Alert, false))
                .map_err(|error| CommandError::Failed(error.to_string())),
        )
    }
}

impl RuleCommands for Fake {
    fn toggle(
        &self,
        _name: RuleName,
        _enabled: bool,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        ready(Ok(()))
    }

    fn save(&self, _rule: Rule) -> impl Future<Output = Result<(), CommandError>> + Send {
        ready(Ok(()))
    }

    fn delete(&self, _name: RuleName) -> impl Future<Output = Result<(), CommandError>> + Send {
        ready(Ok(()))
    }
}

impl ProfileCommands for Fake {
    fn switch(&self, _name: ProfileName) -> impl Future<Output = Result<(), CommandError>> + Send {
        ready(Ok(()))
    }
}

impl ProfileListSource for Fake {
    fn profiles(&self) -> impl Future<Output = Result<ProfilesDto, CommandError>> + Send {
        ready(Ok(ProfilesDto::default()))
    }
}

impl ProfileEditor for Fake {
    fn save_profile(
        &self,
        _name: ProfileName,
        _rules: BTreeSet<RuleName>,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        ready(Ok(()))
    }

    fn delete_profile(
        &self,
        _name: ProfileName,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        ready(Ok(()))
    }
}

impl ProfileNetworkAdmin for Fake {
    fn set_network_binding(
        &self,
        _connection_id: String,
        _profile: ProfileName,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        ready(Ok(()))
    }

    fn remove_network_binding(
        &self,
        _connection_id: String,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        ready(Ok(()))
    }

    fn set_auto_switch(
        &self,
        _enabled: bool,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        ready(Ok(()))
    }
}

impl BlocklistCommands for Fake {
    fn refresh(
        &self,
        _name: SubscriptionName,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        ready(Ok(()))
    }
}

impl BlocklistQuery for Fake {
    fn blocklists(&self) -> impl Future<Output = Result<BlocklistsDto, CommandError>> + Send {
        ready(Ok(BlocklistsDto {
            subscriptions: vec![BlocklistDto {
                name: "My-List".into(),
                url: "https://example.com/list.txt".into(),
                kind: "hosts".into(),
                refresh: "daily".into(),
                last_fetched: None,
                entry_count: 0,
                enabled: false,
            }],
            suggestions: Vec::new(),
        }))
    }
}

impl BlocklistAdmin for Fake {
    fn set_blocklist_enabled(
        &self,
        _name: SubscriptionName,
        _enabled: bool,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        ready(Ok(()))
    }

    fn add_blocklist(
        &self,
        _entry: NewBlocklist,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        ready(Ok(()))
    }
}

impl SnapshotSource for Fake {
    fn snapshot(&self) -> impl Future<Output = SnapshotDto> + Send {
        ready(SnapshotDto {
            mode: "alert".into(),
            daemon_online: true,
            ..SnapshotDto::default()
        })
    }
}

impl RuleListSource for Fake {
    fn list_rules(&self) -> impl Future<Output = Result<Vec<RuleDto>, CommandError>> + Send {
        ready(Ok(Vec::new()))
    }
}

impl PromptViewSource for Fake {
    fn prompt_view(
        &self,
        _id: PromptId,
    ) -> impl Future<Output = Result<crate::domain::prompt::PromptView, CommandError>> + Send {
        ready(Err(CommandError::NotFound("prompt".into())))
    }
}

impl DeniedCommands for Fake {
    fn recently_denied(&self) -> impl Future<Output = Result<DeniedListDto, CommandError>> + Send {
        ready(Ok(DeniedListDto {
            items: vec![DeniedDto {
                id: 7,
                label: "curl -> example.com:443".into(),
            }],
        }))
    }

    fn allow_denied(
        &self,
        _id: u64,
        _duration: RuleDuration,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        ready(Ok(()))
    }
}

impl WindowCommands for Fake {
    fn open_window(
        &self,
        _target: WindowTarget,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        ready(Ok(()))
    }
}

struct Harness {
    _dir: TempDir,
    path: PathBuf,
    handle: IpcHandle,
    fake: Fake,
    subs: Arc<Subscribers>,
}

fn my_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn start(agent_uid: u32, subs: Arc<Subscribers>) -> Result<Harness, Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = socket_path(dir.path());
    let listener = bind_private(&path)?;
    let fake = Fake::default();
    let config = IpcConfig {
        agent_uid,
        ..IpcConfig::for_current_user()
    };
    assert_eq!(config.max_connections, MAX_CONNECTIONS);
    let handle = serve(
        listener,
        Arc::new(Dispatcher::new(fake.clone())),
        Arc::clone(&subs),
        config,
    );
    Ok(Harness {
        _dir: dir,
        path,
        handle,
        fake,
        subs,
    })
}

fn start_default() -> Result<Harness, Box<dyn std::error::Error>> {
    start(my_uid(), Subscribers::new())
}

struct Peer {
    rd: BufReader<OwnedReadHalf>,
    wr: OwnedWriteHalf,
}

impl Peer {
    async fn connect(h: &Harness) -> io::Result<Self> {
        let (rd, wr) = UnixStream::connect(&h.path).await?.into_split();
        Ok(Self {
            rd: BufReader::new(rd),
            wr,
        })
    }

    async fn send(&mut self, line: &str) -> io::Result<()> {
        self.wr.write_all(line.as_bytes()).await?;
        self.wr.write_all(b"\n").await
    }

    /// Next reply, or `None` at end of stream.
    async fn recv(&mut self) -> io::Result<Option<Envelope<Response>>> {
        let mut text = String::new();
        let read = tokio::time::timeout(Duration::from_secs(3), self.rd.read_line(&mut text))
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
        if read == 0 {
            return Ok(None);
        }
        Ok(Some(serde_json::from_str(&text)?))
    }

    async fn next_reply(&mut self) -> Result<Envelope<Response>, Box<dyn std::error::Error>> {
        self.recv().await?.ok_or_else(|| "connection ended".into())
    }
}

fn is_error(env: &Envelope<Response>, want: &str) -> bool {
    matches!(&env.body, Response::Error { code, .. } if code == want)
}

#[tokio::test]
async fn directory_is_private_and_socket_is_0600() -> R {
    let h = start_default()?;
    let sock = fs::metadata(&h.path)?.mode() & 0o777;
    let dir = fs::metadata(h.path.parent().ok_or("no parent")?)?.mode() & 0o777;
    assert_eq!(sock, 0o600);
    assert_eq!(dir, 0o700);
    Ok(())
}

#[tokio::test]
async fn malformed_json_gets_an_error_and_the_connection_survives() -> R {
    let h = start_default()?;
    let mut peer = Peer::connect(&h).await?;
    peer.send("{not json").await?;
    assert!(is_error(&peer.next_reply().await?, code::MALFORMED));
    peer.send(r#"{"v":1,"id":2,"body":{"type":"snapshot"}}"#)
        .await?;
    let reply = peer.next_reply().await?;
    assert_eq!(reply.id, 2);
    assert!(matches!(reply.body, Response::Snapshot(_)));
    Ok(())
}

#[tokio::test]
async fn list_rules_is_dispatched_and_answered_as_a_rule_list() -> R {
    let h = start_default()?;
    let mut peer = Peer::connect(&h).await?;
    peer.send(r#"{"v":1,"id":3,"body":{"type":"list_rules"}}"#)
        .await?;
    let reply = peer.next_reply().await?;
    assert_eq!(reply.id, 3);
    assert_eq!(reply.body, Response::Rules(RuleListDto::default()));
    Ok(())
}

#[tokio::test]
async fn unknown_variant_and_unknown_field_are_rejected_with_the_id() -> R {
    let h = start_default()?;
    let mut peer = Peer::connect(&h).await?;
    peer.send(r#"{"v":1,"id":5,"body":{"type":"format_disk"}}"#)
        .await?;
    let reply = peer.next_reply().await?;
    assert_eq!(reply.id, 5);
    assert!(is_error(&reply, code::MALFORMED));
    peer.send(r#"{"v":1,"id":6,"body":{"type":"snapshot","extra":true}}"#)
        .await?;
    let reply = peer.next_reply().await?;
    assert_eq!(reply.id, 6);
    assert!(is_error(&reply, code::MALFORMED));
    Ok(())
}

#[tokio::test]
async fn wrong_version_is_refused() -> R {
    let h = start_default()?;
    let mut peer = Peer::connect(&h).await?;
    peer.send(r#"{"v":9,"id":1,"body":{"type":"snapshot"}}"#)
        .await?;
    assert!(is_error(
        &peer.next_reply().await?,
        code::UNSUPPORTED_VERSION
    ));
    Ok(())
}

#[tokio::test]
async fn over_long_line_is_rejected_and_the_connection_closed() -> R {
    let h = start_default()?;
    let mut peer = Peer::connect(&h).await?;
    let huge = "a".repeat(70_000);
    // The server may close before reading it all; that is the point.
    let _ = peer.send(&huge).await;
    let mut ended = false;
    for _ in 0..4 {
        match peer.recv().await {
            Ok(Some(reply)) => assert!(is_error(&reply, code::TOO_LARGE)),
            Err(e) if e.kind() == io::ErrorKind::TimedOut => return Err(e.into()),
            Ok(None) | Err(_) => {
                ended = true;
                break;
            }
        }
    }
    assert!(ended, "connection stayed open after an over-long line");
    let mut fresh = Peer::connect(&h).await?;
    fresh
        .send(r#"{"v":1,"id":1,"body":{"type":"snapshot"}}"#)
        .await?;
    assert!(matches!(
        fresh.next_reply().await?.body,
        Response::Snapshot(_)
    ));
    Ok(())
}

#[tokio::test]
async fn repeated_request_id_executes_once_and_replays() -> R {
    let h = start_default()?;
    let mut peer = Peer::connect(&h).await?;
    let line = r#"{"v":1,"id":10,"body":{"type":"answer_prompt","prompt_id":3,"scope":"process-any","verdict":"allow","duration":"once"}}"#;
    peer.send(line).await?;
    peer.send(line).await?;
    assert_eq!(peer.next_reply().await?.body, Response::Ok);
    assert_eq!(peer.next_reply().await?.body, Response::Ok);
    assert_eq!(h.fake.0.answers.load(Ordering::SeqCst), 1);

    let other = r#"{"v":1,"id":10,"body":{"type":"answer_prompt","prompt_id":4,"scope":"process-any","verdict":"deny","duration":"once"}}"#;
    peer.send(other).await?;
    assert!(is_error(&peer.next_reply().await?, code::INVALID));
    assert_eq!(h.fake.0.answers.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn invalid_dto_strings_yield_invalid_and_run_nothing() -> R {
    let h = start_default()?;
    let mut peer = Peer::connect(&h).await?;
    peer.send(r#"{"v":1,"id":1,"body":{"type":"answer_prompt","prompt_id":3,"scope":"process-any","verdict":"maybe","duration":"once"}}"#)
        .await?;
    assert!(is_error(&peer.next_reply().await?, code::INVALID));
    peer.send(r#"{"v":1,"id":2,"body":{"type":"set_mode","mode":"chaos"}}"#)
        .await?;
    assert!(is_error(&peer.next_reply().await?, code::INVALID));
    assert_eq!(h.fake.0.answers.load(Ordering::SeqCst), 0);
    assert_eq!(h.fake.0.modes.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn settings_snapshot_and_update_work_over_the_socket() -> R {
    let h = start_default()?;
    let mut peer = Peer::connect(&h).await?;
    peer.send(r#"{"v":1,"id":1,"body":{"type":"snapshot"}}"#)
        .await?;
    match peer.next_reply().await?.body {
        Response::Snapshot(snapshot) => {
            assert_eq!(snapshot.settings.prompt_timeout_secs, 30);
            assert_eq!(snapshot.settings.theme, "system");
        }
        other => return Err(format!("expected a snapshot, got {other:?}").into()),
    }
    peer.send(
        r#"{"v":1,"id":2,"body":{"type":"update_settings","settings":{"prompt_timeout_secs":45,"theme":"light","reduce_motion":true}}}"#,
    )
    .await?;
    match peer.next_reply().await?.body {
        Response::Settings(settings) => {
            assert_eq!(settings.prompt_timeout_secs, 45);
            assert_eq!(settings.theme, "light");
            assert_eq!(settings.reduce_motion, Some(true));
        }
        other => return Err(format!("expected settings, got {other:?}").into()),
    }
    assert_eq!(h.fake.0.settings.load(Ordering::SeqCst), 1);
    for (id, body) in [
        (
            3,
            r#"{"type":"update_settings","settings":{"prompt_timeout_secs":0}}"#,
        ),
        (
            4,
            r#"{"type":"update_settings","settings":{"theme":"sepia"}}"#,
        ),
        (
            5,
            r#"{"type":"update_settings","settings":{"history_max_rows":0}}"#,
        ),
        (6, r#"{"type":"update_settings","settings":{}}"#),
        (
            7,
            r#"{"type":"update_settings","settings":{"blocklist_refresh":"often"}}"#,
        ),
    ] {
        peer.send(&format!(r#"{{"v":1,"id":{id},"body":{body}}}"#))
            .await?;
        assert!(is_error(&peer.next_reply().await?, code::INVALID), "{body}");
    }
    // `mode` and `resume_filtering_at` are not update fields: the wire shape
    // refuses them before the dispatcher runs.
    for (id, body) in [
        (
            8,
            r#"{"type":"update_settings","settings":{"mode":"alert"}}"#,
        ),
        (
            9,
            r#"{"type":"update_settings","settings":{"resume_filtering_at":1}}"#,
        ),
    ] {
        peer.send(&format!(r#"{{"v":1,"id":{id},"body":{body}}}"#))
            .await?;
        assert!(
            is_error(&peer.next_reply().await?, code::MALFORMED),
            "{body}"
        );
    }
    assert_eq!(h.fake.0.settings.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn port_errors_map_to_codes() -> R {
    let h = start_default()?;
    let mut peer = Peer::connect(&h).await?;
    peer.send(r#"{"v":1,"id":1,"body":{"type":"pause_filtering","minutes":5}}"#)
        .await?;
    assert!(is_error(&peer.next_reply().await?, code::UNAVAILABLE));
    Ok(())
}

fn sample_event(n: i64) -> EventDto {
    EventDto {
        time_nanos: n,
        process: "/usr/bin/curl".into(),
        destination: "example.org".into(),
        port: 443,
        protocol: "tcp".into(),
        verdict: "allow".into(),
        rule: None,
    }
}

#[tokio::test]
async fn slow_subscriber_gets_resync_and_is_dropped() -> R {
    let h = start_default()?;
    let mut peer = Peer::connect(&h).await?;
    peer.send(r#"{"v":1,"id":1,"body":{"type":"subscribe_events"}}"#)
        .await?;
    assert_eq!(peer.next_reply().await?.body, Response::Ok);
    assert_eq!(h.subs.len(), 1);
    // No await between publishes: the connection task cannot drain the queue.
    for n in 0..200 {
        h.subs.publish(sample_event(n));
    }
    assert_eq!(h.subs.len(), 0, "registry must shrink");
    let mut events = 0;
    let mut last = None;
    while let Some(env) = peer.recv().await? {
        if matches!(env.body, Response::Event(_)) {
            events += 1;
        }
        last = Some(env.body);
    }
    assert_eq!(events, super::QUEUE_CAPACITY);
    assert_eq!(last, Some(Response::Resync));
    Ok(())
}

#[tokio::test]
async fn subscriber_cap_is_enforced() -> R {
    let h = start(my_uid(), Subscribers::with_limits(1, 8))?;
    let mut first = Peer::connect(&h).await?;
    first
        .send(r#"{"v":1,"id":1,"body":{"type":"subscribe_events"}}"#)
        .await?;
    assert_eq!(first.next_reply().await?.body, Response::Ok);
    let mut second = Peer::connect(&h).await?;
    second
        .send(r#"{"v":1,"id":1,"body":{"type":"subscribe_events"}}"#)
        .await?;
    assert!(is_error(&second.next_reply().await?, code::BUSY));
    first
        .send(r#"{"v":1,"id":2,"body":{"type":"subscribe_events"}}"#)
        .await?;
    assert!(is_error(&first.next_reply().await?, code::INVALID));
    Ok(())
}

#[tokio::test]
async fn disconnect_unregisters_the_subscriber() -> R {
    let h = start_default()?;
    let mut peer = Peer::connect(&h).await?;
    peer.send(r#"{"v":1,"id":1,"body":{"type":"subscribe_events"}}"#)
        .await?;
    peer.next_reply().await?;
    assert_eq!(h.subs.len(), 1);
    drop(peer);
    for _ in 0..50 {
        if h.subs.is_empty() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Err("subscriber still registered after disconnect".into())
}

#[tokio::test]
async fn shutdown_ends_open_connections() -> R {
    let h = start_default()?;
    let mut idle = Peer::connect(&h).await?;
    idle.send(r#"{"v":1,"id":1,"body":{"type":"subscribe_events"}}"#)
        .await?;
    idle.next_reply().await?;
    tokio::time::timeout(
        Duration::from_secs(3),
        h.handle.shutdown(Duration::from_secs(2)),
    )
    .await?;
    assert!(idle.recv().await?.is_none(), "connection must be closed");
    Ok(())
}

#[tokio::test]
async fn foreign_uid_is_closed_without_a_reply() -> R {
    let h = start(my_uid().wrapping_add(1), Subscribers::new())?;
    let mut peer = Peer::connect(&h).await?;
    let _ = peer
        .send(r#"{"v":1,"id":1,"body":{"type":"snapshot"}}"#)
        .await;
    match peer.recv().await {
        Ok(None) | Err(_) => Ok(()),
        Ok(Some(reply)) => Err(format!("foreign uid was answered: {reply:?}").into()),
    }
}

#[tokio::test]
async fn std_client_round_trips_against_the_server() -> R {
    let h = start_default()?;
    let path = h.path.clone();
    let counters = Arc::clone(&h.fake.0);
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let mut client = AgentClient::connect(&path).map_err(|e| e.to_string())?;
        let Response::Snapshot(snapshot) = client
            .request(&Request::snapshot())
            .map_err(|e| e.to_string())?
        else {
            return Err("expected a snapshot".to_owned());
        };
        assert_eq!(snapshot.mode, "alert");
        let answer = Request::AnswerPrompt {
            prompt_id: 1,
            scope: "process-any".into(),
            verdict: "deny".into(),
            duration: "once".into(),
        };
        assert_eq!(
            client.request(&answer).map_err(|e| e.to_string())?,
            Response::Ok
        );
        assert_eq!(
            client
                .request_with_id(77, &answer)
                .map_err(|e| e.to_string())?,
            Response::Ok
        );
        assert_eq!(
            client
                .request_with_id(77, &answer)
                .map_err(|e| e.to_string())?,
            Response::Ok
        );
        let bad = Request::SetMode {
            mode: "nope".into(),
        };
        assert!(matches!(
            client.request(&bad).map_err(|e| e.to_string())?,
            Response::Error { code, .. } if code == "invalid"
        ));
        Ok(())
    })
    .await??;
    assert_eq!(counters.answers.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn std_client_receives_pushed_events() -> R {
    let h = start_default()?;
    let path = h.path.clone();
    let reader = tokio::task::spawn_blocking(move || -> Result<Vec<Response>, String> {
        let client = AgentClient::connect(&path).map_err(|e| e.to_string())?;
        let stream = client
            .subscribe(Some(Duration::from_secs(2)))
            .map_err(|e| e.to_string())?;
        stream
            .take(2)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    });
    for _ in 0..100 {
        if !h.subs.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    h.subs.publish(sample_event(1));
    h.subs.publish(sample_event(2));
    let got = reader.await??;
    assert_eq!(
        got,
        vec![
            Response::Event(sample_event(1)),
            Response::Event(sample_event(2))
        ]
    );
    Ok(())
}

#[tokio::test]
async fn control_center_requests_dispatch_over_ipc() -> R {
    let h = start_default()?;
    let mut peer = Peer::connect(&h).await?;
    peer.send(r#"{"v":1,"id":10,"body":{"type":"recently_denied"}}"#)
        .await?;
    let denied = peer.next_reply().await?;
    assert_eq!(denied.id, 10);
    assert_eq!(
        denied.body,
        Response::RecentlyDenied(DeniedListDto {
            items: vec![DeniedDto {
                id: 7,
                label: "curl -> example.com:443".into(),
            }],
        })
    );
    peer.send(r#"{"v":1,"id":11,"body":{"type":"allow_denied","id":7,"duration":"always"}}"#)
        .await?;
    assert_eq!(peer.next_reply().await?.body, Response::Ok);
    peer.send(r#"{"v":1,"id":12,"body":{"type":"open_window","target":"rules"}}"#)
        .await?;
    assert_eq!(peer.next_reply().await?.body, Response::Ok);
    peer.send(r#"{"v":1,"id":14,"body":{"type":"open_window","target":"settings"}}"#)
        .await?;
    assert_eq!(peer.next_reply().await?.body, Response::Ok);
    peer.send(r#"{"v":1,"id":13,"body":{"type":"allow_denied","id":7,"duration":"someday"}}"#)
        .await?;
    assert!(is_error(&peer.next_reply().await?, code::INVALID));
    Ok(())
}
