//! Owning launcher for `informant prompt <id>` child processes.
//!
//! The agent holds one launcher for its whole lifetime and remains its only
//! owner: every spawned window is kept in a bounded queue and killed/reaped on
//! shutdown, so a `Details…` click can never leave an orphaned window behind.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::application::prompt_flow::{LaunchError, WindowLauncher};
use crate::application::prompt_notify::ActivationToken;
use crate::domain::prompt::PromptId;

/// Most prompt windows kept alive at once; opening another retires the oldest.
pub const MAX_CHILDREN: usize = 8;

/// Spawns the prompt window binary and owns the children it starts.
#[derive(Debug)]
pub struct ChildWindowLauncher {
    exe: PathBuf,
    socket: Option<PathBuf>,
    children: Mutex<VecDeque<Child>>,
}

fn command_args(id: PromptId, socket: Option<&Path>) -> Vec<OsString> {
    let mut args = Vec::with_capacity(4);
    if let Some(socket) = socket {
        args.push(OsString::from("--socket"));
        args.push(socket.as_os_str().to_owned());
    }
    args.push(OsString::from("prompt"));
    args.push(OsString::from(id.0.to_string()));
    args
}

/// The child process command. A token goes in `XDG_ACTIVATION_TOKEN`, which
/// the window's toolkit consumes at start-up; without one the variable is
/// removed so a stale value from the agent's own environment never leaks.
fn window_command(exe: &Path, args: &[OsString], activation: Option<&ActivationToken>) -> Command {
    let mut command = Command::new(exe);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // Window start-up failures (no Wayland display, no GPU) go to the
        // agent's journal instead of vanishing.
        .stderr(Stdio::inherit());
    match activation {
        Some(token) => command.env("XDG_ACTIVATION_TOKEN", token.as_str()),
        None => command.env_remove("XDG_ACTIVATION_TOKEN"),
    };
    command
}

fn monitor_args(socket: Option<&Path>, tab: Option<&str>) -> Vec<OsString> {
    let mut args = Vec::with_capacity(7);
    if let Some(socket) = socket {
        args.push(OsString::from("--socket"));
        args.push(socket.as_os_str().to_owned());
    }
    args.push(OsString::from("monitor"));
    if let Some(tab) = tab {
        args.push(OsString::from("--tab"));
        args.push(OsString::from(tab));
    }
    // The tray opens the monitor as a deep link into a specific connection:
    // skip the launch splash so the user lands on the app immediately.
    args.push(OsString::from("--no-splash"));
    args
}

fn control_center_args(socket: Option<&Path>) -> Vec<OsString> {
    let mut args = Vec::with_capacity(3);
    if let Some(socket) = socket {
        args.push(OsString::from("--socket"));
        args.push(socket.as_os_str().to_owned());
    }
    args.push(OsString::from("control-center"));
    args
}

impl ChildWindowLauncher {
    /// A launcher for `exe`, passing `socket` to each child when given.
    #[must_use]
    pub fn new(exe: impl Into<PathBuf>, socket: Option<PathBuf>) -> Self {
        Self {
            exe: exe.into(),
            socket,
            children: Mutex::new(VecDeque::new()),
        }
    }

    /// A launcher for the running `informant` binary.
    ///
    /// # Errors
    ///
    /// Returns `LaunchError` when the current executable path cannot be read.
    pub fn from_current_exe(socket: Option<PathBuf>) -> Result<Self, LaunchError> {
        std::env::current_exe()
            .map(|exe| Self::new(exe, socket))
            .map_err(|error| LaunchError(error.to_string()))
    }

    fn lock(&self) -> MutexGuard<'_, VecDeque<Child>> {
        self.children.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn spawn_with_args(&self, args: &[OsString]) -> Result<(), LaunchError> {
        self.spawn_activated(args, None)
    }

    fn spawn_activated(
        &self,
        args: &[OsString],
        activation: Option<&ActivationToken>,
    ) -> Result<(), LaunchError> {
        let child = window_command(&self.exe, args, activation)
            .spawn()
            .map_err(|error| LaunchError(error.to_string()))?;
        let mut children = self.lock();
        // Retire finished children first so the cap counts only live windows.
        let mut kept = VecDeque::with_capacity(children.len().saturating_add(1));
        while let Some(mut old) = children.pop_front() {
            match old.try_wait() {
                Ok(Some(_)) => {}
                Ok(None) => kept.push_back(old),
                Err(_) => {
                    let _ = old.kill();
                    let _ = old.wait();
                }
            }
        }
        *children = kept;
        while children.len() >= MAX_CHILDREN {
            let Some(mut oldest) = children.pop_front() else {
                break;
            };
            let _ = oldest.kill();
            let _ = oldest.wait();
        }
        children.push_back(child);
        drop(children);
        Ok(())
    }

    /// Open the monitor window as an owned child process.
    ///
    /// # Errors
    /// Returns `LaunchError` when the process cannot be started.
    pub fn open_monitor(&self) -> Result<(), LaunchError> {
        let args = monitor_args(self.socket.as_deref(), None);
        self.spawn_with_args(&args)
    }

    /// Open the monitor window on its Rules tab as an owned child process.
    ///
    /// # Errors
    /// Returns `LaunchError` when the process cannot be started.
    pub fn open_monitor_rules(&self) -> Result<(), LaunchError> {
        let args = monitor_args(self.socket.as_deref(), Some("rules"));
        self.spawn_with_args(&args)
    }

    /// Open the Control Center popover as an owned child process.
    ///
    /// # Errors
    /// Returns `LaunchError` when the process cannot be started.
    pub fn open_control_center(&self) -> Result<(), LaunchError> {
        let args = control_center_args(self.socket.as_deref());
        self.spawn_with_args(&args)
    }

    /// Open the monitor on its Settings tab as an owned child process.
    ///
    /// # Errors
    /// Returns `LaunchError` when the process cannot be started.
    pub fn open_settings(&self) -> Result<(), LaunchError> {
        let args = monitor_args(self.socket.as_deref(), Some("settings"));
        self.spawn_with_args(&args)
    }

    /// Kill and reap every child still running.
    pub fn shutdown(&self) {
        let mut children = self.lock();
        while let Some(mut child) = children.pop_front() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Number of child handles currently retained.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn live_count(&self) -> usize {
        self.lock().len()
    }
}

impl Drop for ChildWindowLauncher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl WindowLauncher for ChildWindowLauncher {
    fn open_prompt(
        &self,
        id: PromptId,
        activation: Option<&ActivationToken>,
    ) -> Result<(), LaunchError> {
        let args = command_args(id, self.socket.as_deref());
        self.spawn_activated(&args, activation)
    }
}

#[cfg(test)]
mod tests {
    #[derive(Debug, PartialEq, Eq)]
    enum EnvChange {
        Untouched,
        Removed,
        Set(String),
    }

    fn env_change(command: &Command, key: &str) -> EnvChange {
        command.get_envs().find(|(name, _)| *name == key).map_or(
            EnvChange::Untouched,
            |(_, value)| {
                value.map_or(EnvChange::Removed, |v| {
                    EnvChange::Set(v.to_string_lossy().into_owned())
                })
            },
        )
    }

    #[test]
    fn a_token_reaches_the_child_and_its_absence_clears_a_stale_one() -> R {
        let token = ActivationToken::try_from("tok-9".to_owned())?;
        let with = window_command(Path::new("informant"), &[], Some(&token));
        assert_eq!(
            env_change(&with, "XDG_ACTIVATION_TOKEN"),
            EnvChange::Set("tok-9".to_owned())
        );
        let without = window_command(Path::new("informant"), &[], None);
        assert_eq!(
            env_change(&without, "XDG_ACTIVATION_TOKEN"),
            EnvChange::Removed,
            "an inherited token is removed"
        );
        Ok(())
    }

    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn args_place_the_socket_before_the_subcommand() {
        let args = command_args(
            PromptId(7),
            Some(Path::new("/run/user/1000/informant/agent.sock")),
        );
        assert_eq!(
            args,
            vec![
                OsString::from("--socket"),
                OsString::from("/run/user/1000/informant/agent.sock"),
                OsString::from("prompt"),
                OsString::from("7"),
            ]
        );
        assert_eq!(
            command_args(PromptId(2), None),
            vec![OsString::from("prompt"), OsString::from("2")]
        );
    }

    #[test]
    fn control_center_and_rules_args_place_the_subcommand_first() {
        assert_eq!(
            control_center_args(Some(Path::new("/run/a.sock"))),
            vec![
                OsString::from("--socket"),
                OsString::from("/run/a.sock"),
                OsString::from("control-center"),
            ]
        );
        assert_eq!(
            monitor_args(Some(Path::new("/run/a.sock")), Some("rules")),
            vec![
                OsString::from("--socket"),
                OsString::from("/run/a.sock"),
                OsString::from("monitor"),
                OsString::from("--tab"),
                OsString::from("rules"),
                OsString::from("--no-splash"),
            ]
        );
        assert_eq!(
            monitor_args(None, None),
            vec![OsString::from("monitor"), OsString::from("--no-splash")]
        );
    }

    #[test]
    fn the_tray_monitor_launch_skips_the_splash() {
        assert_eq!(
            monitor_args(Some(Path::new("/run/user/1000/informant/agent.sock")), None),
            vec![
                OsString::from("--socket"),
                OsString::from("/run/user/1000/informant/agent.sock"),
                OsString::from("monitor"),
                OsString::from("--no-splash"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_kills_and_reaps_a_live_child() -> R {
        let launcher = ChildWindowLauncher::new("sleep", None);
        launcher.spawn_with_args(&[OsString::from("30")])?;
        assert_eq!(launcher.live_count(), 1);
        launcher.shutdown();
        assert_eq!(launcher.live_count(), 0);
        Ok(())
    }
}
