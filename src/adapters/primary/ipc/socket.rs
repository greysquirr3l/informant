//! Where the agent socket lives and how it is bound.

use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use tokio::net::UnixListener;

use crate::adapters::primary::grpc::{SocketError, bind};

/// `<runtime_dir>/informant/agent.sock`.
#[must_use]
pub fn socket_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("informant").join("agent.sock")
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> SocketError {
    let path = path.to_owned();
    move |source| SocketError::Io { path, source }
}

/// Make sure `dir` exists, is a real directory of ours, and is mode 0700.
fn prepare_dir(dir: &Path) -> Result<(), SocketError> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(io_err(dir)(e)),
    }
    let meta = fs::symlink_metadata(dir).map_err(io_err(dir))?;
    if !meta.is_dir() {
        return Err(SocketError::BadPath(dir.to_owned()));
    }
    let me = rustix::process::geteuid().as_raw();
    if meta.uid() != me {
        return Err(SocketError::ForeignOwner {
            path: dir.to_owned(),
            owner: meta.uid(),
            me,
        });
    }
    if meta.mode() & 0o777 != 0o700 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(io_err(dir))?;
    }
    Ok(())
}

/// Bind the agent socket at `path`, parent directory 0700, socket 0600.
///
/// Uses the same staged bind as the gRPC socket: a stale socket of ours is
/// replaced, a live or foreign one refused. Must run inside a tokio runtime.
///
/// # Errors
/// Fails when the directory or socket cannot be prepared safely.
pub fn bind_private(path: &Path) -> Result<UnixListener, SocketError> {
    let dir = path
        .parent()
        .ok_or_else(|| SocketError::BadPath(path.to_owned()))?;
    prepare_dir(dir)?;
    bind(path)
}
