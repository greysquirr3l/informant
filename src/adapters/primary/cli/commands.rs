//! Command handlers and the typed error the process exit code comes from.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use thiserror::Error;
use tracing::debug;

use crate::adapters::primary::cli::args::{
    Cli, Command, ExportArgs, ImportArgs, ModeArgs, MonitorArgs, PauseArgs, PromptArgs,
    RulesCommand, RulesDirArgs, StatusArgs,
};
use crate::adapters::primary::cli::rules_io::{self, DEFAULT_RULES_DIR, ListError};
use crate::adapters::primary::ipc::socket_path;
use crate::adapters::secondary::agent_client::{AgentClient, ClientError};
use crate::application::ipc::{Request, Response, SnapshotDto};
use crate::domain::tidy::rule_summary;

/// Everything a command can fail with. [`CliError::exit_code`] picks the
/// process exit status.
#[derive(Debug, Error)]
pub enum CliError {
    /// No agent is listening on the socket.
    #[error(
        "informant agent is not running (no socket at {}); start it with: systemctl --user start informant.service",
        .0.display()
    )]
    AgentNotRunning(PathBuf),
    /// The socket exists but this user cannot open it.
    #[error("cannot open the informant agent socket at {} (permission denied)", .0.display())]
    SocketDenied(PathBuf),
    /// `XDG_RUNTIME_DIR` is unset and no `--socket` was given.
    #[error("XDG_RUNTIME_DIR is not set; pass --socket <path>")]
    NoRuntimeDir,
    /// Talking to the agent failed after connecting.
    #[error("{0}")]
    Agent(#[from] ClientError),
    /// The agent refused a command.
    #[error("agent refused the request ({code}): {message}")]
    Refused {
        /// Machine-readable code from the agent.
        code: String,
        /// Human-readable detail.
        message: String,
    },
    /// The agent answered with something this command cannot use.
    #[error("unexpected reply from the agent")]
    UnexpectedReply,
    /// A rules path could not be read.
    #[error("{0}")]
    List(#[from] ListError),
    /// Writing output failed.
    #[error("cannot write output: {0}")]
    Output(#[from] io::Error),
    /// The export destination is somewhere the CLI never writes.
    #[error("refusing to write rules under {}", .0.display())]
    ForbiddenDestination(PathBuf),
    /// Some rule files could not be processed; details were printed already.
    #[error("{failed} of {total} rule files failed")]
    RulesFailed {
        /// Files that failed.
        failed: usize,
        /// Files looked at.
        total: usize,
    },
    /// The subcommand exists but its runtime is not wired into the binary yet.
    #[error("{0} is not wired up in this build yet")]
    NotWiredYet(&'static str),
    /// Built without the `gui` feature.
    #[error("{0} needs the GUI; rebuild with: cargo install --features gui")]
    GuiDisabled(&'static str),
    /// A window could not be opened.
    #[error("could not open {what}: {reason}")]
    Window {
        /// Which window was asked for.
        what: &'static str,
        /// Why it did not open.
        reason: String,
    },
}

impl CliError {
    /// Process exit status: 1 failure, 3 not available in this build,
    /// 4 agent not reachable. clap itself exits 2 on bad arguments.
    #[must_use]
    pub const fn exit_code(&self) -> u8 {
        match self {
            Self::NotWiredYet(_) | Self::GuiDisabled(_) => 3,
            Self::AgentNotRunning(_) | Self::SocketDenied(_) | Self::NoRuntimeDir => 4,
            _ => 1,
        }
    }
}

/// Arguments of the agent entry point.
#[derive(Debug)]
pub struct AgentArgs {
    /// Socket the agent will serve.
    pub socket: PathBuf,
}

/// Hook for `informant agent`. The runtime (daemon link, notifications,
/// tray, IPC server) is assembled by a later task; this is the one place it
/// plugs in.
///
/// # Errors
/// Always [`CliError::NotWiredYet`] until that task lands.
pub fn run_agent(args: &AgentArgs) -> Result<(), CliError> {
    debug!(socket = %args.socket.display(), "agent entry point reached");
    Err(CliError::NotWiredYet("the agent runtime"))
}

/// Hook for `informant monitor`.
///
/// # Errors
/// [`CliError::NotWiredYet`] with the `gui` feature (the monitor window plugs
/// in here), [`CliError::GuiDisabled`] without it, and [`CliError::Window`]
/// when `--gallery` cannot open its window.
pub fn run_monitor(args: &MonitorArgs) -> Result<(), CliError> {
    debug!(gallery = args.gallery, "monitor window requested");
    if args.gallery {
        return gallery();
    }
    gui_hook("the monitor")
}

/// Hook for `informant prompt <id>`.
///
/// # Errors
/// [`CliError::NotWiredYet`] with the `gui` feature (the window code plugs in
/// here), [`CliError::GuiDisabled`] without it.
pub fn run_prompt(args: &PromptArgs) -> Result<(), CliError> {
    debug!(prompt = args.id.0, "prompt window requested");
    gui_hook("the prompt window")
}

#[cfg(feature = "gui")]
const fn gui_hook(what: &'static str) -> Result<(), CliError> {
    Err(CliError::NotWiredYet(what))
}

#[cfg(not(feature = "gui"))]
const fn gui_hook(what: &'static str) -> Result<(), CliError> {
    Err(CliError::GuiDisabled(what))
}

#[cfg(feature = "gui")]
fn gallery() -> Result<(), CliError> {
    crate::adapters::primary::gui::gallery::run_gallery().map_err(|error| CliError::Window {
        what: "the component gallery",
        reason: error.to_string(),
    })
}

#[cfg(not(feature = "gui"))]
const fn gallery() -> Result<(), CliError> {
    Err(CliError::GuiDisabled("the gallery"))
}

/// Run the parsed command line, writing normal output to `out`.
///
/// # Errors
/// Any [`CliError`]; the caller maps it to an exit status.
pub fn run(cli: Cli, out: &mut impl Write) -> Result<(), CliError> {
    let socket = match cli.socket {
        Some(path) => path,
        None => default_socket()?,
    };
    match cli.command {
        Command::Agent => run_agent(&AgentArgs { socket }),
        Command::Monitor(args) => run_monitor(&args),
        Command::Prompt(args) => run_prompt(&args),
        Command::Status(args) => status(&socket, &args, out),
        Command::Rules(RulesCommand::List(args)) => rules_list(&args, out),
        Command::Rules(RulesCommand::Export(args)) => rules_export(&args, out),
        Command::Rules(RulesCommand::Import(args)) => rules_import(&socket, &args, out),
        Command::Mode(args) => set_mode(&socket, &args, out),
        Command::Pause(args) => pause(&socket, &args, out),
    }
}

fn default_socket() -> Result<PathBuf, CliError> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .ok_or(CliError::NoRuntimeDir)?;
    Ok(socket_path(Path::new(&dir)))
}

fn connect(socket: &Path) -> Result<AgentClient, CliError> {
    AgentClient::connect(socket).map_err(|err| match err {
        ClientError::Io(io) if io.kind() == io::ErrorKind::PermissionDenied => {
            CliError::SocketDenied(socket.to_owned())
        }
        ClientError::Io(io)
            if matches!(
                io.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            CliError::AgentNotRunning(socket.to_owned())
        }
        other => CliError::Agent(other),
    })
}

fn expect_ok(client: &mut AgentClient, request: &Request) -> Result<(), CliError> {
    match client.request(request)? {
        Response::Ok => Ok(()),
        Response::Error { code, message } => Err(CliError::Refused { code, message }),
        _ => Err(CliError::UnexpectedReply),
    }
}

fn status(socket: &Path, args: &StatusArgs, out: &mut impl Write) -> Result<(), CliError> {
    let mut client = connect(socket)?;
    let snapshot = match client.request(&Request::snapshot())? {
        Response::Snapshot(snapshot) => snapshot,
        Response::Error { code, message } => return Err(CliError::Refused { code, message }),
        _ => return Err(CliError::UnexpectedReply),
    };
    if args.json {
        serde_json::to_writer_pretty(&mut *out, &snapshot).map_err(io::Error::from)?;
        writeln!(out)?;
    } else {
        write_status(&snapshot, out)?;
    }
    Ok(())
}

fn write_status(snapshot: &SnapshotDto, out: &mut impl Write) -> io::Result<()> {
    let daemon = if snapshot.daemon_online {
        "connected"
    } else {
        "not connected"
    };
    writeln!(out, "daemon:  {daemon}")?;
    writeln!(out, "mode:    {}", snapshot.mode)?;
    if let Some(profile) = &snapshot.profile {
        writeln!(out, "profile: {profile}")?;
    }
    writeln!(out, "pending: {}", snapshot.pending.len())?;
    for prompt in &snapshot.pending {
        writeln!(
            out,
            "  #{} {} -> {} ({}s ago)",
            prompt.prompt_id, prompt.process, prompt.destination, prompt.age_secs
        )?;
    }
    Ok(())
}

fn set_mode(socket: &Path, args: &ModeArgs, out: &mut impl Write) -> Result<(), CliError> {
    let mut client = connect(socket)?;
    expect_ok(
        &mut client,
        &Request::SetMode {
            mode: args.mode.as_str().to_owned(),
        },
    )?;
    writeln!(out, "mode set to {}", args.mode.as_str())?;
    Ok(())
}

fn pause(socket: &Path, args: &PauseArgs, out: &mut impl Write) -> Result<(), CliError> {
    let mut client = connect(socket)?;
    expect_ok(
        &mut client,
        &Request::PauseFiltering {
            minutes: args.minutes.get(),
        },
    )?;
    writeln!(out, "filtering paused for {} minutes", args.minutes)?;
    Ok(())
}

/// Per-file problems go to stderr unconditionally: they are the command's
/// result, not diagnostics a log filter may hide.
fn report(message: std::fmt::Arguments<'_>) {
    writeln!(io::stderr(), "informant: {message}").ok();
}

fn rules_dir(dir: Option<&Path>) -> PathBuf {
    dir.map_or_else(|| PathBuf::from(DEFAULT_RULES_DIR), Path::to_owned)
}

/// The agent's snapshot carries no rule list, so listing and exporting read
/// the rule files the daemon keeps on disk.
fn rules_list(args: &RulesDirArgs, out: &mut impl Write) -> Result<(), CliError> {
    let files = rules_io::read_rules(&rules_dir(args.dir.as_deref()))?;
    let total = files.len();
    let mut failed = 0;
    for file in files {
        match file.outcome {
            Ok((dto, rule)) => {
                let state = if dto.enabled { "on " } else { "off" };
                writeln!(out, "{state} {}  {}", rule.name, rule_summary(&rule).text)?;
            }
            Err(err) => {
                failed += 1;
                report(format_args!("{}: {err}", file.path.display()));
            }
        }
    }
    if failed > 0 {
        return Err(CliError::RulesFailed { failed, total });
    }
    Ok(())
}

fn rules_export(args: &ExportArgs, out: &mut impl Write) -> Result<(), CliError> {
    if args.dest.starts_with("/etc") {
        return Err(CliError::ForbiddenDestination(args.dest.clone()));
    }
    let files = rules_io::read_rules(&rules_dir(args.from.as_deref()))?;
    let total = files.len();
    std::fs::create_dir_all(&args.dest)?;
    let (mut written, mut failed) = (0_usize, 0_usize);
    for file in files {
        let result = file
            .outcome
            .and_then(|(dto, _)| rules_io::write_rule(&args.dest, &dto));
        match result {
            Ok(_) => written += 1,
            Err(err) => {
                failed += 1;
                report(format_args!("{}: {err}", file.path.display()));
            }
        }
    }
    writeln!(out, "exported {written} rules to {}", args.dest.display())?;
    if failed > 0 {
        return Err(CliError::RulesFailed { failed, total });
    }
    Ok(())
}

fn rules_import(socket: &Path, args: &ImportArgs, out: &mut impl Write) -> Result<(), CliError> {
    let files = rules_io::read_rules(&args.path)?;
    let total = files.len();
    let mut client: Option<AgentClient> = None;
    let (mut imported, mut failed) = (0_usize, 0_usize);
    for file in files {
        let shown = file.path.display();
        let (dto, _) = match file.outcome {
            Ok(parsed) => parsed,
            Err(err) => {
                failed += 1;
                report(format_args!("{shown}: {err}"));
                continue;
            }
        };
        let session = match &mut client {
            Some(session) => session,
            slot => slot.insert(connect(socket)?),
        };
        match session.request(&Request::SaveRule { rule: dto })? {
            Response::Ok => imported += 1,
            Response::Error { code, message } => {
                failed += 1;
                report(format_args!(
                    "{shown}: agent refused the rule ({code}): {message}"
                ));
            }
            _ => {
                failed += 1;
                report(format_args!("{shown}: unexpected reply from the agent"));
            }
        }
    }
    writeln!(out, "imported {imported} of {total} rule files")?;
    if failed > 0 {
        return Err(CliError::RulesFailed { failed, total });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn run_args(
        args: &[&str],
    ) -> Result<(String, Result<(), CliError>), Box<dyn std::error::Error>> {
        let cli = Cli::try_parse_from(std::iter::once("informant").chain(args.iter().copied()))?;
        let mut out = Vec::new();
        let result = run(cli, &mut out);
        Ok((String::from_utf8(out)?, result))
    }

    #[test]
    fn missing_socket_means_agent_not_running() -> R {
        let (_, result) = run_args(&["--socket", "/nonexistent/x.sock", "status"])?;
        let err = result.err().ok_or("succeeded")?;
        assert!(matches!(err, CliError::AgentNotRunning(_)));
        assert_eq!(err.exit_code(), 4);
        assert!(
            err.to_string()
                .contains("systemctl --user start informant.service")
        );
        Ok(())
    }

    #[test]
    fn hooks_report_not_wired_yet() -> R {
        let (_, agent) = run_args(&["--socket", "/x.sock", "agent"])?;
        assert!(matches!(agent, Err(CliError::NotWiredYet(_))));
        let (_, prompt) = run_args(&["--socket", "/x.sock", "prompt", "7"])?;
        let err = prompt.err().ok_or("succeeded")?;
        assert_eq!(err.exit_code(), 3);
        let (_, monitor) = run_args(&["--socket", "/x.sock", "monitor"])?;
        assert_eq!(monitor.err().ok_or("succeeded")?.exit_code(), 3);
        Ok(())
    }

    #[test]
    fn rules_list_prints_one_line_per_rule() -> R {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/rules");
        let (out, result) = run_args(&["--socket", "/x.sock", "rules", "list", "--dir", dir])?;
        result?;
        assert_eq!(out.lines().count(), 5, "{out}");
        Ok(())
    }
}
