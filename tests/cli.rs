//! Black-box tests of the `informant` binary. Agents are fakes on temp-dir
//! sockets; nothing here touches a real daemon or agent.
//!
//! Fixture directories:
//! * `tests/fixtures/rule_files` — what opensnitchd writes on disk:
//!   `created`/`updated` are RFC3339 strings (protocol.md §7.1). The CLI's
//!   rule-file path uses these.
//! * `tests/fixtures/rules` — the wire `RuleDto` shape (integer `created`, no
//!   `updated`), used by the domain/proto conversion tests and here as the
//!   expected `Request::SaveRule` payloads.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use assert_cmd::Command;
use informant::application::ipc::{
    CountsDto, Envelope, NoArgs, OperatorDto, Request, Response, RuleDto, RuleListDto, SettingsDto,
    SnapshotDto, encode_line,
};

type R = Result<(), Box<dyn std::error::Error>>;

const DAEMON_FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/rule_files");
const WIRE_FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/rules");

fn informant() -> Result<Command, Box<dyn std::error::Error>> {
    Ok(Command::cargo_bin("informant")?)
}

/// A tiny agent that answers snapshots with fixed counters, `list_rules` with
/// a chosen reply, and everything else with `Ok`; it records each request.
struct FakeAgent {
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<Request>>>,
    thread: Option<JoinHandle<()>>,
    socket: PathBuf,
}

impl FakeAgent {
    fn start(dir: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        Self::start_with_list(dir, Response::Rules(RuleListDto::default()))
    }

    fn start_with_list(
        dir: &Path,
        list_reply: Response,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let socket = dir.join("agent.sock");
        let listener = UnixListener::bind(&socket)?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (stop2, seen2) = (Arc::clone(&stop), Arc::clone(&seen));
        let thread = thread::spawn(move || {
            while !stop2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => serve(&stream, &seen2, &list_reply),
                    Err(_) => thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        Ok(Self {
            stop,
            seen,
            thread: Some(thread),
            socket,
        })
    }

    fn finish(mut self) -> Result<Vec<Request>, Box<dyn std::error::Error>> {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.join().map_err(|_| "fake agent thread panicked")?;
        }
        let seen = self.seen.lock().map_err(|_| "poisoned")?;
        Ok(seen.clone())
    }
}

fn serve(
    stream: &std::os::unix::net::UnixStream,
    seen: &Mutex<Vec<Request>>,
    list_reply: &Response,
) {
    stream.set_nonblocking(false).ok();
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let mut reader = BufReader::new(stream);
    let mut writer = stream;
    let mut line = String::new();
    let mut out = Vec::new();
    loop {
        line.clear();
        if !matches!(reader.read_line(&mut line), Ok(n) if n > 0) {
            return;
        }
        let Ok(envelope) = serde_json::from_str::<Envelope<Request>>(&line) else {
            return;
        };
        let reply = match &envelope.body {
            Request::Snapshot(_) => Response::Snapshot(SnapshotDto {
                mode: "alert".into(),
                daemon_online: true,
                profile: Some("home".into()),
                pending: Vec::new(),
                counts: CountsDto {
                    connections: 42,
                    allowed: 40,
                    denied: 2,
                },
                rules: 7,
                settings: SettingsDto::default(),
            }),
            Request::ListRules(_) => list_reply.clone(),
            _ => Response::Ok,
        };
        if let Ok(mut guard) = seen.lock() {
            guard.push(envelope.body);
        }
        if encode_line(&Envelope::new(envelope.id, reply), &mut out).is_err()
            || writer.write_all(&out).is_err()
        {
            return;
        }
    }
}

fn saved(requests: Vec<Request>) -> Vec<RuleDto> {
    let mut rules: Vec<RuleDto> = requests
        .into_iter()
        .filter_map(|r| match r {
            Request::SaveRule { rule } => Some(rule),
            _ => None,
        })
        .collect();
    rules.sort_by(|a, b| a.name.cmp(&b.name));
    rules
}

/// The wire-shaped fixtures parsed as `RuleDto`: what a correct import of the
/// daemon-shaped fixtures must put in each `Request::SaveRule`.
fn wire_fixtures() -> Result<Vec<RuleDto>, Box<dyn std::error::Error>> {
    let mut rules = Vec::new();
    for entry in std::fs::read_dir(WIRE_FIXTURES)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            let bytes = std::fs::read(&path)?;
            rules.push(serde_json::from_slice::<RuleDto>(&bytes)?);
        }
    }
    rules.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(rules)
}

fn sample_rule() -> RuleDto {
    RuleDto {
        name: "agent-rule".into(),
        description: String::new(),
        enabled: true,
        precedence: false,
        nolog: false,
        action: "allow".into(),
        duration: "always".into(),
        operator: OperatorDto {
            kind: "simple".into(),
            operand: "process.path".into(),
            data: "/usr/bin/x".into(),
            sensitive: false,
            list: Vec::new(),
        },
        created: 1_700_000_000,
    }
}

#[test]
fn unknown_subcommand_exits_2_with_a_hint() -> R {
    let out = informant()?.arg("bogus").output()?;
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8(out.stderr)?;
    assert!(err.contains("unrecognized subcommand"), "{err}");
    assert!(err.contains("--help"), "{err}");
    assert!(!err.contains("panicked"));
    let typo = informant()?.arg("statu").output()?;
    assert!(String::from_utf8(typo.stderr)?.contains("similar"));
    Ok(())
}

#[test]
fn version_has_the_git_hash() -> R {
    let out = informant()?.arg("--version").output()?;
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout)?;
    let line = text.trim();
    let rest = line.strip_prefix("informant ").ok_or("no name")?;
    let (version, hash) = rest.split_once(' ').ok_or("no hash")?;
    assert!(
        version.split('.').count() == 3 && version.split('.').all(|p| p.parse::<u32>().is_ok())
    );
    assert!(
        hash.starts_with('(') && hash.ends_with(')') && hash.len() > 2,
        "{line}"
    );
    Ok(())
}

#[test]
fn status_without_an_agent_exits_4_politely() -> R {
    let out = informant()?
        .args(["status", "--socket", "/nonexistent/x.sock"])
        .output()?;
    assert_eq!(out.status.code(), Some(4));
    let err = String::from_utf8(out.stderr)?;
    assert!(err.contains("informant agent is not running"), "{err}");
    assert!(err.contains("/nonexistent/x.sock"));
    assert_eq!(err.trim().lines().count(), 1, "{err}");
    assert!(!err.contains("panicked"));
    Ok(())
}

#[test]
fn bad_mode_exits_2() -> R {
    let out = informant()?.args(["mode", "bogus"]).output()?;
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8(out.stderr)?.contains("silent-allow"));
    Ok(())
}

#[test]
fn agent_reports_a_socket_failure_without_panicking() -> R {
    let tmp = tempfile::tempdir()?;
    let missing = tmp.path().join("missing").join("osui.sock");
    let runtime = tmp.path().join("runtime");
    std::fs::create_dir(&runtime)?;
    let out = informant()?
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("XDG_CONFIG_HOME", tmp.path().join("config"))
        .env("XDG_DATA_HOME", tmp.path().join("data"))
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .arg("--socket")
        .arg(&missing)
        .arg("agent")
        .output()?;
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8(out.stderr)?;
    assert_eq!(err.trim().lines().count(), 1, "{err}");
    assert!(err.contains("daemon socket"), "{err}");
    assert!(!err.contains("panicked"), "{err}");
    assert!(!missing.exists());
    Ok(())
}

#[test]
fn status_and_mode_talk_to_the_agent() -> R {
    let tmp = tempfile::tempdir()?;
    let agent = FakeAgent::start(tmp.path())?;
    let socket = agent.socket.clone();
    let status = informant()?
        .arg("--socket")
        .arg(&socket)
        .arg("status")
        .output()?;
    assert!(status.status.success());
    let text = String::from_utf8(status.stdout)?;
    assert!(
        text.contains("connected") && text.contains("alert"),
        "{text}"
    );
    assert!(text.contains("rules:   7"), "{text}");
    assert!(
        text.contains("counts:  42 connections, 40 allowed, 2 denied"),
        "{text}"
    );
    let json = informant()?
        .arg("--socket")
        .arg(&socket)
        .args(["status", "--json"])
        .output()?;
    let value: serde_json::Value = serde_json::from_slice(&json.stdout)?;
    assert_eq!(
        value.get("mode").and_then(serde_json::Value::as_str),
        Some("alert")
    );
    assert_eq!(
        value
            .get("counts")
            .and_then(|c| c.get("connections"))
            .and_then(serde_json::Value::as_u64),
        Some(42)
    );
    assert_eq!(
        value.get("rules").and_then(serde_json::Value::as_u64),
        Some(7)
    );
    informant()?
        .arg("--socket")
        .arg(&socket)
        .args(["mode", "deny-all"])
        .assert()
        .success();
    informant()?
        .arg("--socket")
        .arg(&socket)
        .args(["pause", "5"])
        .assert()
        .success();
    let seen = agent.finish()?;
    assert!(seen.contains(&Request::SetMode {
        mode: "deny-all".into()
    }));
    assert!(seen.contains(&Request::PauseFiltering { minutes: 5 }));
    Ok(())
}

#[test]
fn only_agent_backed_commands_need_xdg_runtime_dir() -> R {
    // The monitor window fetches its snapshot, live feed and rules from the
    // agent, so with the `gui` feature it needs a socket; without it the
    // rebuild hint is the whole story.
    let out = informant()?
        .env_remove("XDG_RUNTIME_DIR")
        .arg("monitor")
        .output()?;
    let err = String::from_utf8(out.stderr)?;
    #[cfg(feature = "gui")]
    {
        assert_eq!(out.status.code(), Some(4));
        assert!(err.contains("XDG_RUNTIME_DIR"), "{err}");
    }
    #[cfg(not(feature = "gui"))]
    {
        assert_eq!(out.status.code(), Some(3));
        assert!(err.contains("rebuild with"), "{err}");
        assert!(!err.contains("XDG_RUNTIME_DIR"), "{err}");
    }

    // The prompt window fetches its view from the agent, so with the `gui`
    // feature it needs a socket; without it the rebuild hint still prints.
    let prompt = informant()?
        .env_remove("XDG_RUNTIME_DIR")
        .args(["prompt", "9"])
        .output()?;
    #[cfg(feature = "gui")]
    {
        assert_eq!(prompt.status.code(), Some(4));
        let text = String::from_utf8(prompt.stderr)?;
        assert!(text.contains("XDG_RUNTIME_DIR"), "{text}");
    }
    #[cfg(not(feature = "gui"))]
    {
        assert_eq!(prompt.status.code(), Some(3));
        assert!(!String::from_utf8(prompt.stderr)?.contains("XDG_RUNTIME_DIR"));
    }

    let listed = informant()?
        .env_remove("XDG_RUNTIME_DIR")
        .args(["rules", "list", "--dir", DAEMON_FIXTURES])
        .output()?;
    assert!(listed.status.success());
    Ok(())
}

#[test]
fn gallery_is_a_hidden_flag() -> R {
    let help = informant()?.args(["monitor", "--help"]).output()?;
    assert!(help.status.success());
    let text = String::from_utf8(help.stdout)?;
    assert!(!text.contains("--gallery"), "{text}");
    Ok(())
}

#[test]
fn importing_the_daemon_fixtures_saves_five_rules() -> R {
    let tmp = tempfile::tempdir()?;
    let agent = FakeAgent::start(tmp.path())?;
    informant()?
        .arg("--socket")
        .arg(&agent.socket)
        .args(["rules", "import", DAEMON_FIXTURES])
        .assert()
        .success();
    let sent = saved(agent.finish()?);
    assert_eq!(sent.len(), 5);
    // The daemon-shaped files convert to exactly the wire fixtures, including
    // `created` as unix seconds (one fixture uses a +01:00 offset).
    assert_eq!(sent, wire_fixtures()?);
    Ok(())
}

#[test]
fn a_malformed_file_fails_the_run_but_not_the_others() -> R {
    let tmp = tempfile::tempdir()?;
    let rules = tmp.path().join("rules");
    std::fs::create_dir(&rules)?;
    for entry in std::fs::read_dir(DAEMON_FIXTURES)? {
        let path = entry?.path();
        if let Some(name) = path.file_name() {
            std::fs::copy(&path, rules.join(name))?;
        }
    }
    std::fs::write(
        rules.join("broken.json"),
        r#"{"name":"broken","action":"allow"}"#,
    )?;
    let agent = FakeAgent::start(tmp.path())?;
    let out = informant()?
        .arg("--socket")
        .arg(&agent.socket)
        .args(["rules", "import"])
        .arg(&rules)
        .output()?;
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8(out.stderr)?;
    assert!(err.contains("broken.json"), "{err}");
    assert!(err.contains("1 of 6 rule files failed"), "{err}");
    assert_eq!(saved(agent.finish()?).len(), 5);
    Ok(())
}

#[test]
fn export_then_import_round_trips() -> R {
    let tmp = tempfile::tempdir()?;
    let exported = tmp.path().join("out");
    informant()?
        .args(["rules", "export"])
        .arg(&exported)
        .args(["--from", DAEMON_FIXTURES])
        .assert()
        .success();
    // Exported files are in the daemon's shape, not the wire shape.
    let sample = std::fs::read(exported.join("allow-12h-simple-usr-bin-firefox.json"))?;
    let value: serde_json::Value = serde_json::from_slice(&sample)?;
    assert_eq!(
        value.get("created").and_then(serde_json::Value::as_str),
        Some("2023-11-14T22:13:20Z")
    );
    assert_eq!(
        value.get("updated").and_then(serde_json::Value::as_str),
        Some("2023-11-14T22:13:20.209804547Z")
    );

    let direct = FakeAgent::start(tmp.path())?;
    informant()?
        .arg("--socket")
        .arg(&direct.socket)
        .args(["rules", "import", DAEMON_FIXTURES])
        .assert()
        .success();
    // `Request::SaveRule` is the CLI's rule-change payload; the agent maps it
    // to the daemon's CHANGE_RULE notification in a later task.
    let original = saved(direct.finish()?);

    let tmp2 = tempfile::tempdir()?;
    let again = FakeAgent::start(tmp2.path())?;
    informant()?
        .arg("--socket")
        .arg(&again.socket)
        .args(["rules", "import"])
        .arg(&exported)
        .assert()
        .success();
    let round = saved(again.finish()?);
    assert_eq!(original.len(), 5);
    assert_eq!(original, round);
    assert_eq!(round, wire_fixtures()?);
    Ok(())
}

#[test]
fn export_requires_an_explicit_source() -> R {
    let out = informant()?.args(["rules", "export", "/tmp/x"]).output()?;
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8(out.stderr)?.contains("--from"));
    Ok(())
}

#[test]
fn export_refuses_etc_traversal_and_symlinks() -> R {
    let traversal = informant()?
        .args([
            "rules",
            "export",
            "/tmp/../etc/informant-test",
            "--from",
            DAEMON_FIXTURES,
        ])
        .output()?;
    assert_eq!(traversal.status.code(), Some(1));
    let err = String::from_utf8(traversal.stderr)?;
    assert!(err.contains("refusing to write rules under"), "{err}");
    assert!(!Path::new("/etc/informant-test").exists());

    let tmp = tempfile::tempdir()?;
    let link = tmp.path().join("etc-link");
    std::os::unix::fs::symlink("/etc", &link)?;
    let through_parent = informant()?
        .args(["rules", "export"])
        .arg(link.join("informant-test"))
        .args(["--from", DAEMON_FIXTURES])
        .output()?;
    assert_eq!(through_parent.status.code(), Some(1));
    let err = String::from_utf8(through_parent.stderr)?;
    assert!(err.contains("refusing to write rules under"), "{err}");
    assert!(!Path::new("/etc/informant-test").exists());

    let at_symlink = informant()?
        .args(["rules", "export"])
        .arg(&link)
        .args(["--from", DAEMON_FIXTURES])
        .output()?;
    assert_eq!(at_symlink.status.code(), Some(1));
    let err = String::from_utf8(at_symlink.stderr)?;
    assert!(err.contains("refusing to write rules under"), "{err}");
    Ok(())
}

#[test]
fn rules_list_reads_daemon_shaped_files_with_dir() -> R {
    let out = informant()?
        .args(["rules", "list", "--dir", DAEMON_FIXTURES])
        .output()?;
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout)?;
    assert_eq!(text.lines().count(), 5, "{text}");
    assert!(text.contains("allow-12h-simple-www-example-com"), "{text}");
    Ok(())
}

#[test]
fn rules_list_asks_the_agent_when_no_dir_is_given() -> R {
    let tmp = tempfile::tempdir()?;
    let reply = Response::Rules(RuleListDto {
        rules: vec![sample_rule()],
    });
    let agent = FakeAgent::start_with_list(tmp.path(), reply)?;
    let out = informant()?
        .arg("--socket")
        .arg(&agent.socket)
        .args(["rules", "list"])
        .output()?;
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout)?;
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains("agent-rule"), "{text}");
    let seen = agent.finish()?;
    assert!(seen.contains(&Request::ListRules(NoArgs {})));
    Ok(())
}

#[test]
fn rules_list_agent_failure_is_reported_not_printed_as_empty() -> R {
    let tmp = tempfile::tempdir()?;
    let reply = Response::error("unavailable", "no rule holder yet");
    let agent = FakeAgent::start_with_list(tmp.path(), reply)?;
    let out = informant()?
        .arg("--socket")
        .arg(&agent.socket)
        .args(["rules", "list"])
        .output()?;
    assert_eq!(out.status.code(), Some(4));
    let err = String::from_utf8(out.stderr)?;
    assert!(err.contains("cannot list rules from the agent"), "{err}");
    assert!(err.contains("no rule holder yet"), "{err}");
    assert!(err.contains("--dir"), "{err}");
    assert_eq!(String::from_utf8(out.stdout)?, "");
    Ok(())
}

#[test]
fn rules_list_without_dir_never_falls_back_to_etc() -> R {
    let out = informant()?
        .args(["rules", "list", "--socket", "/nonexistent/x.sock"])
        .output()?;
    assert_eq!(out.status.code(), Some(4));
    let err = String::from_utf8(out.stderr)?;
    assert!(err.contains("cannot list rules from the agent"), "{err}");
    assert!(err.contains("--dir"), "{err}");
    assert!(!err.contains("/etc/opensnitchd"), "{err}");
    assert!(out.stdout.is_empty(), "{err}");
    let no_xdg = informant()?
        .env_remove("XDG_RUNTIME_DIR")
        .args(["rules", "list"])
        .output()?;
    assert_eq!(no_xdg.status.code(), Some(4));
    let err = String::from_utf8(no_xdg.stderr)?;
    assert!(err.contains("--dir"), "{err}");
    Ok(())
}
#[test]
fn monitor_display_preflight_reports_clean_errors_not_a_panic() -> R {
    let tmp = tempfile::tempdir()?;
    let runtime = tmp.path().join("runtime");
    std::fs::create_dir(&runtime)?;

    // The gallery needs no agent socket, but still cannot open without a display.
    let gallery = informant()?
        .args(["monitor", "--gallery"])
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .output()?;
    #[cfg(feature = "gui")]
    {
        assert_eq!(gallery.status.code(), Some(1));
        let err = String::from_utf8(gallery.stderr)?;
        assert!(
            err.contains("could not open the component gallery"),
            "{err}"
        );
        assert!(err.contains("no Wayland display"), "{err}");
        assert!(!err.contains("panicked"), "{err}");
    }
    #[cfg(not(feature = "gui"))]
    {
        assert_eq!(gallery.status.code(), Some(3));
        assert!(String::from_utf8(gallery.stderr)?.contains("rebuild with"));
    }

    // The monitor resolves its agent socket first, then refuses a missing
    // display with a normal error instead of hanging in a headless loop.
    let missing = informant()?
        .arg("monitor")
        .env("XDG_RUNTIME_DIR", &runtime)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .output()?;
    #[cfg(feature = "gui")]
    {
        assert_eq!(missing.status.code(), Some(1));
        let err = String::from_utf8(missing.stderr)?;
        assert!(err.contains("could not open the monitor"), "{err}");
        assert!(err.contains("no Wayland display"), "{err}");
        assert!(!err.contains("panicked"), "{err}");
    }
    #[cfg(not(feature = "gui"))]
    {
        assert_eq!(missing.status.code(), Some(3));
    }

    // A traversing display name and a socket that does not exist are refused
    // before any GPU or Wayland library is asked to open a window.
    let bogus = informant()?
        .arg("monitor")
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("WAYLAND_DISPLAY", "../etc")
        .env_remove("WAYLAND_SOCKET")
        .output()?;
    #[cfg(feature = "gui")]
    {
        assert_eq!(bogus.status.code(), Some(1));
        let err = String::from_utf8(bogus.stderr)?;
        assert!(err.contains("not a plain socket name"), "{err}");
        assert!(!err.contains("panicked"), "{err}");
    }
    #[cfg(not(feature = "gui"))]
    {
        assert_eq!(bogus.status.code(), Some(3));
    }

    let unreachable = informant()?
        .arg("monitor")
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("WAYLAND_DISPLAY", "informant-no-such-wayland")
        .env_remove("WAYLAND_SOCKET")
        .output()?;
    #[cfg(feature = "gui")]
    {
        assert_eq!(unreachable.status.code(), Some(1));
        let err = String::from_utf8(unreachable.stderr)?;
        assert!(
            err.contains("cannot connect to the Wayland display"),
            "{err}"
        );
        assert!(!err.contains("panicked"), "{err}");
    }
    #[cfg(not(feature = "gui"))]
    {
        assert_eq!(unreachable.status.code(), Some(3));
    }
    Ok(())
}

#[test]
fn export_creates_missing_directories_and_refuses_symlinks_and_traversal() -> R {
    let tmp = tempfile::tempdir()?;
    let dest = tmp.path().join("nested").join("deeper");
    assert!(!dest.exists());
    informant()?
        .args(["rules", "export"])
        .arg(&dest)
        .args(["--from", DAEMON_FIXTURES])
        .assert()
        .success();
    assert!(dest.is_dir());
    let exported = std::fs::read_dir(&dest)?.count();
    assert_eq!(exported, 5);
    assert!(dest.join("allow-12h-simple-usr-bin-firefox.json").is_file());

    // Both a symlinked leaf and a symlinked parent are refused before
    // anything is created through them.
    let outside = tmp.path().join("outside");
    std::fs::create_dir(&outside)?;
    let link = tmp.path().join("linked");
    std::os::unix::fs::symlink(&outside, &link)?;
    for target in [link.clone(), link.join("child")] {
        let out = informant()?
            .args(["rules", "export"])
            .arg(&target)
            .args(["--from", DAEMON_FIXTURES])
            .output()?;
        assert_eq!(out.status.code(), Some(1), "{target:?}");
        let err = String::from_utf8(out.stderr)?;
        assert!(err.contains("refusing to write rules under"), "{err}");
    }
    assert!(std::fs::read_dir(&outside)?.next().is_none());

    // A `..` component is refused before the missing `sub` directory exists.
    let traversal = tmp.path().join("sub").join("..").join("escape");
    let out = informant()?
        .args(["rules", "export"])
        .arg(&traversal)
        .args(["--from", DAEMON_FIXTURES])
        .output()?;
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8(out.stderr)?;
    assert!(err.contains("refusing to write rules under"), "{err}");
    assert!(!tmp.path().join("sub").exists());
    assert!(!tmp.path().join("escape").exists());
    Ok(())
}
