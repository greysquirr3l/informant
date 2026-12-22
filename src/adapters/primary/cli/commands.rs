//! Command handlers and the typed error the process exit code comes from.

use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use thiserror::Error;
use tracing::debug;

use crate::adapters::primary::agent;
use crate::adapters::primary::cli::args::{
    Cli, Command, ExportArgs, ImportArgs, ModeArgs, MonitorArgs, MonitorTab, PauseArgs, PromptArgs,
    RulesCommand, RulesDirArgs, StatusArgs,
};
#[cfg(feature = "gui")]
use crate::adapters::primary::cli::display;
use crate::adapters::primary::cli::rules_io::{self, ListError};
use crate::adapters::primary::ipc::socket_path;
use crate::adapters::secondary::agent_client::{AgentClient, ClientError};
use crate::application::ipc::{Request, Response, SnapshotDto};
use crate::domain::rule::Rule;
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
    /// `rules list` asked the agent, which could not serve the rule list.
    #[error(
        "cannot list rules from the agent ({reason}); pass --dir <DIR> to read OpenSnitch rule files directly"
    )]
    RulesUnavailable {
        /// What the socket or the agent said.
        reason: String,
    },
    /// A rules path could not be read.
    #[error("{0}")]
    List(#[from] ListError),
    /// Writing output failed.
    #[error("cannot write output: {0}")]
    Output(#[from] io::Error),
    /// The export destination is somewhere the CLI never writes.
    #[error("refusing to write rules under {}", .0.display())]
    ForbiddenDestination(PathBuf),
    /// The export destination could not be resolved.
    #[error("cannot use {} as an export destination: {reason}", .path.display())]
    BadDestination {
        /// The path the user asked for.
        path: PathBuf,
        /// Why it cannot be used.
        reason: String,
    },
    /// Some rule files could not be processed; details were printed already.
    #[error("{failed} of {total} rule files failed")]
    RulesFailed {
        /// Files that failed.
        failed: usize,
        /// Files looked at.
        total: usize,
    },
    /// The agent runtime could not start or stopped with an error.
    #[error("{0}")]
    AgentRuntime(String),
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
    /// The agent's prompt view could not be parsed for the window.
    #[error("the agent sent an invalid prompt view: {0}")]
    BadPromptView(String),
}

impl CliError {
    /// Process exit status: 1 failure, 3 not available in this build,
    /// 4 agent not reachable or unable to serve the request. clap itself
    /// exits 2 on bad arguments.
    #[must_use]
    pub const fn exit_code(&self) -> u8 {
        match self {
            Self::GuiDisabled(_) => 3,
            Self::AgentNotRunning(_)
            | Self::SocketDenied(_)
            | Self::NoRuntimeDir
            | Self::RulesUnavailable { .. } => 4,
            _ => 1,
        }
    }
}

/// Arguments of the agent entry point.
#[derive(Debug)]
pub struct AgentArgs {
    /// Daemon-facing gRPC socket the agent serves.
    pub socket: PathBuf,
}

/// Entry point for `informant agent`: build the async runtime and run until
/// stopped. `socket` is the daemon-facing gRPC socket; the window IPC socket
/// is always under `$XDG_RUNTIME_DIR`.
///
/// # Errors
/// [`CliError::AgentRuntime`] when the runtime or agent cannot start or stops
/// with an error.
pub fn run_agent(args: &AgentArgs) -> Result<(), CliError> {
    debug!(socket = %args.socket.display(), "starting the agent");
    agent::run(&args.socket).map_err(|error| CliError::AgentRuntime(error.to_string()))
}

/// Open `informant monitor` (or `--gallery` for the component gallery).
///
/// The socket is resolved only for the monitor window; `--gallery` opens
/// without an agent and therefore without `XDG_RUNTIME_DIR`.
///
/// # Errors
/// [`CliError::GuiDisabled`] without the `gui` feature, [`CliError::Window`]
/// when the window cannot be opened, and the socket errors when no agent
/// socket can be resolved.
pub fn run_monitor(args: &MonitorArgs, socket: Option<PathBuf>) -> Result<(), CliError> {
    debug!(gallery = args.gallery, "monitor window requested");
    if args.gallery {
        return gallery();
    }
    monitor_window(socket, args.tab, args.no_splash)
}

#[cfg(feature = "gui")]
fn monitor_window(
    socket: Option<PathBuf>,
    tab: Option<MonitorTab>,
    deep_link: bool,
) -> Result<(), CliError> {
    let socket = socket_or_default(socket)?;
    display::ensure_display().map_err(|error| CliError::Window {
        what: "the monitor",
        reason: error.to_string(),
    })?;
    let monitor_tab = tab.map(MonitorTab::as_str);
    crate::adapters::primary::gui::monitor::run_monitor_at(socket, monitor_tab, deep_link).map_err(
        |error| CliError::Window {
            what: "the monitor",
            reason: error.to_string(),
        },
    )
}

#[cfg(not(feature = "gui"))]
fn monitor_window(
    _socket: Option<PathBuf>,
    _tab: Option<MonitorTab>,
    _deep_link: bool,
) -> Result<(), CliError> {
    Err(CliError::GuiDisabled("the monitor"))
}

/// Open `informant control-center`: the compact popover window.
///
/// # Errors
/// [`CliError::GuiDisabled`] without the `gui` feature, [`CliError::Window`]
/// when the window cannot be opened, and the socket errors when no agent
/// socket can be resolved.
pub fn run_control_center(socket: Option<PathBuf>) -> Result<(), CliError> {
    debug!("control center window requested");
    control_center_window(socket)
}

#[cfg(feature = "gui")]
fn control_center_window(socket: Option<PathBuf>) -> Result<(), CliError> {
    let socket = socket_or_default(socket)?;
    display::ensure_display().map_err(|error| CliError::Window {
        what: "the control center",
        reason: error.to_string(),
    })?;
    crate::adapters::primary::gui::control_center::run_control_center(socket).map_err(|error| {
        CliError::Window {
            what: "the control center",
            reason: error.to_string(),
        }
    })
}

#[cfg(not(feature = "gui"))]
fn control_center_window(_socket: Option<PathBuf>) -> Result<(), CliError> {
    Err(CliError::GuiDisabled("the control center"))
}

/// Open `informant prompt <id>`: fetch the prompt's view from the agent and
/// open the window.
///
/// # Errors
/// [`CliError::GuiDisabled`] without the `gui` feature; with it, the same
/// agent errors as `status`, [`CliError::Refused`] when the prompt is gone,
/// [`CliError::BadPromptView`] when the agent sends a malformed view, and
/// [`CliError::Window`] when the window cannot be opened.
pub fn run_prompt(args: &PromptArgs, socket: &Path) -> Result<(), CliError> {
    debug!(prompt = args.id.0, "prompt window requested");
    prompt_window(args.id, socket)
}

#[cfg(feature = "gui")]
fn prompt_window(id: crate::domain::prompt::PromptId, socket: &Path) -> Result<(), CliError> {
    let mut client = connect(socket)?;
    let dto = match client.request(&Request::prompt_view(id.0))? {
        Response::PromptView(dto) => dto,
        Response::Error { code, message } => return Err(CliError::Refused { code, message }),
        _ => return Err(CliError::UnexpectedReply),
    };
    let view = crate::application::prompt_wire::prompt_view_from_dto(dto)
        .map_err(|error| CliError::BadPromptView(error.to_string()))?;
    display::ensure_display().map_err(|error| CliError::Window {
        what: "the prompt window",
        reason: error.to_string(),
    })?;
    crate::adapters::primary::gui::prompt::run_prompt(&view, socket).map_err(|error| {
        CliError::Window {
            what: "the prompt window",
            reason: error.to_string(),
        }
    })
}

#[cfg(not(feature = "gui"))]
const fn prompt_window(
    _id: crate::domain::prompt::PromptId,
    _socket: &Path,
) -> Result<(), CliError> {
    Err(CliError::GuiDisabled("the prompt window"))
}

/// Open `informant settings`: fetch the snapshot from the agent and open the
/// settings window.
///
/// # Errors
/// [`CliError::GuiDisabled`] without the `gui` feature; with it, the same agent
/// errors as `status`, [`CliError::Refused`] when the agent rejects the
/// snapshot, and [`CliError::Window`] when the window cannot be opened.
pub fn run_settings(socket: &Path) -> Result<(), CliError> {
    debug!("settings window requested");
    settings_window(socket)
}

#[cfg(feature = "gui")]
fn settings_window(socket: &Path) -> Result<(), CliError> {
    let mut client = connect(socket)?;
    let snapshot = match client.request(&Request::snapshot())? {
        Response::Snapshot(snapshot) => snapshot,
        Response::Error { code, message } => return Err(CliError::Refused { code, message }),
        _ => return Err(CliError::UnexpectedReply),
    };
    display::ensure_display().map_err(|error| CliError::Window {
        what: "the settings window",
        reason: error.to_string(),
    })?;
    crate::adapters::primary::gui::settings::run_settings(&snapshot, socket).map_err(|error| {
        CliError::Window {
            what: "the settings window",
            reason: error.to_string(),
        }
    })
}

#[cfg(not(feature = "gui"))]
const fn settings_window(_socket: &Path) -> Result<(), CliError> {
    Err(CliError::GuiDisabled("the settings window"))
}

#[cfg(feature = "gui")]
fn gallery() -> Result<(), CliError> {
    display::ensure_display().map_err(|error| CliError::Window {
        what: "the component gallery",
        reason: error.to_string(),
    })?;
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
/// The socket is resolved only in the arms that talk to the agent, so windows
/// and rule-file reads work without `XDG_RUNTIME_DIR`.
///
/// # Errors
/// Any [`CliError`]; the caller maps it to an exit status.
pub fn run(cli: Cli, out: &mut impl Write) -> Result<(), CliError> {
    let Cli { socket, command } = cli;
    match command {
        Command::Agent => run_agent(&AgentArgs {
            socket: socket.unwrap_or_else(|| PathBuf::from(agent::DEFAULT_DAEMON_SOCKET)),
        }),
        Command::Monitor(args) => run_monitor(&args, socket),
        Command::ControlCenter => run_control_center(socket),
        // The prompt window fetches its view from the agent, so with the
        // `gui` feature it needs a socket. Without it nothing opens and the
        // rebuild hint stays reachable when `XDG_RUNTIME_DIR` is unset.
        #[cfg(feature = "gui")]
        Command::Prompt(args) => run_prompt(&args, &socket_or_default(socket)?),
        #[cfg(not(feature = "gui"))]
        Command::Prompt(args) => run_prompt(&args, Path::new("")),
        // The settings window pre-fetches its snapshot so agent failures are
        // CLI errors before a window opens.
        #[cfg(feature = "gui")]
        Command::Settings => run_settings(&socket_or_default(socket)?),
        #[cfg(not(feature = "gui"))]
        Command::Settings => run_settings(Path::new("")),
        Command::Status(args) => status(&socket_or_default(socket)?, &args, out),
        Command::Rules(RulesCommand::List(args)) => rules_list(socket, &args, out),
        Command::Rules(RulesCommand::Export(args)) => rules_export(&args, out),
        Command::Rules(RulesCommand::Import(args)) => {
            rules_import(&socket_or_default(socket)?, &args, out)
        }
        Command::Mode(args) => set_mode(&socket_or_default(socket)?, &args, out),
        Command::Pause(args) => pause(&socket_or_default(socket)?, &args, out),
    }
}

fn socket_or_default(socket: Option<PathBuf>) -> Result<PathBuf, CliError> {
    socket.map_or_else(default_socket, Ok)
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
    writeln!(out, "rules:   {}", snapshot.rules)?;
    writeln!(
        out,
        "counts:  {} connections, {} allowed, {} denied",
        snapshot.counts.connections, snapshot.counts.allowed, snapshot.counts.denied
    )?;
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

/// The agent is the only unprivileged source of rules (the daemon's files are
/// root-only), so the default path asks it. `--dir` reads files the caller
/// explicitly points at instead.
fn rules_list(
    socket: Option<PathBuf>,
    args: &RulesDirArgs,
    out: &mut impl Write,
) -> Result<(), CliError> {
    match &args.dir {
        Some(dir) => list_rule_files(dir, out),
        None => list_rules_from_agent(socket, out),
    }
}

fn list_rule_files(dir: &Path, out: &mut impl Write) -> Result<(), CliError> {
    let files = rules_io::read_rules(dir)?;
    let total = files.len();
    let mut failed = 0;
    for file in files {
        match file.outcome {
            Ok(entry) => {
                let state = if entry.rule.enabled { "on " } else { "off" };
                writeln!(
                    out,
                    "{state} {}  {}",
                    entry.rule.name.as_str(),
                    rule_summary(&entry.rule).text
                )?;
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

fn list_rules_from_agent(socket: Option<PathBuf>, out: &mut impl Write) -> Result<(), CliError> {
    let unavailable = |reason: String| CliError::RulesUnavailable { reason };
    let socket = socket_or_default(socket).map_err(|err| unavailable(err.to_string()))?;
    let mut client = connect(&socket).map_err(|err| unavailable(err.to_string()))?;
    let rules = match client
        .request(&Request::list_rules())
        .map_err(|err| unavailable(err.to_string()))?
    {
        Response::Rules(list) => list.rules,
        Response::Error { code, message } => {
            return Err(unavailable(format!(
                "agent refused the request ({code}): {message}"
            )));
        }
        _ => return Err(CliError::UnexpectedReply),
    };
    let total = rules.len();
    if total == 0 {
        writeln!(out, "no rules")?;
        return Ok(());
    }
    let mut failed = 0;
    for dto in rules {
        match Rule::try_from(&dto) {
            Ok(rule) => {
                let state = if rule.enabled { "on " } else { "off" };
                writeln!(
                    out,
                    "{state} {}  {}",
                    rule.name.as_str(),
                    rule_summary(&rule).text
                )?;
            }
            Err(err) => {
                failed += 1;
                report(format_args!("{}: rejected: {err}", dto.name));
            }
        }
    }
    if failed > 0 {
        return Err(CliError::RulesFailed { failed, total });
    }
    Ok(())
}

fn rules_export(args: &ExportArgs, out: &mut impl Write) -> Result<(), CliError> {
    let dest = export_destination(&args.dest)?;
    let files = rules_io::read_rules(&args.from)?;
    let total = files.len();
    fs::create_dir_all(&dest)?;
    let dest = fs::canonicalize(&dest).map_err(|err| CliError::BadDestination {
        path: dest,
        reason: err.to_string(),
    })?;
    if !dest.is_dir() || dest.starts_with("/etc") {
        return Err(CliError::ForbiddenDestination(args.dest.clone()));
    }
    let (mut written, mut failed) = (0_usize, 0_usize);
    for file in files {
        let result = file
            .outcome
            .and_then(|entry| rules_io::write_rule(&dest, &entry));
        match result {
            Ok(_) => written += 1,
            Err(err) => {
                failed += 1;
                report(format_args!("{}: {err}", file.path.display()));
            }
        }
    }
    writeln!(out, "exported {written} rules to {}", dest.display())?;
    if failed > 0 {
        return Err(CliError::RulesFailed { failed, total });
    }
    Ok(())
}

/// Resolve an export destination and refuse `/etc` by path or symlink and any
/// `..` component before anything is created. Missing trailing directories
/// are kept as components and created later by `create_dir_all`, so the help
/// text ("created when missing") matches what happens while nothing is
/// created before the checks pass.
fn export_destination(dest: &Path) -> Result<PathBuf, CliError> {
    let refuse = || CliError::ForbiddenDestination(dest.to_owned());
    let bad = |reason: String| CliError::BadDestination {
        path: dest.to_owned(),
        reason,
    };
    if dest.as_os_str().is_empty()
        || dest
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        || dest.starts_with("/etc")
    {
        return Err(refuse());
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut current = dest.to_owned();
    loop {
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(refuse()),
            Ok(meta) if meta.is_dir() => {
                let canonical = fs::canonicalize(&current).map_err(|err| bad(err.to_string()))?;
                if canonical.starts_with("/etc") {
                    return Err(refuse());
                }
                let mut resolved = canonical;
                for part in tail.iter().rev() {
                    resolved.push(part);
                }
                return Ok(resolved);
            }
            Ok(_) => return Err(bad("not a directory".to_owned())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(bad(err.to_string())),
        }
        let Some(name) = current.file_name() else {
            return Err(bad("no usable directory name".to_owned()));
        };
        tail.push(name.to_os_string());
        current = match current.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_owned(),
            _ => PathBuf::from("."),
        };
    }
}

fn rules_import(socket: &Path, args: &ImportArgs, out: &mut impl Write) -> Result<(), CliError> {
    let files = rules_io::read_rules(&args.path)?;
    let total = files.len();
    let mut client: Option<AgentClient> = None;
    let (mut imported, mut failed) = (0_usize, 0_usize);
    for file in files {
        let shown = file.path.display();
        let entry = match file.outcome {
            Ok(entry) => entry,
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
        match session.request(&Request::SaveRule { rule: entry.dto })? {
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

    const DAEMON_FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/rule_files");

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
    fn hooks_report_expected_errors() -> R {
        let (_, prompt) = run_args(&["--socket", "/x.sock", "prompt", "7"])?;
        let err = prompt.err().ok_or("succeeded")?;
        #[cfg(feature = "gui")]
        assert!(matches!(err, CliError::AgentNotRunning(_)));
        #[cfg(not(feature = "gui"))]
        assert_eq!(err.exit_code(), 3);
        #[cfg(not(feature = "gui"))]
        {
            let (_, monitor) = run_args(&["--socket", "/x.sock", "monitor"])?;
            assert_eq!(monitor.err().ok_or("succeeded")?.exit_code(), 3);
        }
        Ok(())
    }

    #[test]
    fn rules_list_prints_one_line_per_rule() -> R {
        let (out, result) = run_args(&["rules", "list", "--dir", DAEMON_FIXTURES])?;
        result?;
        assert_eq!(out.lines().count(), 5, "{out}");
        Ok(())
    }

    #[test]
    fn rules_list_without_dir_reports_the_agent_not_an_empty_list() -> R {
        let (out, result) = run_args(&["--socket", "/nonexistent/x.sock", "rules", "list"])?;
        let err = result.err().ok_or("succeeded")?;
        assert!(matches!(err, CliError::RulesUnavailable { .. }));
        assert_eq!(err.exit_code(), 4);
        let text = err.to_string();
        assert!(text.contains("--dir"), "{text}");
        assert!(text.contains("informant agent is not running"), "{text}");
        assert!(out.is_empty(), "{out}");
        Ok(())
    }

    #[test]
    fn rules_export_refuses_etc_and_parent_components() -> R {
        for dest in ["/etc/x", "/tmp/../etc/x"] {
            let (_, result) = run_args(&["rules", "export", dest, "--from", DAEMON_FIXTURES])?;
            let err = result.err().ok_or("succeeded")?;
            assert!(matches!(err, CliError::ForbiddenDestination(_)), "{dest}");
            assert_eq!(err.exit_code(), 1);
        }
        Ok(())
    }
}
