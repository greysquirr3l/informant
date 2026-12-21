//! Runtime configuration: resolved paths, shutdown grace and startup errors.

use std::path::{Path, PathBuf};
use std::time::Duration;

use thiserror::Error;

use crate::adapters::primary::grpc::SocketError;
use crate::adapters::primary::ipc::socket_path;
use crate::adapters::secondary::blocklist_store::{self, BlocklistPaths};
use crate::adapters::secondary::config_file;
use crate::adapters::secondary::profiles_store;

/// How long shutdown waits for one owned task or connection to drain.
pub(crate) const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

/// Why the agent could not start or stopped with an error.
#[derive(Debug, Error)]
pub(crate) enum AgentError {
    /// `XDG_RUNTIME_DIR` is unset or not absolute.
    #[error("XDG_RUNTIME_DIR is not set; cannot place the window IPC socket")]
    NoRuntimeDir,
    /// Neither `XDG_STATE_HOME` nor `HOME` gives an absolute state directory.
    #[error("neither XDG_STATE_HOME nor HOME gives an absolute state directory")]
    NoStateDir,
    /// Neither `XDG_CONFIG_HOME` nor `HOME` gives an absolute config directory.
    #[error("neither XDG_CONFIG_HOME nor HOME gives an absolute config directory")]
    NoConfigDir,
    /// A unix socket could not be bound safely.
    #[error("cannot bind the {what} socket: {source}")]
    Socket {
        /// Which socket: `daemon` or `window IPC`.
        what: &'static str,
        /// Why the bind failed.
        #[source]
        source: SocketError,
    },
    /// The async runtime could not be created.
    #[error("cannot create the async runtime: {0}")]
    Runtime(String),
    /// The SQLite history store could not be opened.
    #[error("cannot open the history store at {path}: {reason}")]
    History {
        /// The database path.
        path: PathBuf,
        /// What the database reported.
        reason: String,
    },
    /// The settings file path is one the agent never uses.
    #[error("cannot use the settings file at {path}: {reason}")]
    Settings {
        /// The settings path.
        path: PathBuf,
        /// What the file system or parser reported.
        reason: String,
    },
    /// The profiles file path is one the agent never uses.
    #[error("cannot use the profiles file at {path}: {reason}")]
    Profiles {
        /// The profiles path.
        path: PathBuf,
        /// What the file system or parser reported.
        reason: String,
    },
    /// The blocklist metadata store cannot be built.
    #[error("cannot open the blocklist store: {0}")]
    BlocklistStore(String),
    /// The HTTPS client for blocklist fetches cannot be built.
    #[error("cannot build the blocklist fetcher: {0}")]
    BlocklistFetch(String),
    /// The window launcher cannot be built.
    #[error("cannot start the window launcher: {0}")]
    Launcher(String),
}

/// Everything the runtime needs to know before it binds a socket.
#[derive(Debug, Clone)]
pub(crate) struct AgentConfig {
    /// Daemon-facing gRPC socket (`/tmp/osui.sock` by default).
    pub(crate) daemon_socket: PathBuf,
    /// Window IPC socket (`$XDG_RUNTIME_DIR/informant/agent.sock`).
    pub(crate) ipc_socket: PathBuf,
    /// SQLite history under `$XDG_STATE_HOME/informant/history.sqlite3`,
    /// the same file the monitor and rule usage views read.
    pub(crate) history_path: PathBuf,
    /// Settings file under `$XDG_CONFIG_HOME/informant/`.
    pub(crate) config_path: PathBuf,
    /// Profiles and network bindings under `$XDG_CONFIG_HOME/informant/`.
    pub(crate) profiles_path: PathBuf,
    /// Blocklist metadata and list directories.
    pub(crate) blocklist_paths: BlocklistPaths,
    /// Local offset used for "yesterday at HH:MM" labels. The agent has no
    /// timezone database, so callers pass `0` unless they know better.
    pub(crate) utc_offset_secs: i32,
    /// Per-task drain budget on shutdown.
    pub(crate) shutdown_grace: Duration,
}

impl AgentConfig {
    /// Resolve the default paths from XDG variables, with `daemon_socket`
    /// supplied by the caller (the CLI's `--socket` override).
    ///
    /// `env` looks up a variable; empty and relative values are ignored, as
    /// the XDG specification requires.
    ///
    /// # Errors
    /// Fails with the specific missing directory: no runtime dir for the IPC
    /// socket, no state dir for history, or no config dir for settings and
    /// blocklists.
    pub(crate) fn resolve(
        daemon_socket: PathBuf,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, AgentError> {
        let absolute = |name: &str| env(name).filter(|value| Path::new(value).is_absolute());
        let runtime_dir = absolute("XDG_RUNTIME_DIR").ok_or(AgentError::NoRuntimeDir)?;
        let ipc_socket = socket_path(Path::new(&runtime_dir));
        let state_base = absolute("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| absolute("HOME").map(|home| Path::new(&home).join(".local/state")))
            .ok_or(AgentError::NoStateDir)?;
        let history_path = state_base.join("informant").join("history.sqlite3");
        let config_path =
            config_file::default_path(|key| env(key)).ok_or(AgentError::NoConfigDir)?;
        let profiles_path =
            profiles_store::default_path(|key| env(key)).ok_or(AgentError::NoConfigDir)?;
        let blocklist_paths =
            blocklist_store::default_paths(|key| env(key)).ok_or(AgentError::NoConfigDir)?;
        Ok(Self {
            daemon_socket,
            ipc_socket,
            history_path,
            config_path,
            profiles_path,
            blocklist_paths,
            utc_offset_secs: 0,
            shutdown_grace: DEFAULT_SHUTDOWN_GRACE,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |key| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn resolve_places_ipc_history_and_settings_under_xdg() -> R {
        let config = AgentConfig::resolve(
            PathBuf::from("/tmp/osui.sock"),
            env(&[
                ("XDG_RUNTIME_DIR", "/run/user/1000"),
                ("XDG_DATA_HOME", "/data"),
                ("XDG_STATE_HOME", "/state"),
                ("XDG_CONFIG_HOME", "/cfg"),
                ("HOME", "/home/u"),
            ]),
        )?;
        assert_eq!(config.daemon_socket, PathBuf::from("/tmp/osui.sock"));
        assert_eq!(
            config.ipc_socket,
            PathBuf::from("/run/user/1000/informant/agent.sock")
        );
        assert_eq!(
            config.history_path,
            PathBuf::from("/state/informant/history.sqlite3")
        );
        assert_eq!(
            config.config_path,
            PathBuf::from("/cfg/informant/config.toml")
        );
        assert_eq!(
            config.profiles_path,
            PathBuf::from("/cfg/informant/profiles.toml")
        );
        assert_eq!(
            config.blocklist_paths.metadata,
            PathBuf::from("/cfg/informant/blocklists.toml")
        );
        assert_eq!(
            config.blocklist_paths.data_dir,
            PathBuf::from("/data/informant/blocklists")
        );
        Ok(())
    }

    #[test]
    fn resolve_falls_back_to_home_and_reports_missing_runtime_dir() -> R {
        let config = AgentConfig::resolve(
            PathBuf::from("/tmp/x.sock"),
            env(&[("XDG_RUNTIME_DIR", "/run/user/1"), ("HOME", "/home/u")]),
        );
        let config = config?;
        assert_eq!(
            config.history_path,
            PathBuf::from("/home/u/.local/state/informant/history.sqlite3")
        );
        assert_eq!(
            config.config_path,
            PathBuf::from("/home/u/.config/informant/config.toml")
        );
        assert!(matches!(
            AgentConfig::resolve(PathBuf::from("/tmp/x.sock"), env(&[("HOME", "/home/u")])),
            Err(AgentError::NoRuntimeDir)
        ));
        // With no state directory and no HOME, the history path cannot resolve.
        assert!(matches!(
            AgentConfig::resolve(
                PathBuf::from("/tmp/x.sock"),
                env(&[("XDG_RUNTIME_DIR", "/run/user/1")])
            ),
            Err(AgentError::NoStateDir)
        ));
        Ok(())
    }
}
