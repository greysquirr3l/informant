//! Binding the unix socket the daemon dials.
//!
//! `/tmp` is world-writable and the daemon (root) connects to whatever sits
//! at the path, so binding is defensive (protocol.md section 10): the socket
//! is created under a private temporary name, restricted to mode 0600, and
//! only then renamed into place, so there is no window where another user can
//! connect. An existing path is replaced only when it is a dead socket we own.

use std::fs;
use std::io;
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener as StdListener, UnixStream as StdStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use thiserror::Error;
use tokio::net::UnixListener;

/// First descriptor systemd passes for socket activation.
const SD_LISTEN_FDS_START: RawFd = 3;

/// Why the socket could not be bound.
#[derive(Debug, Error)]
pub enum SocketError {
    /// Something that is not a socket sits at the path.
    #[error("{0}: exists and is not a socket")]
    NotASocket(PathBuf),
    /// A socket owned by another user sits at the path (possible squatter).
    #[error("{path}: socket is owned by uid {owner}, not by us (uid {me})")]
    ForeignOwner {
        /// The path.
        path: PathBuf,
        /// Owning uid of the existing socket.
        owner: u32,
        /// Our effective uid.
        me: u32,
    },
    /// A live process already listens there.
    #[error("{0}: another process is listening")]
    InUse(PathBuf),
    /// The path has no parent directory or file name.
    #[error("{0}: not a usable socket path")]
    BadPath(PathBuf),
    /// Any other I/O failure.
    #[error("{path}: {source}")]
    Io {
        /// The path involved.
        path: PathBuf,
        /// The underlying error.
        source: io::Error,
    },
}

/// Decide whether an existing path may be considered for replacement. Pure so
/// the foreign-owner case is testable without a second user.
fn check_existing(path: &Path, is_socket: bool, owner: u32, me: u32) -> Result<(), SocketError> {
    if !is_socket {
        return Err(SocketError::NotASocket(path.to_owned()));
    }
    if owner != me {
        return Err(SocketError::ForeignOwner {
            path: path.to_owned(),
            owner,
            me,
        });
    }
    Ok(())
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> SocketError {
    let path = path.to_owned();
    move |source| SocketError::Io { path, source }
}

/// Remove a stale socket of ours, or refuse.
fn clear_stale(path: &Path) -> Result<(), SocketError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io_err(path)(e)),
    };
    let me = rustix::process::geteuid().as_raw();
    check_existing(path, meta.file_type().is_socket(), meta.uid(), me)?;
    match StdStream::connect(path) {
        Ok(_) => Err(SocketError::InUse(path.to_owned())),
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
            fs::remove_file(path).map_err(io_err(path))
        }
        Err(e) => Err(io_err(path)(e)),
    }
}

/// Bind `path` with mode 0600. Must run inside a tokio runtime.
///
/// # Errors
/// Fails when the path is taken by a live listener, a foreign socket or a
/// non-socket, or on I/O errors. Nothing at the path is touched in the
/// refusal cases.
pub fn bind(path: &Path) -> Result<UnixListener, SocketError> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(SocketError::BadPath(path.to_owned()));
    };
    clear_stale(path)?;

    let mut staging_name = name.to_owned();
    staging_name.push(format!(".{}.tmp", std::process::id()));
    let staging = dir.join(staging_name);
    // A leftover from a crashed run of this very pid is ours to clear.
    match fs::remove_file(&staging) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_err(&staging)(e)),
    }

    let listener = StdListener::bind(&staging).map_err(io_err(&staging))?;
    let published = fs::set_permissions(&staging, fs::Permissions::from_mode(0o600))
        .and_then(|()| fs::rename(&staging, path))
        .and_then(|()| listener.set_nonblocking(true));
    if let Err(e) = published {
        // Best effort: the staging name is ours alone.
        let _ = fs::remove_file(&staging);
        return Err(io_err(path)(e));
    }
    UnixListener::from_std(listener).map_err(io_err(path))
}

/// The descriptor systemd passed for socket activation, if this process was
/// activated. `env` looks up an environment variable (injected for tests);
/// `pid` is our process id.
#[must_use]
pub fn activation_fd(env: impl Fn(&str) -> Option<String>, pid: u32) -> Option<RawFd> {
    let target = env("LISTEN_PID")?.parse::<u32>().ok()?;
    let count = env("LISTEN_FDS")?.parse::<i32>().ok()?;
    (target == pid && count >= 1).then_some(SD_LISTEN_FDS_START)
}

/// Set once the inherited descriptor has been adopted, so it can never be
/// wrapped (and later closed) twice.
static ACTIVATION_ADOPTED: AtomicBool = AtomicBool::new(false);

/// The listener systemd passed to this process, if any.
///
/// Returns `Ok(None)` when not socket-activated (the caller binds its own
/// socket) and also on a second call, since the descriptor can be owned once.
///
/// # Errors
///
/// Fails when the inherited descriptor cannot be made non-blocking, which
/// means it is not a usable socket.
pub fn from_activation(
    env: impl Fn(&str) -> Option<String>,
    pid: u32,
) -> Result<Option<UnixListener>, SocketError> {
    let Some(fd) = activation_fd(env, pid) else {
        return Ok(None);
    };
    if ACTIVATION_ADOPTED.swap(true, Ordering::SeqCst) {
        return Ok(None);
    }
    adopt(fd).map(Some)
}

/// Take ownership of `fd` as a unix listener.
#[expect(
    unsafe_code,
    reason = "the only way to take ownership of a descriptor inherited from systemd"
)]
fn adopt(fd: RawFd) -> Result<UnixListener, SocketError> {
    // SAFETY: the caller got `fd` from `activation_fd`, which only yields
    // descriptors when LISTEN_PID names this very process and LISTEN_FDS says
    // systemd passed at least one, so the descriptor is open and belongs to
    // us. `from_activation` guards with `ACTIVATION_ADOPTED` so ownership is
    // taken at most once; tests pass a descriptor they just detached.
    let listener = unsafe { StdListener::from_raw_fd(fd) };
    let path = PathBuf::from("<socket activation>");
    listener.set_nonblocking(true).map_err(io_err(&path))?;
    UnixListener::from_std(listener).map_err(io_err(&path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    type R = Result<(), Box<dyn std::error::Error>>;

    #[tokio::test]
    async fn adopted_descriptor_accepts_connections() -> R {
        use std::os::fd::IntoRawFd;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("activated.sock");
        let fd = StdListener::bind(&path)?.into_raw_fd();
        let listener = adopt(fd)?;
        let client = tokio::net::UnixStream::connect(&path).await?;
        let (_server_side, _) = listener.accept().await?;
        drop(client);
        Ok(())
    }

    #[test]
    fn adoption_ignores_other_pids() -> R {
        let env = |k: &str| match k {
            "LISTEN_PID" => Some("1".to_owned()),
            "LISTEN_FDS" => Some("2".to_owned()),
            _ => None,
        };
        assert!(from_activation(env, 2)?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn socket_is_created_private() -> R {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("osui.sock");
        let _listener = bind(&path)?;
        let mode = fs::metadata(&path)?.mode() & 0o777;
        assert_eq!(mode, 0o600);
        Ok(())
    }

    #[tokio::test]
    async fn dead_socket_of_ours_is_replaced() -> R {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("osui.sock");
        drop(StdListener::bind(&path)?);
        assert!(path.exists(), "dropping a listener leaves the file behind");
        let _listener = bind(&path)?;
        Ok(())
    }

    #[tokio::test]
    async fn live_socket_is_refused_and_left_alone() -> R {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("osui.sock");
        let live = StdListener::bind(&path)?;
        assert!(matches!(bind(&path), Err(SocketError::InUse(_))));
        assert!(path.exists());
        drop(live);
        Ok(())
    }

    #[tokio::test]
    async fn regular_file_is_refused() -> R {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("osui.sock");
        fs::write(&path, b"keep me")?;
        assert!(matches!(bind(&path), Err(SocketError::NotASocket(_))));
        assert_eq!(fs::read(&path)?, b"keep me");
        Ok(())
    }

    #[test]
    fn foreign_owner_is_refused() {
        let path = Path::new("/tmp/osui.sock");
        assert!(matches!(
            check_existing(path, true, 1001, 1000),
            Err(SocketError::ForeignOwner {
                owner: 1001,
                me: 1000,
                ..
            })
        ));
        assert!(check_existing(path, true, 1000, 1000).is_ok());
    }

    #[test]
    fn activation_requires_matching_pid_and_a_descriptor() {
        let env = |pid: &'static str, fds: &'static str| {
            move |key: &str| match key {
                "LISTEN_PID" => Some(pid.to_owned()),
                "LISTEN_FDS" => Some(fds.to_owned()),
                _ => None,
            }
        };
        assert_eq!(activation_fd(env("77", "1"), 77), Some(3));
        assert_eq!(activation_fd(env("78", "1"), 77), None);
        assert_eq!(activation_fd(env("77", "0"), 77), None);
        assert_eq!(activation_fd(|_| None, 77), None);
    }
}
