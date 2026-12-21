//! Compiles `proto/ui.proto` with the pure-Rust `protox` compiler, so no
//! system `protoc` is needed. Server code is what the agent ships; client code
//! is generated too so the integration tests can play the daemon, and is dead
//! weight the optimiser drops from the release binary.

use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=proto/ui.proto");
    let descriptors = protox::compile(["proto/ui.proto"], ["proto"])?;
    tonic_prost_build::configure()
        .build_client(true)
        .build_server(true)
        .compile_fds(descriptors)?;
    Ok(())
}
