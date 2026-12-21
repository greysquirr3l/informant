//! Compiles `proto/ui.proto` with the pure-Rust `protox` compiler, so no
//! system `protoc` is needed. Server code is what the agent ships; client code
//! is generated too so the integration tests can play the daemon, and is dead
//! weight the optimiser drops from the release binary.
//!
//! Also exports `INFORMANT_GIT_HASH` for `--version`.

use std::error::Error;
use std::path::Path;
use std::process::Command;

/// Short commit hash, or `unknown` when git or a repository is missing.
fn git_hash() -> String {
    Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

/// Resolve a path inside the repository's git dirs with `git rev-parse`,
/// which also works in a linked worktree where `.git` is a file and the
/// shared refs live under the main checkout's common dir.
fn git_path(name: &str) -> Option<String> {
    Command::new("git")
        .args(["rev-parse", "--git-path", name])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn watch_if_exists(path: &str) {
    if Path::new(path).exists() {
        println!("cargo:rerun-if-changed={path}");
    }
}

/// Ask cargo to rerun when the commit changes. `HEAD` only names the branch,
/// so a new commit on the same branch must be caught through the resolved
/// ref (or `packed-refs` when the ref is packed away).
fn watch_git_refs() {
    if let Some(head) = git_path("HEAD") {
        watch_if_exists(&head);
    }
    let resolved = Command::new("git")
        .args(["rev-parse", "--symbolic-full-name", "HEAD"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok());
    if let Some(name) = resolved {
        let name = name.trim();
        if !name.is_empty()
            && name != "HEAD"
            && let Some(ref_path) = git_path(name)
        {
            watch_if_exists(&ref_path);
        }
    }
    if let Some(packed) = git_path("packed-refs") {
        watch_if_exists(&packed);
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=proto/ui.proto");
    println!("cargo:rerun-if-changed=build.rs");
    watch_git_refs();
    println!("cargo:rustc-env=INFORMANT_GIT_HASH={}", git_hash());
    let descriptors = protox::compile(["proto/ui.proto"], ["proto"])?;
    tonic_prost_build::configure()
        .build_client(true)
        .build_server(true)
        .compile_fds(descriptors)?;
    Ok(())
}
