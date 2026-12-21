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

/// Ask cargo to rerun when the commit changes. `.git/HEAD` only names the
/// branch, so a new commit on the same branch must be caught through the
/// resolved ref (or `packed-refs` when the ref is packed away).
fn watch_git_refs() {
    if Path::new(".git/HEAD").exists() {
        println!("cargo:rerun-if-changed=.git/HEAD");
    }
    let resolved = Command::new("git")
        .args(["rev-parse", "--symbolic-full-name", "HEAD"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok());
    if let Some(name) = resolved {
        let name = name.trim();
        if !name.is_empty() && name != "HEAD" {
            let ref_path = format!(".git/{name}");
            if Path::new(&ref_path).exists() {
                println!("cargo:rerun-if-changed={ref_path}");
            }
        }
    }
    if Path::new(".git/packed-refs").exists() {
        println!("cargo:rerun-if-changed=.git/packed-refs");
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
