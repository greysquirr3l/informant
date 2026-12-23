//! clap definitions. Every value is parsed here into its typed form.

use std::num::NonZeroU32;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::application::set_mode::ModeSetting;
use crate::domain::prompt::PromptId;

/// Longest pause the CLI accepts: one day.
const MAX_PAUSE_MINUTES: u32 = 1440;

/// Command-line interface.
#[derive(Debug, Parser)]
#[command(
    name = crate::domain::APP_NAME,
    version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("INFORMANT_GIT_HASH"), ")"),
    about
)]
pub struct Cli {
    /// Socket to talk to (default: `$XDG_RUNTIME_DIR/informant/agent.sock`; for
    /// `agent`, the daemon-facing socket, default `/tmp/osui.sock`).
    #[arg(long, global = true, value_name = "PATH")]
    pub socket: Option<PathBuf>,
    /// What to do.
    #[command(subcommand)]
    pub command: Command,
}

/// Subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the daemon-facing agent (the systemd user service).
    ///
    /// `--socket PATH` overrides the daemon-facing socket (`/tmp/osui.sock` by
    /// default); the window IPC socket stays under `$XDG_RUNTIME_DIR`.
    Agent,
    /// Open the monitor window.
    Monitor(MonitorArgs),
    /// Open the Control Center popover window.
    ControlCenter,
    /// Open the detailed alert for a pending prompt.
    Prompt(PromptArgs),
    /// Show what the running agent is doing.
    Status(StatusArgs),
    /// List, export or import rules.
    #[command(subcommand)]
    Rules(RulesCommand),
    /// Switch the prompting mode.
    Mode(ModeArgs),
    /// Stop filtering for a while.
    Pause(PauseArgs),
    /// Open the monitor on its Settings tab.
    Settings,
    /// Check that this session can run Informant and say what to fix.
    Doctor,
}

/// A monitor tab `--tab` can deep-link to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorTab {
    /// Live connections list.
    Connections,
    /// Rules manager.
    Rules,
    /// Profiles.
    Profiles,
    /// Blocklist subscriptions.
    Blocklists,
    /// Agent settings.
    Settings,
}

impl MonitorTab {
    /// Attribute and CLI spelling of this tab.
    #[cfg(feature = "gui")]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Connections => "connections",
            Self::Rules => "rules",
            Self::Profiles => "profiles",
            Self::Blocklists => "blocklists",
            Self::Settings => "settings",
        }
    }
}

/// `monitor` options.
#[derive(Debug, Args)]
pub struct MonitorArgs {
    /// Open the component gallery instead of the monitor (development page).
    #[arg(long, hide = true)]
    pub gallery: bool,
    /// Open the monitor on this tab.
    #[arg(long, value_parser = parse_monitor_tab)]
    pub tab: Option<MonitorTab>,
    /// Skip the launch splash (used by notification/tray deep links).
    #[arg(long)]
    pub no_splash: bool,
}

/// `prompt` options.
#[derive(Debug, Args)]
pub struct PromptArgs {
    /// Identifier of the pending prompt.
    #[arg(value_parser = parse_prompt_id)]
    pub id: PromptId,
}

/// `status` options.
#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Print the snapshot as JSON.
    #[arg(long)]
    pub json: bool,
}

/// `rules` subcommands.
#[derive(Debug, Subcommand)]
pub enum RulesCommand {
    /// One summary line per rule file.
    List(RulesDirArgs),
    /// Write each rule as `<name>.json` into a directory.
    Export(ExportArgs),
    /// Send rule files to the agent.
    Import(ImportArgs),
}

/// `rules list` options.
///
/// There is no default directory: `/etc/opensnitchd/rules` is root-only and
/// the agent is the only unprivileged source of rules, so reading files
/// requires naming the directory explicitly.
#[derive(Debug, Args)]
pub struct RulesDirArgs {
    /// Read rule files from this directory instead of asking the agent.
    #[arg(long, value_name = "DIR")]
    pub dir: Option<PathBuf>,
}

/// `rules export` options.
#[derive(Debug, Args)]
pub struct ExportArgs {
    /// Directory to write `<name>.json` files into; created when missing.
    pub dest: PathBuf,
    /// Rules directory to read (required: there is no readable default).
    #[arg(long, value_name = "DIR")]
    pub from: PathBuf,
}

/// `rules import` options.
#[derive(Debug, Args)]
pub struct ImportArgs {
    /// A rule `.json` file, or a directory of them.
    pub path: PathBuf,
}

/// `mode` options.
#[derive(Debug, Args)]
pub struct ModeArgs {
    /// One of: alert, silent-allow, silent-deny, deny-all.
    #[arg(value_parser = parse_mode)]
    pub mode: ModeSetting,
}

/// `pause` options.
#[derive(Debug, Args)]
pub struct PauseArgs {
    /// Minutes to pause for, 1 to 1440.
    #[arg(value_parser = parse_minutes)]
    pub minutes: NonZeroU32,
}

fn parse_monitor_tab(text: &str) -> Result<MonitorTab, String> {
    match text.trim() {
        "connections" => Ok(MonitorTab::Connections),
        "rules" => Ok(MonitorTab::Rules),
        "profiles" => Ok(MonitorTab::Profiles),
        "blocklists" => Ok(MonitorTab::Blocklists),
        "settings" => Ok(MonitorTab::Settings),
        other => Err(format!(
            "expected connections, rules, profiles, blocklists or settings, got {other:?}"
        )),
    }
}

fn parse_prompt_id(text: &str) -> Result<PromptId, String> {
    text.trim()
        .parse::<u64>()
        .map(PromptId)
        .map_err(|_| "expected a numeric prompt id".to_owned())
}

fn parse_mode(text: &str) -> Result<ModeSetting, String> {
    text.parse::<ModeSetting>()
        .map_err(|_| "expected one of: alert, silent-allow, silent-deny, deny-all".to_owned())
}

fn parse_minutes(text: &str) -> Result<NonZeroU32, String> {
    let minutes = text
        .trim()
        .parse::<u32>()
        .map_err(|_| "expected a whole number of minutes".to_owned())?;
    NonZeroU32::new(minutes)
        .filter(|m| m.get() <= MAX_PAUSE_MINUTES)
        .ok_or_else(|| format!("minutes must be between 1 and {MAX_PAUSE_MINUTES}"))
}

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;

    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("informant").chain(args.iter().copied()))
    }

    #[test]
    fn every_subcommand_parses() -> R {
        assert!(matches!(parse(&["agent"])?.command, Command::Agent));
        assert!(matches!(parse(&["doctor"])?.command, Command::Doctor));
        assert!(matches!(
            parse(&["monitor"])?.command,
            Command::Monitor(MonitorArgs {
                gallery: false,
                tab: None,
                no_splash: false
            })
        ));
        assert!(matches!(
            parse(&["monitor", "--no-splash"])?.command,
            Command::Monitor(MonitorArgs {
                gallery: false,
                tab: None,
                no_splash: true
            })
        ));
        assert!(matches!(
            parse(&["monitor", "--gallery"])?.command,
            Command::Monitor(MonitorArgs {
                gallery: true,
                tab: None,
                no_splash: false
            })
        ));
        assert!(matches!(
            parse(&["monitor", "--tab", "rules"])?.command,
            Command::Monitor(MonitorArgs {
                gallery: false,
                tab: Some(MonitorTab::Rules),
                no_splash: false
            })
        ));
        assert!(matches!(
            parse(&["control-center"])?.command,
            Command::ControlCenter
        ));
        assert!(matches!(
            parse(&["monitor", "--tab", "settings"])?.command,
            Command::Monitor(MonitorArgs {
                tab: Some(MonitorTab::Settings),
                ..
            })
        ));
        assert!(parse(&["monitor", "--tab", "nope"]).is_err());
        assert!(matches!(
            parse(&["prompt", "42"])?.command,
            Command::Prompt(PromptArgs { id: PromptId(42) })
        ));
        assert!(matches!(
            parse(&["status", "--json"])?.command,
            Command::Status(StatusArgs { json: true })
        ));
        assert!(matches!(
            parse(&["rules", "list"])?.command,
            Command::Rules(RulesCommand::List(_))
        ));
        assert!(matches!(
            parse(&["rules", "export", "/tmp/x", "--from", "/tmp/rules"])?.command,
            Command::Rules(RulesCommand::Export(_))
        ));
        assert!(matches!(
            parse(&["rules", "import", "/tmp/x"])?.command,
            Command::Rules(RulesCommand::Import(_))
        ));
        assert!(matches!(
            parse(&["mode", "silent-deny"])?.command,
            Command::Mode(ModeArgs {
                mode: ModeSetting::SilentDeny
            })
        ));
        Ok(())
    }

    #[test]
    fn settings_subcommand_parses() -> R {
        assert!(matches!(parse(&["settings"])?.command, Command::Settings));
        Ok(())
    }

    #[test]
    fn pause_range_is_enforced() -> R {
        assert!(matches!(
            parse(&["pause", "1"])?.command,
            Command::Pause(p) if p.minutes.get() == 1
        ));
        assert!(matches!(
            parse(&["pause", "1440"])?.command,
            Command::Pause(p) if p.minutes.get() == 1440
        ));
        for bad in ["0", "1441", "soon"] {
            let err = parse(&["pause", bad]).err().ok_or("accepted")?;
            assert_eq!(err.kind(), ErrorKind::ValueValidation, "{bad}");
        }
        Ok(())
    }

    #[test]
    fn bad_values_are_rejected_at_the_boundary() -> R {
        let mode = parse(&["mode", "bogus"]).err().ok_or("accepted")?;
        assert_eq!(mode.kind(), ErrorKind::ValueValidation);
        assert!(mode.to_string().contains("silent-allow"));
        assert!(parse(&["prompt", "abc"]).is_err());
        assert!(parse(&["prompt"]).is_err());
        let unknown = parse(&["bogus"]).err().ok_or("accepted")?;
        assert_eq!(unknown.kind(), ErrorKind::InvalidSubcommand);
        Ok(())
    }

    #[test]
    fn export_requires_an_explicit_source() -> R {
        let missing = parse(&["rules", "export", "/tmp/x"])
            .err()
            .ok_or("accepted")?;
        assert_eq!(missing.kind(), ErrorKind::MissingRequiredArgument);
        assert!(missing.to_string().contains("--from"), "{missing}");
        Ok(())
    }

    #[test]
    fn socket_override_works_before_and_after_the_subcommand() -> R {
        let before = parse(&["--socket", "/a.sock", "status"])?;
        let after = parse(&["status", "--socket", "/a.sock"])?;
        assert_eq!(
            before.socket.as_deref(),
            Some(std::path::Path::new("/a.sock"))
        );
        assert_eq!(after.socket, before.socket);
        Ok(())
    }
}
