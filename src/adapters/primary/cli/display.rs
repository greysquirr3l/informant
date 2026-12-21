//! Wayland display preflight for the window subcommands.
//!
//! The GPUI platform layer panics or starts a headless window loop when no
//! Wayland compositor can be reached, which on a CLI would print a Rust panic
//! or hang until killed. This module checks the display environment and the
//! socket before handing control to the windowing code, so a missing or bogus
//! display is a normal error with exit status 1.

use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};

use thiserror::Error;

/// Why a window cannot be opened in this session.
#[derive(Debug, Error)]
pub enum DisplayError {
    /// Neither `WAYLAND_SOCKET` nor `WAYLAND_DISPLAY` is set.
    #[error("no Wayland display in this session (WAYLAND_DISPLAY is not set)")]
    NoDisplay,
    /// A relative `WAYLAND_DISPLAY` needs `XDG_RUNTIME_DIR`.
    #[error("WAYLAND_DISPLAY is relative but XDG_RUNTIME_DIR is not set")]
    NoRuntimeDir,
    /// `WAYLAND_DISPLAY` is not a socket name this command will dial.
    #[error("WAYLAND_DISPLAY is not a plain socket name: {0}")]
    BadDisplay(String),
    /// `WAYLAND_SOCKET` is set to something that is not a descriptor number.
    #[error("WAYLAND_SOCKET is set to {0:?}, which is not a file descriptor number")]
    BadSocket(String),
    /// The Wayland socket could not be reached.
    #[error("cannot connect to the Wayland display at {}: {reason}", .path.display())]
    Unreachable {
        /// Socket path tried.
        path: PathBuf,
        /// OS error text.
        reason: String,
    },
}

/// Resolve the Wayland socket path from an environment getter.
///
/// `WAYLAND_SOCKET` is an already-connected fd passed by the compositor, so
/// it needs no path; a numeric value is accepted and checked by the windowing
/// code. Otherwise `WAYLAND_DISPLAY` is resolved against a non-empty
/// `XDG_RUNTIME_DIR`, or used as is when it is absolute. A relative display
/// must be one plain path component so it cannot escape the runtime dir.
fn socket_path<F>(lookup: F) -> Result<Option<PathBuf>, DisplayError>
where
    F: Fn(&str) -> Option<String>,
{
    let non_empty = |name: &str| lookup(name).filter(|value| !value.is_empty());
    if let Some(fd) = non_empty("WAYLAND_SOCKET") {
        return if fd.parse::<u32>().is_ok() {
            Ok(None)
        } else {
            Err(DisplayError::BadSocket(fd))
        };
    }
    let display = non_empty("WAYLAND_DISPLAY").ok_or(DisplayError::NoDisplay)?;
    let path = Path::new(&display);
    if path.is_absolute() {
        return Ok(Some(path.to_owned()));
    }
    let mut parts = path.components();
    let plain = matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none();
    if !plain {
        return Err(DisplayError::BadDisplay(display));
    }
    let runtime = non_empty("XDG_RUNTIME_DIR").ok_or(DisplayError::NoRuntimeDir)?;
    Ok(Some(Path::new(&runtime).join(path)))
}

fn check_connect(path: &Path) -> Result<(), DisplayError> {
    UnixStream::connect(path)
        .map(drop)
        .map_err(|error| DisplayError::Unreachable {
            path: path.to_owned(),
            reason: error.to_string(),
        })
}

/// Check that this session has a Wayland display to open a window on.
///
/// # Errors
/// [`DisplayError`] when the environment names no compositor or the socket
/// cannot be connected to.
pub fn ensure_display() -> Result<(), DisplayError> {
    socket_path(|name| std::env::var(name).ok())?.map_or(Ok(()), |path| check_connect(&path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::os::unix::net::UnixListener;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn missing_display_is_refused() -> R {
        let err = socket_path(env_of(&[])).err().ok_or("accepted")?;
        assert!(matches!(err, DisplayError::NoDisplay));
        assert!(err.to_string().contains("WAYLAND_DISPLAY"));
        // An empty value is the same as unset.
        let err = socket_path(env_of(&[("WAYLAND_DISPLAY", "")]))
            .err()
            .ok_or("accepted")?;
        assert!(matches!(err, DisplayError::NoDisplay));
        Ok(())
    }

    #[test]
    fn relative_display_needs_runtime_dir_and_resolves_under_it() -> R {
        let no_runtime = socket_path(env_of(&[("WAYLAND_DISPLAY", "wayland-0")]))
            .err()
            .ok_or("accepted")?;
        assert!(matches!(no_runtime, DisplayError::NoRuntimeDir));
        let resolved = socket_path(env_of(&[
            ("WAYLAND_DISPLAY", "wayland-0"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ]))?
        .ok_or("no path")?;
        assert_eq!(resolved, Path::new("/run/user/1000/wayland-0"));
        Ok(())
    }

    #[test]
    fn display_paths_cannot_escape_or_use_a_bogus_socket_fd() -> R {
        let absolute =
            socket_path(env_of(&[("WAYLAND_DISPLAY", "/tmp/wl-0")]))?.ok_or("no path")?;
        assert_eq!(absolute, Path::new("/tmp/wl-0"));
        for bad in ["../etc", "a/b", ".", ".."] {
            let err = socket_path(env_of(&[
                ("WAYLAND_DISPLAY", bad),
                ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ]))
            .err()
            .ok_or("accepted")?;
            assert!(matches!(err, DisplayError::BadDisplay(_)), "{bad}");
        }
        assert!(socket_path(env_of(&[("WAYLAND_SOCKET", "3")]))?.is_none());
        let err = socket_path(env_of(&[("WAYLAND_SOCKET", "bogus")]))
            .err()
            .ok_or("accepted")?;
        assert!(matches!(err, DisplayError::BadSocket(_)));
        Ok(())
    }

    #[test]
    fn missing_or_unconnectable_socket_is_an_error_not_a_panic() -> R {
        let tmp = tempfile::tempdir()?;
        let missing = tmp.path().join("wayland-99");
        let err = check_connect(&missing).err().ok_or("accepted")?;
        assert!(matches!(err, DisplayError::Unreachable { .. }));
        assert!(err.to_string().contains("wayland-99"));
        let live = tmp.path().join("wayland-0");
        let listener = UnixListener::bind(&live)?;
        check_connect(&live)?;
        drop(listener);
        Ok(())
    }
}
