//! Use case: carry out what a window asked for.
//!
//! Each command family has its own narrow port; the [`Dispatcher`] parses a
//! wire request into a typed command and calls the matching one. The ports are
//! implemented by the agent's wiring (daemon link, prompt queue, profiles).

use std::collections::BTreeSet;
use std::future::Future;
use std::num::NonZeroU32;

use thiserror::Error;

use crate::application::blocklist_manage::NewBlocklist;
use crate::application::ipc::{
    BlocklistsDto, DeniedListDto, ProfilesDto, Request, Response, RuleDto, RuleListDto,
    SettingsDto, SnapshotDto, code,
};
use crate::application::ipc_parse::{Command, WindowTarget};
use crate::application::profiles::ProfileError;
use crate::application::prompt_wire::prompt_view_to_dto;
use crate::application::settings::SettingsPatch;
use crate::domain::blocklist::SubscriptionName;
use crate::domain::profile::ProfileName;
use crate::domain::prompt::{Decision, Mode, PromptId, PromptView};
use crate::domain::rule::Rule;
use crate::domain::value::{RuleDuration, RuleName};

/// Why a command did not take effect.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CommandError {
    /// The prompt, rule, profile or subscription does not exist (or the prompt
    /// was already answered elsewhere).
    #[error("{0} not found")]
    NotFound(String),
    /// The daemon or another dependency is offline.
    #[error("unavailable: {0}")]
    Unavailable(String),
    /// Anything else.
    #[error("{0}")]
    Failed(String),
}

impl From<ProfileError> for CommandError {
    fn from(error: ProfileError) -> Self {
        match error {
            ProfileError::NotFound(message) => Self::NotFound(message),
            ProfileError::Unavailable(message) => Self::Unavailable(message),
            other => Self::Failed(other.to_string()),
        }
    }
}

impl From<CommandError> for Response {
    fn from(err: CommandError) -> Self {
        let (kind, message) = match &err {
            CommandError::NotFound(_) => (code::NOT_FOUND, err.to_string()),
            CommandError::Unavailable(_) => (code::UNAVAILABLE, err.to_string()),
            CommandError::Failed(_) => (code::FAILED, err.to_string()),
        };
        Self::error(kind, message)
    }
}

/// Answers pending prompts.
pub trait PromptCommands: Sync {
    /// Answer prompt `id`. Answering one that is already closed is a no-op
    /// that succeeds or reports `NotFound`; it never decides twice.
    fn answer(
        &self,
        id: PromptId,
        decision: Decision,
    ) -> impl Future<Output = Result<(), CommandError>> + Send;
}

/// Changes how connections are handled.
pub trait ModeCommands: Sync {
    /// Switch the prompting mode.
    fn set_mode(&self, mode: Mode) -> impl Future<Output = Result<(), CommandError>> + Send;
    /// Stop filtering for `minutes`.
    fn pause_filtering(
        &self,
        minutes: NonZeroU32,
    ) -> impl Future<Output = Result<(), CommandError>> + Send;
    /// Re-enable filtering now and clear any recorded resume time.
    fn resume_filtering(&self) -> impl Future<Output = Result<(), CommandError>> + Send;
}

/// Reads and updates the persisted settings file.
pub trait SettingsCommands: Sync {
    /// Apply `patch` to the stored settings, persist them and apply the live
    /// ones (prompt timeout, history retention); returns the stored settings.
    fn update_settings(
        &self,
        patch: SettingsPatch,
    ) -> impl Future<Output = Result<SettingsDto, CommandError>> + Send;
}

/// Edits rules through the daemon link.
pub trait RuleCommands: Sync {
    /// Enable or disable `name`.
    fn toggle(
        &self,
        name: RuleName,
        enabled: bool,
    ) -> impl Future<Output = Result<(), CommandError>> + Send;
    /// Add or replace a rule.
    fn save(&self, rule: Rule) -> impl Future<Output = Result<(), CommandError>> + Send;
    /// Delete the rule called `name`.
    fn delete(&self, name: RuleName) -> impl Future<Output = Result<(), CommandError>> + Send;
}

/// Switches profiles.
pub trait ProfileCommands: Sync {
    /// Make `name` the active profile.
    fn switch(&self, name: ProfileName) -> impl Future<Output = Result<(), CommandError>> + Send;
}

/// Lists profiles, bindings and auto-switch state.
pub trait ProfileListSource: Sync {
    /// Every stored profile plus the network bindings and current network.
    fn profiles(&self) -> impl Future<Output = Result<ProfilesDto, CommandError>> + Send;
}

/// Creates, edits and deletes profiles.
pub trait ProfileEditor: Sync {
    /// Create a profile or replace its enabled rule set.
    fn save_profile(
        &self,
        name: ProfileName,
        rules: BTreeSet<RuleName>,
    ) -> impl Future<Output = Result<(), CommandError>> + Send;
    /// Delete a profile and its network bindings.
    fn delete_profile(
        &self,
        name: ProfileName,
    ) -> impl Future<Output = Result<(), CommandError>> + Send;
}

/// Maps networks to profiles and toggles auto-switch.
pub trait ProfileNetworkAdmin: Sync {
    /// Map `connection_id` to `profile`.
    fn set_network_binding(
        &self,
        connection_id: String,
        profile: ProfileName,
    ) -> impl Future<Output = Result<(), CommandError>> + Send;
    /// Remove the binding for `connection_id`.
    fn remove_network_binding(
        &self,
        connection_id: String,
    ) -> impl Future<Output = Result<(), CommandError>> + Send;
    /// Turn auto-switch on or off.
    fn set_auto_switch(
        &self,
        enabled: bool,
    ) -> impl Future<Output = Result<(), CommandError>> + Send;
}

/// Refreshes blocklist subscriptions.
pub trait BlocklistCommands: Sync {
    /// Fetch `name` again now. Refreshing a disabled subscription is a no-op
    /// that succeeds.
    fn refresh(
        &self,
        name: SubscriptionName,
    ) -> impl Future<Output = Result<(), CommandError>> + Send;
}

/// Reads blocklist subscriptions.
pub trait BlocklistQuery: Sync {
    /// Every stored subscription plus the bundled suggestions.
    fn blocklists(&self) -> impl Future<Output = Result<BlocklistsDto, CommandError>> + Send;
}

/// Adds blocklist subscriptions and enables or disables them.
pub trait BlocklistAdmin: Sync {
    /// Enable or disable `name`. Setting the state it already has is a no-op.
    fn set_blocklist_enabled(
        &self,
        name: SubscriptionName,
        enabled: bool,
    ) -> impl Future<Output = Result<(), CommandError>> + Send;
    /// Add a subscription, stored disabled until enabled. Adding the same name
    /// with the same URL and kind again is a no-op.
    fn add_blocklist(
        &self,
        entry: NewBlocklist,
    ) -> impl Future<Output = Result<(), CommandError>> + Send;
}

/// Lists recently denied connections and allows them with a rule.
pub trait DeniedCommands: Sync {
    /// Recently denied connections, newest first.
    fn recently_denied(&self) -> impl Future<Output = Result<DeniedListDto, CommandError>> + Send;
    /// Allow the denied connection `id` once or with a permanent rule.
    fn allow_denied(
        &self,
        id: u64,
        duration: RuleDuration,
    ) -> impl Future<Output = Result<(), CommandError>> + Send;
}

/// Opens related windows through the agent's owned child launcher.
pub trait WindowCommands: Sync {
    /// Open the monitor or its Rules tab.
    fn open_window(
        &self,
        target: WindowTarget,
    ) -> impl Future<Output = Result<(), CommandError>> + Send;
}

/// Reads the agent's current state.
pub trait SnapshotSource: Sync {
    /// The state a window shows on open.
    fn snapshot(&self) -> impl Future<Output = SnapshotDto> + Send;
}

/// Lists the rules the daemon has loaded.
pub trait RuleListSource: Sync {
    /// Every loaded rule, enabled or not, as the daemon last reported them.
    /// Answer [`CommandError::Unavailable`] while the daemon is offline
    /// instead of an empty list: an empty list means there really are no rules.
    fn list_rules(&self) -> impl Future<Output = Result<Vec<RuleDto>, CommandError>> + Send;
}

/// Reads one prompt's rendered view for the prompt window.
pub trait PromptViewSource: Sync {
    /// The view of prompt `id`, or `NotFound` when it never existed or was evicted.
    fn prompt_view(
        &self,
        id: PromptId,
    ) -> impl Future<Output = Result<PromptView, CommandError>> + Send;
}

/// Everything the dispatcher needs; implemented automatically for any type
/// that implements all the narrow ports.
pub trait Commands:
    PromptCommands
    + ModeCommands
    + SettingsCommands
    + RuleCommands
    + ProfileCommands
    + ProfileListSource
    + ProfileEditor
    + ProfileNetworkAdmin
    + BlocklistCommands
    + BlocklistQuery
    + BlocklistAdmin
    + SnapshotSource
    + RuleListSource
    + PromptViewSource
    + DeniedCommands
    + WindowCommands
{
}

impl<T> Commands for T where
    T: PromptCommands
        + ModeCommands
        + SettingsCommands
        + RuleCommands
        + ProfileCommands
        + ProfileListSource
        + ProfileEditor
        + ProfileNetworkAdmin
        + BlocklistCommands
        + BlocklistQuery
        + BlocklistAdmin
        + SnapshotSource
        + RuleListSource
        + PromptViewSource
        + DeniedCommands
        + WindowCommands
{
}

/// Parses requests and routes them to the ports.
#[derive(Debug)]
pub struct Dispatcher<C: Commands> {
    commands: C,
}

impl<C: Commands> Dispatcher<C> {
    /// Wrap the command implementations.
    pub const fn new(commands: C) -> Self {
        Self { commands }
    }

    /// Run one request. Never fails: every problem becomes an error reply.
    /// `SubscribeEvents` is connection state, handled by the server before it
    /// gets here; seeing it here is a caller bug and answered as invalid.
    pub async fn dispatch(&self, request: Request) -> Response {
        let command = match Command::try_from(request) {
            Ok(command) => command,
            Err(e) => return Response::error(code::INVALID, e.to_string()),
        };
        let result = match command {
            Command::Snapshot => return Response::Snapshot(self.commands.snapshot().await),
            Command::ListRules => {
                return match self.commands.list_rules().await {
                    Ok(rules) => Response::Rules(RuleListDto { rules }),
                    Err(err) => Response::from(err),
                };
            }
            Command::Subscribe => {
                return Response::error(code::INVALID, "subscribe is not a dispatched command");
            }
            Command::PromptView(id) => {
                return match self.commands.prompt_view(id).await {
                    Ok(view) => Response::PromptView(prompt_view_to_dto(&view)),
                    Err(err) => Response::from(err),
                };
            }
            Command::Answer { id, decision } => self.commands.answer(id, decision).await,
            Command::SetMode(mode) => self.commands.set_mode(mode).await,
            Command::PauseFiltering(minutes) => self.commands.pause_filtering(minutes).await,
            Command::ResumeFiltering => self.commands.resume_filtering().await,
            Command::UpdateSettings(patch) => match self.commands.update_settings(patch).await {
                Ok(settings) => return Response::Settings(settings),
                Err(e) => Err(e),
            },
            Command::ToggleRule { name, enabled } => self.commands.toggle(name, enabled).await,
            Command::SaveRule(rule) => self.commands.save(*rule).await,
            Command::DeleteRule(name) => self.commands.delete(name).await,
            Command::SwitchProfile(name) => self.commands.switch(name).await,
            Command::ListProfiles => match self.commands.profiles().await {
                Ok(dto) => return Response::Profiles(dto),
                Err(e) => Err(e),
            },
            Command::SaveProfile { name, rules } => self.commands.save_profile(name, rules).await,
            Command::DeleteProfile(name) => self.commands.delete_profile(name).await,
            Command::SetNetworkBinding {
                connection_id,
                profile,
            } => {
                self.commands
                    .set_network_binding(connection_id, profile)
                    .await
            }
            Command::RemoveNetworkBinding(connection_id) => {
                self.commands.remove_network_binding(connection_id).await
            }
            Command::SetAutoSwitch(enabled) => self.commands.set_auto_switch(enabled).await,
            Command::RefreshBlocklist(name) => self.commands.refresh(name).await,
            Command::ListBlocklists => match self.commands.blocklists().await {
                Ok(dto) => return Response::Blocklists(dto),
                Err(e) => Err(e),
            },
            Command::SetBlocklistEnabled { name, enabled } => {
                self.commands.set_blocklist_enabled(name, enabled).await
            }
            Command::AddBlocklist(entry) => self.commands.add_blocklist(entry).await,
            Command::RecentlyDenied => {
                return match self.commands.recently_denied().await {
                    Ok(dto) => Response::RecentlyDenied(dto),
                    Err(err) => Response::from(err),
                };
            }
            Command::AllowDenied { id, duration } => self.commands.allow_denied(id, duration).await,
            Command::OpenWindow(target) => self.commands.open_window(target).await,
        };
        result.map_or_else(Response::from, |()| Response::Ok)
    }
}
