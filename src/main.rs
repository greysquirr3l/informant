//! `informant` binary: thin entry point over the CLI adapter.

use std::io::{self, Write};
use std::process::ExitCode;

use anyhow::Context;
use clap::Parser;
use informant::adapters::primary::cli::{self, Cli, CliError, logging};

fn main() -> ExitCode {
    let cli = Cli::parse();
    logging::init();
    let outcome = cli::run(cli, &mut io::stdout().lock())
        .map_err(anyhow::Error::new)
        .context("command failed");
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let code = err
                .downcast_ref::<CliError>()
                .map_or(1, CliError::exit_code);
            // Only the leaf message: it is written to be read by a person.
            let message = err
                .source()
                .map_or_else(|| err.to_string(), ToString::to_string);
            writeln!(io::stderr(), "informant: {message}").ok();
            ExitCode::from(code)
        }
    }
}
