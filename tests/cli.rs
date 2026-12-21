//! Black-box tests of the `informant` binary. Agents are fakes on temp-dir
//! sockets; nothing here touches a real daemon or agent.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use assert_cmd::Command;
use informant::application::ipc::{Envelope, Request, Response, RuleDto, encode_line};

type R = Result<(), Box<dyn std::error::Error>>;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/rules");

fn informant() -> Result<Command, Box<dyn std::error::Error>> {
    Ok(Command::cargo_bin("informant")?)
}

/// A tiny agent: answers every request with `Ok` and records each request.
struct FakeAgent {
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<Request>>>,
    thread: Option<JoinHandle<()>>,
    socket: PathBuf,
}

impl FakeAgent {
    fn start(dir: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let socket = dir.join("agent.sock");
        let listener = UnixListener::bind(&socket)?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (stop2, seen2) = (Arc::clone(&stop), Arc::clone(&seen));
        let thread = thread::spawn(move || {
            while !stop2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => serve(&stream, &seen2),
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

fn serve(stream: &std::os::unix::net::UnixStream, seen: &Mutex<Vec<Request>>) {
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
            Request::Snapshot(_) => Response::Snapshot(informant::application::ipc::SnapshotDto {
                mode: "alert".into(),
                daemon_online: true,
                profile: None,
                pending: Vec::new(),
            }),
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
fn agent_is_not_wired_yet_and_exits_3() -> R {
    let out = informant()?
        .args(["agent", "--socket", "/x.sock"])
        .output()?;
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8(out.stderr)?.contains("not wired up"));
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
fn importing_the_fixtures_saves_five_rules() -> R {
    let tmp = tempfile::tempdir()?;
    let agent = FakeAgent::start(tmp.path())?;
    informant()?
        .arg("--socket")
        .arg(&agent.socket)
        .args(["rules", "import", FIXTURES])
        .assert()
        .success();
    assert_eq!(saved(agent.finish()?).len(), 5);
    Ok(())
}

#[test]
fn a_malformed_file_fails_the_run_but_not_the_others() -> R {
    let tmp = tempfile::tempdir()?;
    let rules = tmp.path().join("rules");
    std::fs::create_dir(&rules)?;
    for entry in std::fs::read_dir(FIXTURES)? {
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
        .args(["--from", FIXTURES])
        .assert()
        .success();
    let direct = FakeAgent::start(tmp.path())?;
    informant()?
        .arg("--socket")
        .arg(&direct.socket)
        .args(["rules", "import", FIXTURES])
        .assert()
        .success();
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
    Ok(())
}
