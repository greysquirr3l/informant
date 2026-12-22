//! End-to-end tests: a tonic client plays the daemon over a temp-dir socket.

use std::error::Error;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hyper_util::rt::TokioIo;
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::Request;
use tonic::codec::CompressionEncoding;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

use super::pb::ui_client::UiClient;
use super::{ServerHandle, UiService, bind, pb, serve};
use crate::adapters::secondary::daemon_link::{DaemonLinkAdapter, LinkLimits};
use crate::application::ask_rule::{AskLimits, AskRule, Clock, PromptGateway};
use crate::application::daemon_link::{ConfigAction, DaemonLink, LinkError, SendAction};
use crate::application::ingest_stats::{IngestStats, StatsSink, StatsSnapshot};
use crate::application::record_alert::{AlertRecord, AlertSink, RecordAlert};
use crate::application::record_event::NewEvent;
use crate::application::sync_config::{ConfigSink, DaemonSnapshot, SyncConfig};
use crate::domain::connection::Connection;
use crate::domain::prompt::Decision;
use crate::domain::rule::{Rule, RuleScope, build_rule};
use crate::domain::value::{RuleDuration, Verdict};

type R = Result<(), Box<dyn Error>>;

#[derive(Debug, Clone, Copy)]
enum Gateway {
    Silent,
    Answers(Decision),
}

impl PromptGateway for Gateway {
    async fn ask(&self, _conn: Connection) -> Decision {
        match self {
            Self::Silent => std::future::pending().await,
            Self::Answers(decision) => *decision,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Fixed(i64);

impl Clock for Fixed {
    fn now_secs(&self) -> i64 {
        self.0
    }
}

type Ping = (StatsSnapshot, Vec<NewEvent>);

#[derive(Debug, Clone, Default)]
struct Recorder {
    stats: Arc<Mutex<Vec<Ping>>>,
    alerts: Arc<Mutex<Vec<AlertRecord>>>,
    snapshots: Arc<Mutex<Vec<DaemonSnapshot>>>,
}

impl Recorder {
    fn first_ping(&self) -> Option<Ping> {
        self.stats.lock().ok()?.first().cloned()
    }

    fn first_snapshot(&self) -> Option<DaemonSnapshot> {
        self.snapshots.lock().ok()?.first().cloned()
    }
}

impl StatsSink for Recorder {
    fn ingest(&self, stats: StatsSnapshot, events: Vec<NewEvent>) {
        if let Ok(mut v) = self.stats.lock() {
            v.push((stats, events));
        }
    }
}

impl AlertSink for Recorder {
    fn push(&self, alert: AlertRecord) {
        if let Ok(mut v) = self.alerts.lock() {
            v.push(alert);
        }
    }
}

impl ConfigSink for Recorder {
    fn replace(&self, snapshot: DaemonSnapshot) {
        if let Ok(mut v) = self.snapshots.lock() {
            v.push(snapshot);
        }
    }
}

struct Harness {
    handle: ServerHandle,
    path: PathBuf,
    link: DaemonLinkAdapter,
    recorder: Recorder,
    _dir: tempfile::TempDir,
}

impl Harness {
    fn start(
        gateway: Gateway,
        ask: AskLimits,
        link_limits: LinkLimits,
    ) -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("osui.sock");
        let listener = bind(&path)?;
        let recorder = Recorder::default();
        let link = DaemonLinkAdapter::new(link_limits);
        let service = UiService::new(
            AskRule::new(gateway, Fixed(1_700_000_000), ask),
            IngestStats::new(recorder.clone()),
            SyncConfig::new(recorder.clone()),
            RecordAlert::new(recorder.clone()),
            link.clone(),
        );
        let handle = serve(listener, service, link.clone());
        Ok(Self {
            handle,
            path,
            link,
            recorder,
            _dir: dir,
        })
    }

    fn default() -> Result<Self, Box<dyn Error>> {
        Self::start(Gateway::Silent, AskLimits::default(), LinkLimits::default())
    }

    async fn client(&self) -> Result<UiClient<Channel>, Box<dyn Error>> {
        Ok(UiClient::new(connect(&self.path).await?))
    }

    async fn finish(self) -> R {
        self.handle.shutdown(Duration::from_millis(300)).await?;
        Ok(())
    }
}

async fn connect(path: &Path) -> Result<Channel, Box<dyn Error>> {
    let path = path.to_owned();
    let channel = Endpoint::try_from("http://daemon.invalid")?
        .connect_with_connector(service_fn(move |_: Uri| {
            let path = path.clone();
            async move { Ok::<_, io::Error>(TokioIo::new(UnixStream::connect(path).await?)) }
        }))
        .await?;
    Ok(channel)
}

async fn eventually(mut check: impl FnMut() -> bool) -> R {
    let start = Instant::now();
    while !check() {
        if start.elapsed() > Duration::from_secs(3) {
            return Err("condition not reached in time".into());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok(())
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

fn sample_rule() -> Result<Rule, Box<dyn Error>> {
    let conn = Connection::try_from(wire_conn())?;
    Ok(build_rule(
        &conn,
        RuleScope::ProcessAny,
        Verdict::Allow,
        RuleDuration::Always,
        5,
    )?)
}

// 1 and 2: AskRule

#[tokio::test]
async fn grpc_ask_rule_silent_gateway_gets_default_before_the_deadline() -> R {
    let limits = AskLimits {
        user_timeout: Duration::from_millis(100),
        default_verdict: Verdict::Deny,
    };
    let h = Harness::start(Gateway::Silent, limits, LinkLimits::default())?;
    let mut client = h.client().await?;
    let started = Instant::now();
    let rule = client.ask_rule(wire_conn()).await?.into_inner();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(rule.action, "deny");
    assert_eq!(rule.duration, "once");
    assert!(rule.enabled);
    assert!(rule.operator.is_some());
    h.finish().await
}

#[tokio::test]
async fn grpc_ask_rule_answered_decision_round_trips_to_the_domain() -> R {
    let decision = Decision {
        verdict: Verdict::Allow,
        duration: RuleDuration::Always,
        scope: RuleScope::ProcessAny,
    };
    let h = Harness::start(
        Gateway::Answers(decision),
        AskLimits::default(),
        LinkLimits::default(),
    )?;
    let mut client = h.client().await?;
    let rule = client.ask_rule(wire_conn()).await?.into_inner();
    assert!(rule.operator.is_some());
    let domain = Rule::try_from(rule)?;
    assert_eq!(domain.verdict, Verdict::Allow);
    assert_eq!(domain.duration, RuleDuration::Always);
    assert_eq!(domain.created, 1_700_000_000);
    h.finish().await
}

#[tokio::test]
async fn grpc_ask_rule_rejects_a_malformed_connection() -> R {
    let h = Harness::default()?;
    let mut client = h.client().await?;
    let mut bad = wire_conn();
    bad.dst_ip = "not-an-ip".into();
    let status = client
        .ask_rule(bad)
        .await
        .err()
        .ok_or("expected an error")?;
    assert_eq!(status.code(), tonic::Code::InvalidArgument);
    h.finish().await
}

// 3: Ping and Subscribe

#[tokio::test]
async fn grpc_ping_echoes_the_id_and_hands_events_to_the_sink() -> R {
    let h = Harness::default()?;
    let mut client = h.client().await?;
    let request = pb::PingRequest {
        id: 1_700_000_000_123_456_789,
        stats: Some(pb::Statistics {
            rules: 4,
            events: vec![pb::Event {
                connection: Some(wire_conn()),
                rule: Some(pb::Rule {
                    name: "allow-curl".into(),
                    action: "allow".into(),
                    ..pb::Rule::default()
                }),
                unixnano: 42,
                ..pb::Event::default()
            }],
            ..pb::Statistics::default()
        }),
    };
    let reply = client.ping(request).await?.into_inner();
    assert_eq!(reply.id, 1_700_000_000_123_456_789);
    let (snapshot, events) = h.recorder.first_ping().ok_or("sink called")?;
    assert_eq!(snapshot.rules, 4);
    assert_eq!(events.len(), 1);
    h.finish().await
}

#[tokio::test]
async fn grpc_subscribe_stores_the_snapshot_and_echoes_the_config() -> R {
    let h = Harness::default()?;
    let mut client = h.client().await?;
    let good = pb::Rule {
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
    };
    let no_operator = pb::Rule {
        name: "broken".into(),
        ..pb::Rule::default()
    };
    let reply = client
        .subscribe(pb::ClientConfig {
            name: "host".into(),
            config: "{\"DefaultAction\":\"allow\"}".into(),
            rules: vec![good, no_operator],
            ..pb::ClientConfig::default()
        })
        .await?
        .into_inner();
    assert_eq!(reply.config, "{\"DefaultAction\":\"allow\"}");
    let snap = h.recorder.first_snapshot().ok_or("snapshot stored")?;
    assert_eq!(snap.rules.len(), 1);
    assert_eq!(snap.skipped_rules, 1);
    h.finish().await
}

// 4: Notifications and the daemon link

struct DaemonSide {
    replies: mpsc::Sender<pb::NotificationReply>,
    stream: tonic::Streaming<pb::Notification>,
}

async fn attach_daemon(h: &Harness) -> Result<DaemonSide, Box<dyn Error>> {
    let mut client = h.client().await?;
    let (tx, rx) = mpsc::channel(8);
    tx.send(pb::NotificationReply::default()).await?;
    let stream = client
        .notifications(Request::new(ReceiverStream::new(rx)))
        .await?
        .into_inner();
    Ok(DaemonSide {
        replies: tx,
        stream,
    })
}

fn spawn_send(
    link: &DaemonLinkAdapter,
    action: ConfigAction,
) -> tokio::task::JoinHandle<Result<crate::application::daemon_link::Reply, LinkError>> {
    let sender = SendAction::new(link.clone());
    tokio::spawn(async move { sender.handle(action).await })
}

async fn joined<T>(
    task: impl Future<Output = Result<T, tokio::task::JoinError>>,
) -> Result<T, Box<dyn Error>> {
    Ok(tokio::time::timeout(Duration::from_secs(5), task).await??)
}

#[tokio::test]
async fn grpc_notifications_change_rule_ok_and_error_replies() -> R {
    let h = Harness::default()?;
    let mut daemon = attach_daemon(&h).await?;
    let rule = sample_rule()?;

    let first = spawn_send(&h.link, ConfigAction::ChangeRule(rule.clone()));
    let note = daemon.stream.message().await?.ok_or("notification")?;
    assert_eq!(note.r#type, pb::Action::ChangeRule as i32);
    assert!(note.id > 10_000);
    let wire = note.rules.first().ok_or("rule on the wire")?;
    assert!(wire.operator.is_some());
    assert_eq!(Rule::try_from(wire.clone())?, rule);
    daemon
        .replies
        .send(pb::NotificationReply {
            id: note.id,
            code: 0,
            data: String::new(),
        })
        .await?;
    assert!(joined(first).await?.is_ok());

    let second = spawn_send(&h.link, ConfigAction::ChangeRule(rule));
    let note2 = daemon
        .stream
        .message()
        .await?
        .ok_or("second notification")?;
    assert_ne!(note2.id, note.id);
    daemon
        .replies
        .send(pb::NotificationReply {
            id: note2.id,
            code: 1,
            data: "boom".into(),
        })
        .await?;
    assert_eq!(
        joined(second).await?,
        Err(LinkError::Rejected("boom".into()))
    );
    assert_eq!(h.link.pending_len(), 0);
    h.finish().await
}

#[tokio::test]
async fn grpc_notifications_enable_and_delete_carry_the_right_payload() -> R {
    let h = Harness::default()?;
    let mut daemon = attach_daemon(&h).await?;
    let rule = sample_rule()?;

    let enable = spawn_send(&h.link, ConfigAction::DisableRule(rule.clone()));
    let note = daemon.stream.message().await?.ok_or("disable")?;
    assert_eq!(note.r#type, pb::Action::DisableRule as i32);
    let wire = note.rules.first().ok_or("rule")?;
    assert!(
        wire.operator.is_some(),
        "disable must never lack an operator"
    );
    assert!(!wire.enabled);
    daemon
        .replies
        .send(pb::NotificationReply {
            id: note.id,
            ..Default::default()
        })
        .await?;
    assert!(joined(enable).await?.is_ok());

    let delete = spawn_send(&h.link, ConfigAction::DeleteRule(rule.name.clone()));
    let note = daemon.stream.message().await?.ok_or("delete")?;
    assert_eq!(note.r#type, pb::Action::DeleteRule as i32);
    assert_eq!(
        note.rules.first().map(|r| r.name.as_str()),
        Some(rule.name.as_str())
    );
    daemon
        .replies
        .send(pb::NotificationReply {
            id: note.id,
            ..Default::default()
        })
        .await?;
    assert!(joined(delete).await?.is_ok());
    h.finish().await
}

#[tokio::test]
async fn grpc_notifications_unknown_and_duplicate_reply_ids_are_ignored() -> R {
    let h = Harness::default()?;
    let mut daemon = attach_daemon(&h).await?;
    let task = spawn_send(&h.link, ConfigAction::ChangeConfig("{}".into()));
    let note = daemon.stream.message().await?.ok_or("notification")?;
    assert_eq!(note.data, "{}");

    daemon
        .replies
        .send(pb::NotificationReply {
            id: 999_999,
            ..Default::default()
        })
        .await?;
    daemon
        .replies
        .send(pb::NotificationReply {
            id: note.id,
            ..Default::default()
        })
        .await?;
    daemon
        .replies
        .send(pb::NotificationReply {
            id: note.id,
            ..Default::default()
        })
        .await?;
    assert!(joined(task).await?.is_ok());
    let link = h.link.clone();
    eventually(move || link.ignored_replies() == 2).await?;
    assert!(h.link.is_online());
    h.finish().await
}

#[tokio::test]
async fn grpc_notifications_stream_drop_closes_waiters_and_goes_offline() -> R {
    let h = Harness::default()?;
    let daemon = attach_daemon(&h).await?;
    assert!(h.link.is_online());
    let waiting = spawn_send(&h.link, ConfigAction::ChangeConfig("{}".into()));
    let link = h.link.clone();
    eventually(move || link.pending_len() == 1).await?;

    drop(daemon);
    assert_eq!(joined(waiting).await?, Err(LinkError::Closed));
    let link = h.link.clone();
    eventually(move || !link.is_online()).await?;
    let offline = SendAction::new(h.link.clone())
        .handle(ConfigAction::ChangeConfig("{}".into()))
        .await;
    assert_eq!(offline, Err(LinkError::Offline));

    // A reconnect attaches again.
    let mut again = attach_daemon(&h).await?;
    let task = spawn_send(&h.link, ConfigAction::ChangeConfig("{}".into()));
    let note = again
        .stream
        .message()
        .await?
        .ok_or("notification after reconnect")?;
    again
        .replies
        .send(pb::NotificationReply {
            id: note.id,
            ..Default::default()
        })
        .await?;
    assert!(joined(task).await?.is_ok());
    h.finish().await
}

#[tokio::test]
async fn grpc_notifications_pending_cap_and_timeout() -> R {
    let limits = LinkLimits {
        request_timeout: Duration::from_millis(300),
        max_pending: 2,
        outbound_capacity: 8,
    };
    let h = Harness::start(Gateway::Silent, AskLimits::default(), limits)?;
    let _daemon = attach_daemon(&h).await?;
    let a = spawn_send(&h.link, ConfigAction::ChangeConfig("a".into()));
    let b = spawn_send(&h.link, ConfigAction::ChangeConfig("b".into()));
    let link = h.link.clone();
    eventually(move || link.pending_len() == 2).await?;

    let over = SendAction::new(h.link.clone())
        .handle(ConfigAction::ChangeConfig("c".into()))
        .await;
    assert_eq!(over, Err(LinkError::Busy));

    assert_eq!(joined(a).await?, Err(LinkError::Timeout));
    assert_eq!(joined(b).await?, Err(LinkError::Timeout));
    assert_eq!(h.link.pending_len(), 0);
    h.finish().await
}

#[tokio::test]
async fn grpc_link_without_a_stream_is_offline() -> R {
    let link = DaemonLinkAdapter::new(LinkLimits::default());
    assert_eq!(
        link.send(ConfigAction::ChangeConfig("{}".into())).await,
        Err(LinkError::Offline)
    );
    Ok(())
}

// 6: PostAlert

fn text_alert(len: usize) -> pb::Alert {
    pb::Alert {
        id: 7,
        r#type: pb::alert::Type::Warning as i32,
        data: Some(pb::alert::Data::Text("x".repeat(len))),
        ..pb::Alert::default()
    }
}

#[tokio::test]
async fn grpc_post_alert_accepts_gzip_and_refuses_bombs_and_garbage() -> R {
    let h = Harness::default()?;
    let mut client = h.client().await?.send_compressed(CompressionEncoding::Gzip);

    let ok = client.post_alert(text_alert(100)).await?.into_inner();
    assert_eq!(ok.id, 7);
    let stored = h.recorder.alerts.lock().map_err(|_| "poisoned")?.len();
    assert_eq!(stored, 1);

    // About 9 KiB on the wire, 9 MiB inflated: stopped by the transport limit.
    let bomb = client
        .post_alert(text_alert(9 << 20))
        .await
        .err()
        .ok_or("bomb accepted")?;
    assert_eq!(bomb.code(), tonic::Code::ResourceExhausted);

    // Inflates within the transport limit but exceeds the alert cap.
    let big = client
        .post_alert(text_alert(2 << 20))
        .await
        .err()
        .ok_or("big accepted")?;
    assert_eq!(big.code(), tonic::Code::ResourceExhausted);

    let mut garbage = text_alert(1);
    garbage.r#type = 99;
    let bad = client
        .post_alert(garbage)
        .await
        .err()
        .ok_or("garbage accepted")?;
    assert_eq!(bad.code(), tonic::Code::InvalidArgument);

    // The server survived all of it.
    assert_eq!(client.post_alert(text_alert(10)).await?.into_inner().id, 7);
    let stored = h.recorder.alerts.lock().map_err(|_| "poisoned")?.len();
    assert_eq!(stored, 2);
    h.finish().await
}

// 7: the daemon's own request bytes

/// Replays the first request opensnitchd 1.7.2 (grpc-go 1.32) sends, byte for
/// byte. Its `:authority` is `///tmp/osui.sock`; unrepaired, h2 answers with
/// `RST_STREAM(PROTOCOL_ERROR)` instead of HEADERS.
#[tokio::test]
async fn grpc_answers_the_daemons_own_ping_bytes() -> R {
    use prost::Message;
    use tokio::io::AsyncWriteExt;

    use super::authority::tests::{DAEMON_PING_BLOCK, frame, hex};

    let h = Harness::default()?;
    let mut sock = UnixStream::connect(&h.path).await?;
    let body = pb::PingRequest {
        id: 77,
        stats: Some(pb::Statistics::default()),
    }
    .encode_to_vec();
    let mut message = vec![0];
    message.extend_from_slice(&u32::try_from(body.len())?.to_be_bytes());
    message.extend_from_slice(&body);
    let mut wire = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
    wire.extend(frame(0x4, 0x0, 0, &[])?);
    wire.extend(frame(0x1, 0x4, 1, &hex(DAEMON_PING_BLOCK)?)?);
    wire.extend(frame(0x0, 0x1, 1, &message)?);
    sock.write_all(&wire).await?;
    let reply =
        tokio::time::timeout(Duration::from_secs(3), first_reply_on_stream_1(&mut sock)).await??;
    assert_eq!(reply, 0x1, "expected HEADERS, got frame type {reply}");
    eventually(|| h.recorder.first_ping().is_some()).await?;
    h.finish().await
}

/// The type of the first `HEADERS` or `RST_STREAM` frame the server sends on
/// stream 1, acknowledging its SETTINGS on the way.
async fn first_reply_on_stream_1(sock: &mut UnixStream) -> Result<u8, Box<dyn Error>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::authority::tests::frame;

    loop {
        let mut header = [0_u8; 9];
        sock.read_exact(&mut header).await?;
        let [l0, l1, l2, frame_type, flags, s0, s1, s2, s3] = header;
        let len = usize::from(l0) << 16 | usize::from(l1) << 8 | usize::from(l2);
        let mut payload = vec![0; len];
        sock.read_exact(&mut payload).await?;
        let stream = u32::from_be_bytes([s0, s1, s2, s3]) & 0x7fff_ffff;
        match (frame_type, stream) {
            (0x4, 0) if flags & 0x1 == 0 => {
                let ack = frame(0x4, 0x1, 0, &[])?;
                sock.write_all(&ack).await?;
            }
            (0x7, _) => return Err("server sent GOAWAY".into()),
            (0x1 | 0x3, 1) => return Ok(frame_type),
            _ => {}
        }
    }
}
