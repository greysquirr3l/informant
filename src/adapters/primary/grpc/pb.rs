//! Types and server stubs generated from `proto/ui.proto` (package `protocol`).
//!
//! Never expose these outside `adapters::primary::grpc`; convert at the
//! boundary in `convert.rs`.

#![expect(unreachable_pub, reason = "generated code marks everything pub")]
#![expect(clippy::pedantic, clippy::nursery, reason = "generated")]
#![expect(
    dead_code,
    reason = "generated code exposes more than the adapter uses"
)]

include!(concat!(env!("OUT_DIR"), "/protocol.rs"));
