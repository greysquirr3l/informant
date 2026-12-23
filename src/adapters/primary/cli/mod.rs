//! The command line: clap arguments, command handlers, rule-file I/O and
//! logging setup. Raw argument strings are turned into typed values in
//! [`args`]; nothing below that sees a bare `String`.

pub mod args;
pub mod commands;
#[cfg(feature = "gui")]
pub mod display;
pub mod doctor;
pub mod logging;
pub mod rule_time;
pub mod rules_io;

pub use args::Cli;
pub use commands::{CliError, run};
