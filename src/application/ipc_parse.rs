//! Turning wire requests into typed commands.
//!
//! This is the one place IPC strings become domain value objects; handlers
//! behind the dispatcher never see a raw `String` from a window.

use std::collections::BTreeSet;
use std::num::NonZeroU32;

use crate::application::blocklist_manage::NewBlocklist;
use crate::application::ipc::{OperatorDto, Request, RuleDto, SettingsUpdateDto, mode, scope};
use crate::application::profiles::parse_connection_id;
use crate::application::settings::{
    MAX_HISTORY_ROWS, MAX_PROMPT_TIMEOUT_SECS, SettingsPatch, ThemeSetting,
};
use crate::application::sound::{SoundEvent, SoundTone};
use crate::domain::blocklist::{Refresh, SubscriptionName};
use crate::domain::profile::ProfileName;
use crate::domain::prompt::{Decision, Mode, PromptId};
use crate::domain::rule::{Operand, Operator, OperatorType, Rule, RuleScope};
use crate::domain::value::{DomainError, RuleDuration, RuleName, Verdict};

/// Deepest `list` nesting accepted in a rule operator.
const MAX_OPERATOR_DEPTH: usize = 4;

/// A window the agent can open on behalf of a client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowTarget {
    /// The monitor's connections view.
    Monitor,
    /// The monitor's Rules tab.
    Rules,
    /// The settings window.
    Settings,
}

/// A request whose values have all been parsed.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Read the current state.
    Snapshot,
    /// Start the live event feed.
    Subscribe,
    /// Read one prompt's rendered view.
    PromptView(PromptId),
    /// Answer a pending prompt.
    Answer {
        /// The prompt.
        id: PromptId,
        /// What to do.
        decision: Decision,
    },
    /// Change the prompting mode.
    SetMode(Mode),
    /// Enable or disable a rule.
    ToggleRule {
        /// The rule.
        name: RuleName,
        /// Target state.
        enabled: bool,
    },
    /// Add or replace a rule.
    SaveRule(Box<Rule>),
    /// Delete a rule.
    DeleteRule(RuleName),
    /// Activate a profile.
    SwitchProfile(ProfileName),
    /// List profiles, bindings and auto-switch state.
    ListProfiles,
    /// Create a profile or replace its rule set.
    SaveProfile {
        /// Profile name.
        name: ProfileName,
        /// Rules enabled under it.
        rules: BTreeSet<RuleName>,
    },
    /// Delete a profile.
    DeleteProfile(ProfileName),
    /// Map a network connection id to a profile.
    SetNetworkBinding {
        /// `NetworkManager` connection id.
        connection_id: String,
        /// Profile to activate on that connection.
        profile: ProfileName,
    },
    /// Remove a network binding.
    RemoveNetworkBinding(String),
    /// Toggle network auto-switch.
    SetAutoSwitch(bool),
    /// Re-fetch a blocklist subscription.
    RefreshBlocklist(SubscriptionName),
    /// List blocklist subscriptions and bundled suggestions.
    ListBlocklists,
    /// Enable or disable a blocklist subscription.
    SetBlocklistEnabled {
        /// The subscription.
        name: SubscriptionName,
        /// Target state.
        enabled: bool,
    },
    /// Add a blocklist subscription (stored disabled).
    AddBlocklist(NewBlocklist),
    /// Pause filtering for this many minutes.
    PauseFiltering(NonZeroU32),
    /// Re-enable filtering now.
    ResumeFiltering,
    /// Change persisted settings.
    UpdateSettings(SettingsPatch),
    /// List the loaded rules.
    ListRules,
    /// List recently denied connections.
    RecentlyDenied,
    /// Allow a recently denied connection.
    AllowDenied {
        /// Entry id.
        id: u64,
        /// How long the allow lasts.
        duration: RuleDuration,
    },
    /// Open a related window through the agent.
    OpenWindow(WindowTarget),
}

const fn invalid(kind: &'static str, reason: &'static str) -> DomainError {
    DomainError::Invalid { kind, reason }
}

fn parse_scope(text: &str) -> Result<RuleScope, DomainError> {
    match text {
        scope::PROCESS_AND_HOST => Ok(RuleScope::ProcessAndHost),
        scope::PROCESS_AND_DOMAIN => Ok(RuleScope::ProcessAndDomain),
        scope::PROCESS_AND_PORT => Ok(RuleScope::ProcessAndPort),
        scope::PROCESS_ANY => Ok(RuleScope::ProcessAny),
        scope::HOST_ANY_PROCESS => Ok(RuleScope::HostAnyProcess),
        _ => Err(invalid("scope", "unknown scope")),
    }
}

fn parse_mode(text: &str) -> Result<Mode, DomainError> {
    match text {
        mode::ALERT => Ok(Mode::Alert),
        mode::SILENT_ALLOW => Ok(Mode::Silent(Verdict::Allow)),
        mode::SILENT_DENY => Ok(Mode::Silent(Verdict::Deny)),
        mode::SILENT_REJECT => Ok(Mode::Silent(Verdict::Reject)),
        mode::DENY_ALL => Ok(Mode::DenyAll),
        _ => Err(invalid("mode", "unknown mode")),
    }
}

fn parse_settings_patch(dto: &SettingsUpdateDto) -> Result<SettingsPatch, DomainError> {
    let theme = dto
        .theme
        .as_deref()
        .map(|text| {
            text.parse::<ThemeSetting>()
                .map_err(|_| invalid("theme", "unknown theme"))
        })
        .transpose()?;
    let blocklist_refresh = dto
        .blocklist_refresh
        .as_deref()
        .map(|text| {
            text.parse::<Refresh>()
                .map_err(|_| invalid("blocklist_refresh", "unknown refresh cadence"))
        })
        .transpose()?;
    let sound_tone = dto
        .sound_tone
        .as_deref()
        .map(|text| {
            text.parse::<SoundTone>()
                .map_err(|_| invalid("sound_tone", "unknown sound tone"))
        })
        .transpose()?;
    let sound_events = dto
        .sound_events
        .as_ref()
        .map(|list| {
            let mut events = Vec::with_capacity(list.len());
            for text in list {
                let event = text
                    .parse::<SoundEvent>()
                    .map_err(|_| invalid("sound_events", "unknown sound event"))?;
                if events.contains(&event) {
                    return Err(invalid("sound_events", "must not repeat an event"));
                }
                events.push(event);
            }
            Ok(events)
        })
        .transpose()?;
    if let Some(secs) = dto.prompt_timeout_secs
        && !(1..=MAX_PROMPT_TIMEOUT_SECS).contains(&secs)
    {
        return Err(invalid(
            "prompt_timeout_secs",
            "must be between 1 and 110 seconds",
        ));
    }
    if let Some(rows) = dto.history_max_rows
        && (rows == 0 || rows > MAX_HISTORY_ROWS)
    {
        return Err(invalid(
            "history_max_rows",
            "must be between 1 and 9223372036854775807",
        ));
    }
    if dto.history_max_age_days == Some(0) {
        return Err(invalid("history_max_age_days", "must be at least 1 day"));
    }
    if dto
        .geoip_database
        .as_deref()
        .is_some_and(|path| path.contains('\0'))
    {
        return Err(invalid("geoip.database", "must not contain a NUL byte"));
    }
    validate_map_home(dto)?;
    let patch = SettingsPatch {
        geoip_database: dto.geoip_database.clone(),
        map_home_lat: dto.map_home_lat,
        map_home_lon: dto.map_home_lon,
        splash: dto.splash,
        theme,
        reduce_motion: dto.reduce_motion,
        prompt_timeout_secs: dto.prompt_timeout_secs,
        history_max_rows: dto.history_max_rows,
        history_max_age_days: dto.history_max_age_days,
        blocklist_refresh,
        sound_alerts: dto.sound_alerts,
        sound_events,
        sound_tone,
    };
    if patch.is_empty() {
        return Err(invalid("settings", "no settings to change"));
    }
    Ok(patch)
}

fn validate_map_home(dto: &SettingsUpdateDto) -> Result<(), DomainError> {
    if let Some(lat) = dto.map_home_lat.flatten()
        && !(lat.is_finite() && (-90.0..=90.0).contains(&lat))
    {
        return Err(invalid(
            "map.home_lat",
            "must be between -90 and 90 degrees",
        ));
    }
    if let Some(lon) = dto.map_home_lon.flatten()
        && !(lon.is_finite() && (-180.0..=180.0).contains(&lon))
    {
        return Err(invalid(
            "map.home_lon",
            "must be between -180 and 180 degrees",
        ));
    }
    Ok(())
}

fn parse_subscription_name(text: &str) -> Result<SubscriptionName, DomainError> {
    if text.trim().is_empty() {
        return Err(invalid("subscription", "empty name"));
    }
    Ok(SubscriptionName::new(text))
}

fn parse_profile_name(text: &str) -> Result<ProfileName, DomainError> {
    text.parse()
        .map_err(|_| invalid("profile", "not a valid profile name"))
}

fn parse_window_target(text: &str) -> Result<WindowTarget, DomainError> {
    match text {
        "monitor" => Ok(WindowTarget::Monitor),
        "rules" => Ok(WindowTarget::Rules),
        "settings" => Ok(WindowTarget::Settings),
        _ => Err(invalid("window", "expected monitor, rules or settings")),
    }
}

fn parse_operator(dto: &OperatorDto, depth: usize) -> Result<Operator, DomainError> {
    let kind: OperatorType = dto.kind.parse()?;
    if kind == OperatorType::List {
        if depth >= MAX_OPERATOR_DEPTH {
            return Err(invalid("operator", "lists nested too deeply"));
        }
        let children = dto
            .list
            .iter()
            .map(|child| parse_operator(child, depth + 1))
            .collect::<Result<Vec<_>, _>>()?;
        return Operator::list(children);
    }
    if !dto.list.is_empty() {
        return Err(invalid(
            "operator",
            "only a list operator has sub-operators",
        ));
    }
    if kind == OperatorType::Network {
        return Operator::network(&dto.data);
    }
    let operand: Operand = dto.operand.parse()?;
    match kind {
        OperatorType::Simple => Operator::simple(operand, &dto.data, dto.sensitive),
        OperatorType::Regexp => Operator::regexp(operand, &dto.data, dto.sensitive),
        _ => Operator::lists(operand, &dto.data, dto.sensitive),
    }
}

impl From<&Operator> for OperatorDto {
    fn from(op: &Operator) -> Self {
        Self {
            kind: op.kind().as_str().to_owned(),
            operand: op.operand().as_wire().into_owned(),
            data: op.data().to_owned(),
            sensitive: op.sensitive(),
            list: op.children().iter().map(Self::from).collect(),
        }
    }
}

/// The wire shape of a rule the daemon loaded, for `ListRules` and snapshots.
impl From<&Rule> for RuleDto {
    fn from(rule: &Rule) -> Self {
        Self {
            name: rule.name.as_str().to_owned(),
            description: rule.description.clone(),
            enabled: rule.enabled,
            precedence: rule.precedence,
            nolog: rule.nolog,
            action: rule.verdict.as_str().to_owned(),
            duration: rule.duration.to_string(),
            operator: OperatorDto::from(&rule.operator),
            created: rule.created,
        }
    }
}

impl TryFrom<&RuleDto> for Rule {
    type Error = DomainError;

    fn try_from(dto: &RuleDto) -> Result<Self, Self::Error> {
        Ok(Self {
            name: dto.name.parse()?,
            description: dto.description.clone(),
            enabled: dto.enabled,
            precedence: dto.precedence,
            nolog: dto.nolog,
            verdict: dto.action.parse()?,
            duration: dto.duration.parse()?,
            operator: parse_operator(&dto.operator, 0)?,
            created: dto.created,
        })
    }
}

impl TryFrom<Request> for Command {
    type Error = DomainError;

    fn try_from(request: Request) -> Result<Self, Self::Error> {
        Ok(match request {
            Request::Snapshot(_) => Self::Snapshot,
            Request::SubscribeEvents(_) => Self::Subscribe,
            Request::PromptView { prompt_id } => Self::PromptView(PromptId(prompt_id)),
            Request::AnswerPrompt {
                prompt_id,
                scope,
                verdict,
                duration,
            } => Self::Answer {
                id: PromptId(prompt_id),
                decision: Decision {
                    verdict: verdict.parse()?,
                    duration: duration.parse::<RuleDuration>()?,
                    scope: parse_scope(&scope)?,
                },
            },
            Request::SetMode { mode } => Self::SetMode(parse_mode(&mode)?),
            Request::ToggleRule { name, enabled } => Self::ToggleRule {
                name: name.parse()?,
                enabled,
            },
            Request::SaveRule { rule } => Self::SaveRule(Box::new(Rule::try_from(&rule)?)),
            Request::DeleteRule { name } => Self::DeleteRule(name.parse()?),
            Request::SwitchProfile { name } => Self::SwitchProfile(parse_profile_name(&name)?),
            Request::ListProfiles(_) => Self::ListProfiles,
            Request::SaveProfile { name, rules } => Self::SaveProfile {
                name: parse_profile_name(&name)?,
                rules: rules
                    .iter()
                    .map(|rule| {
                        rule.parse()
                            .map_err(|_| invalid("profile rule", "not a valid rule name"))
                    })
                    .collect::<Result<BTreeSet<_>, _>>()?,
            },
            Request::DeleteProfile { name } => Self::DeleteProfile(parse_profile_name(&name)?),
            Request::SetNetworkBinding {
                connection_id,
                profile,
            } => Self::SetNetworkBinding {
                connection_id: parse_connection_id(&connection_id)
                    .map_err(|reason| invalid("connection", reason))?,
                profile: parse_profile_name(&profile)?,
            },
            Request::RemoveNetworkBinding { connection_id } => Self::RemoveNetworkBinding(
                parse_connection_id(&connection_id)
                    .map_err(|reason| invalid("connection", reason))?,
            ),
            Request::SetAutoSwitch { enabled } => Self::SetAutoSwitch(enabled),
            Request::RefreshBlocklist { name } => {
                Self::RefreshBlocklist(parse_subscription_name(&name)?)
            }
            Request::ListBlocklists(_) => Self::ListBlocklists,
            Request::SetBlocklistEnabled { name, enabled } => Self::SetBlocklistEnabled {
                name: parse_subscription_name(&name)?,
                enabled,
            },
            Request::AddBlocklist {
                name,
                url,
                kind,
                refresh,
            } => Self::AddBlocklist(NewBlocklist {
                name: parse_subscription_name(&name)?,
                url: url.parse()?,
                kind: kind.parse()?,
                refresh: refresh.map(|text| text.parse()).transpose()?,
            }),
            Request::PauseFiltering { minutes } => Self::PauseFiltering(
                NonZeroU32::new(minutes).ok_or_else(|| invalid("minutes", "must be at least 1"))?,
            ),
            Request::ResumeFiltering(_) => Self::ResumeFiltering,
            Request::UpdateSettings { settings } => {
                Self::UpdateSettings(parse_settings_patch(&settings)?)
            }
            Request::ListRules(_) => Self::ListRules,
            Request::RecentlyDenied(_) => Self::RecentlyDenied,
            Request::AllowDenied { id, duration } => Self::AllowDenied {
                id,
                duration: duration.parse::<RuleDuration>()?,
            },
            Request::OpenWindow { target } => Self::OpenWindow(parse_window_target(&target)?),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn answer(verdict: &str) -> Request {
        Request::AnswerPrompt {
            prompt_id: 9,
            scope: scope::PROCESS_ANY.into(),
            verdict: verdict.into(),
            duration: "once".into(),
        }
    }

    #[test]
    fn answer_prompt_parses_into_a_decision() -> R {
        let cmd = Command::try_from(answer("allow"))?;
        assert_eq!(
            cmd,
            Command::Answer {
                id: PromptId(9),
                decision: Decision {
                    verdict: Verdict::Allow,
                    duration: RuleDuration::Once,
                    scope: RuleScope::ProcessAny,
                },
            }
        );
        Ok(())
    }

    #[test]
    fn bad_strings_are_refused() {
        assert!(Command::try_from(answer("maybe")).is_err());
        assert!(Command::try_from(Request::SetMode { mode: "x".into() }).is_err());
        assert!(Command::try_from(Request::PauseFiltering { minutes: 0 }).is_err());
        assert!(
            Command::try_from(Request::DeleteRule {
                name: "../x".into()
            })
            .is_err()
        );
    }

    #[test]
    fn blocklist_requests_parse_at_the_boundary() -> R {
        let add = Request::AddBlocklist {
            name: "My List".into(),
            url: "https://example.com/list.txt".into(),
            kind: "hosts".into(),
            refresh: Some("daily".into()),
        };
        let Command::AddBlocklist(entry) = Command::try_from(add)? else {
            return Err("expected an add command".into());
        };
        assert_eq!(entry.name.as_str(), "My-List");
        assert_eq!(entry.url.as_str(), "https://example.com/list.txt");
        assert_eq!(entry.kind, crate::domain::blocklist::BlocklistKind::Hosts);
        assert_eq!(
            entry.refresh,
            Some(crate::domain::blocklist::Refresh::Daily)
        );

        let defaulted = Request::AddBlocklist {
            name: "My List".into(),
            url: "https://example.com/list.txt".into(),
            kind: "hosts".into(),
            refresh: None,
        };
        let Command::AddBlocklist(entry) = Command::try_from(defaulted)? else {
            return Err("expected an add command".into());
        };
        assert_eq!(entry.refresh, None);

        let set = Request::SetBlocklistEnabled {
            name: "My List".into(),
            enabled: true,
        };
        assert_eq!(
            Command::try_from(set)?,
            Command::SetBlocklistEnabled {
                name: SubscriptionName::new("My List"),
                enabled: true,
            }
        );
        assert_eq!(
            Command::try_from(Request::ListBlocklists(crate::application::ipc::NoArgs {}))?,
            Command::ListBlocklists
        );

        let bad = |url: &str, kind: &str, refresh: &str, name: &str| Request::AddBlocklist {
            name: name.into(),
            url: url.into(),
            kind: kind.into(),
            refresh: Some(refresh.into()),
        };
        for request in [
            bad("http://example.com/l", "hosts", "daily", "x"),
            bad("https://127.0.0.1/l", "hosts", "daily", "x"),
            bad("https://example.com/l", "bogus", "daily", "x"),
            bad("https://example.com/l", "hosts", "bogus", "x"),
            bad("https://example.com/l", "hosts", "daily", "  "),
            Request::SetBlocklistEnabled {
                name: String::new(),
                enabled: false,
            },
            Request::RefreshBlocklist { name: " ".into() },
        ] {
            assert!(Command::try_from(request).is_err());
        }
        Ok(())
    }

    #[test]
    fn rule_dto_builds_a_rule() -> R {
        let dto = RuleDto {
            name: "allow-curl".into(),
            description: String::new(),
            enabled: true,
            precedence: false,
            nolog: false,
            action: "allow".into(),
            duration: "always".into(),
            operator: OperatorDto {
                kind: "simple".into(),
                operand: "process.path".into(),
                data: "/usr/bin/curl".into(),
                sensitive: false,
                list: Vec::new(),
            },
            created: 5,
        };
        let rule = Rule::try_from(&dto)?;
        assert_eq!(rule.name.as_str(), "allow-curl");
        assert_eq!(rule.operator.data(), "/usr/bin/curl");
        let mut bad = dto;
        bad.operator.kind = "regexp".into();
        bad.operator.data = "(".into();
        assert!(Rule::try_from(&bad).is_err());
        Ok(())
    }

    #[test]
    fn control_center_requests_parse_at_the_boundary() -> R {
        assert_eq!(
            Command::try_from(Request::RecentlyDenied(crate::application::ipc::NoArgs {}))?,
            Command::RecentlyDenied
        );
        assert_eq!(
            Command::try_from(Request::AllowDenied {
                id: 4,
                duration: "once".into(),
            })?,
            Command::AllowDenied {
                id: 4,
                duration: RuleDuration::Once,
            }
        );
        assert_eq!(
            Command::try_from(Request::AllowDenied {
                id: 4,
                duration: "always".into(),
            })?,
            Command::AllowDenied {
                id: 4,
                duration: RuleDuration::Always,
            }
        );
        assert!(
            Command::try_from(Request::AllowDenied {
                id: 4,
                duration: "someday".into(),
            })
            .is_err()
        );
        assert_eq!(
            Command::try_from(Request::OpenWindow {
                target: "monitor".into(),
            })?,
            Command::OpenWindow(WindowTarget::Monitor)
        );
        assert_eq!(
            Command::try_from(Request::OpenWindow {
                target: "rules".into(),
            })?,
            Command::OpenWindow(WindowTarget::Rules)
        );
        assert_eq!(
            Command::try_from(Request::OpenWindow {
                target: "settings".into(),
            })?,
            Command::OpenWindow(WindowTarget::Settings)
        );
        assert!(
            Command::try_from(Request::OpenWindow {
                target: "bogus".into(),
            })
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn sound_settings_parse_and_reject_unknown_values() -> R {
        let parsed = Command::try_from(Request::UpdateSettings {
            settings: SettingsUpdateDto {
                sound_alerts: Some(true),
                sound_events: Some(vec!["prompt".into(), "allowed".into()]),
                sound_tone: Some("blip".into()),
                ..SettingsUpdateDto::default()
            },
        })?;
        match parsed {
            Command::UpdateSettings(patch) => {
                assert_eq!(patch.sound_alerts, Some(true));
                assert_eq!(
                    patch.sound_events,
                    Some(vec![SoundEvent::Prompt, SoundEvent::Allowed])
                );
                assert_eq!(patch.sound_tone, Some(SoundTone::Blip));
            }
            other => return Err(format!("expected settings update, got {other:?}").into()),
        }
        for settings in [
            SettingsUpdateDto {
                sound_tone: Some("gong".into()),
                ..SettingsUpdateDto::default()
            },
            SettingsUpdateDto {
                sound_events: Some(vec!["bells".into()]),
                ..SettingsUpdateDto::default()
            },
            SettingsUpdateDto {
                sound_events: Some(vec!["prompt".into(), "prompt".into()]),
                ..SettingsUpdateDto::default()
            },
        ] {
            let request = Request::UpdateSettings { settings };
            assert!(Command::try_from(request).is_err());
        }
        Ok(())
    }
}
