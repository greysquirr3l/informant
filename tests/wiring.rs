//! End-to-end wiring test for the primary user flow.
//!
//! Starts the real `informant agent` subcommand on temp-dir sockets with an
//! isolated XDG layout and no session/system bus, then drives it through the
//! `informant` CLI over the window IPC socket: status, mode change, config
//! persistence, the rules query while the daemon is offline, graceful SIGTERM
//! shutdown, socket release, the shared history path, and mode restore on the
//! next start. Nothing here touches the user's real agent, daemon or buses.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

type R = Result<(), Box<dyn std::error::Error>>;

const BIN: &str = env!("CARGO_BIN_EXE_informant");
const START_TIMEOUT: Duration = Duration::from_secs(20);
const STOP_TIMEOUT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(20);

struct Layout {
    _tmp: tempfile::TempDir,
    runtime: PathBuf,
    config: PathBuf,
    data: PathBuf,
    state: PathBuf,
    daemon_socket: PathBuf,
    ipc_socket: PathBuf,
    absent_bus: PathBuf,
}

impl Layout {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_owned();
        let runtime = root.join("runtime");
        std::fs::create_dir(&runtime)?;
        let config = root.join("config");
        let data = root.join("data");
        let state = root.join("state");
        let daemon_socket = root.join("osui.sock");
        let ipc_socket = runtime.join("informant").join("agent.sock");
        let absent_bus = root.join("no-bus");
        Ok(Self {
            _tmp: tmp,
            runtime,
            config,
            data,
            state,
            daemon_socket,
            ipc_socket,
            absent_bus,
        })
    }

    fn config_file(&self) -> PathBuf {
        self.config.join("informant").join("config.toml")
    }

    fn history_file(&self) -> PathBuf {
        self.state.join("informant").join("history.sqlite3")
    }

    fn legacy_history_file(&self) -> PathBuf {
        self.data.join("informant").join("history.db")
    }
}

/// Owns the spawned agent process; dropping it kills the child so a failed
/// assertion cannot leak a running agent.
struct AgentGuard {
    child: Option<Child>,
}

impl AgentGuard {
    fn spawn(layout: &Layout) -> Result<Self, Box<dyn std::error::Error>> {
        let bus = format!("unix:path={}", layout.absent_bus.display());
        let child = Command::new(BIN)
            .arg("--socket")
            .arg(&layout.daemon_socket)
            .arg("agent")
            .env("XDG_RUNTIME_DIR", &layout.runtime)
            .env("XDG_CONFIG_HOME", &layout.config)
            .env("XDG_DATA_HOME", &layout.data)
            .env("XDG_STATE_HOME", &layout.state)
            .env("DBUS_SESSION_BUS_ADDRESS", &bus)
            .env("DBUS_SYSTEM_BUS_ADDRESS", &bus)
            .env_remove("LISTEN_FDS")
            .env_remove("LISTEN_PID")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self { child: Some(child) })
    }

    fn wait_ready(&mut self, layout: &Layout) -> Result<(), Box<dyn std::error::Error>> {
        let start = Instant::now();
        loop {
            if layout.daemon_socket.exists() && layout.ipc_socket.exists() {
                return Ok(());
            }
            if let Some(child) = self.child.as_mut()
                && let Some(status) = child.try_wait()?
            {
                return Err(format!("agent exited before serving: {status}").into());
            }
            if start.elapsed() > START_TIMEOUT {
                return Err("agent did not bind its sockets in time".into());
            }
            std::thread::sleep(POLL);
        }
    }

    fn stop(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let Some(mut child) = self.child.take() else {
            return Ok(());
        };
        let pid = child.id().to_string();
        let killed = Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .is_ok_and(|status| status.success());
        if !killed {
            let _ = child.kill();
            let _ = child.wait();
            return Err("could not send SIGTERM to the agent".into());
        }
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!("agent exited with {status}").into())
                };
            }
            if start.elapsed() > STOP_TIMEOUT {
                let _ = child.kill();
                let _ = child.wait();
                return Err("agent did not stop after SIGTERM".into());
            }
            std::thread::sleep(POLL);
        }
    }
}

impl Drop for AgentGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn cli(socket: &Path, args: &[&str]) -> Result<Output, Box<dyn std::error::Error>> {
    let output = Command::new(BIN)
        .arg("--socket")
        .arg(socket)
        .args(args)
        .env_remove("XDG_RUNTIME_DIR")
        .output()?;
    Ok(output)
}

fn snapshot_with_mode(
    socket: &Path,
    expected_mode: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let output = cli(socket, &["status", "--json"])?;
    if !output.status.success() {
        return Err(format!("status failed: {}", String::from_utf8_lossy(&output.stderr)).into());
    }
    let value: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let mode = value
        .get("mode")
        .and_then(serde_json::Value::as_str)
        .ok_or("snapshot has no mode")?;
    assert_eq!(mode, expected_mode, "{value}");
    let online = value
        .get("daemon_online")
        .and_then(serde_json::Value::as_bool)
        .ok_or("snapshot has no daemon_online")?;
    assert!(!online, "no daemon is attached in this test");
    let pending_len = value
        .get("pending")
        .and_then(serde_json::Value::as_array)
        .map(Vec::len)
        .ok_or("snapshot has no pending array")?;
    assert_eq!(pending_len, 0);
    Ok(())
}

#[test]
fn primary_flow_agent_cli_ipc_history_and_mode_persistence() -> R {
    let layout = Layout::new()?;

    let mut agent = AgentGuard::spawn(&layout)?;
    agent.wait_ready(&layout)?;

    // Entry point -> CLI -> IPC -> SnapshotSource: the default starts in Alert.
    snapshot_with_mode(&layout.ipc_socket, "alert")?;

    // CLI -> IPC -> ModeCommands -> ModeController -> SetMode -> ConfigFile.
    let mode = cli(&layout.ipc_socket, &["mode", "silent-deny"])?;
    assert!(
        mode.status.success(),
        "{}",
        String::from_utf8_lossy(&mode.stderr)
    );
    assert!(String::from_utf8_lossy(&mode.stdout).contains("mode set to silent-deny"));
    snapshot_with_mode(&layout.ipc_socket, "silent-deny")?;

    let config = std::fs::read_to_string(layout.config_file())?;
    assert!(config.contains("mode = \"silent-deny\""), "{config}");

    // The rules query reaches the agent and reports an offline daemon rather
    // than an empty list (exit 4, with the --dir hint).
    let rules = cli(&layout.ipc_socket, &["rules", "list"])?;
    assert_eq!(rules.status.code(), Some(4));
    let err = String::from_utf8_lossy(&rules.stderr);
    assert!(err.contains("--dir"), "{err}");

    // Graceful SIGTERM: both sockets are released and the shared history file
    // is created where the monitor and rules views read it.
    agent.stop()?;
    assert!(!layout.daemon_socket.exists(), "daemon socket left behind");
    assert!(!layout.ipc_socket.exists(), "IPC socket left behind");
    assert!(
        layout.history_file().exists(),
        "history missing at {}",
        layout.history_file().display()
    );
    assert!(
        !layout.legacy_history_file().exists(),
        "history written to the old data-dir path"
    );

    // A second start restores the persisted mode through the same entry point.
    let mut restored = AgentGuard::spawn(&layout)?;
    restored.wait_ready(&layout)?;
    snapshot_with_mode(&layout.ipc_socket, "silent-deny")?;
    restored.stop()?;

    Ok(())
}
