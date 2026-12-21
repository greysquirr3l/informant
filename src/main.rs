//! `informant` binary: thin clap entry point.

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

/// Command-line interface.
#[derive(Debug, Parser)]
#[command(name = informant::domain::APP_NAME, version, about)]
struct Cli {
    /// Subcommand to run.
    #[command(subcommand)]
    command: Command,
}

/// Available subcommands.
#[derive(Debug, Subcommand)]
enum Command {
    /// Run the daemon-facing agent.
    Agent,
    /// Show live connection activity.
    Monitor,
    /// Show the prompt for a pending connection.
    Prompt {
        /// Identifier of the pending prompt.
        id: String,
    },
    /// Show agent status.
    Status,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let name = match cli.command {
        Command::Agent => "agent".to_owned(),
        Command::Monitor => "monitor".to_owned(),
        Command::Prompt { id } => format!("prompt {id}"),
        Command::Status => "status".to_owned(),
    };
    println_stub(&name).context("failed to write output")
}

/// Print a placeholder message for a not-yet-implemented subcommand.
fn println_stub(name: &str) -> Result<()> {
    use std::io::Write;
    writeln!(std::io::stdout(), "{name}: not implemented yet")?;
    Ok(())
}
