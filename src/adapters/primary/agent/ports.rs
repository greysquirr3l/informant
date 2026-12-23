//! Production implementations of every narrow application port the agent's
//! gRPC server, IPC server and tray call.

use std::collections::BTreeSet;
use std::future::Future;
use std::num::NonZeroU32;

use tracing::warn;

use crate::application::ask_rule::Clock;
use crate::application::blocklist_manage::NewBlocklist;
use crate::application::daemon_link::{ConfigAction, DaemonLink, LinkError};
use crate::application::ingest_stats::{StatsSink, StatsSnapshot};
use crate::application::ipc::{
    BlocklistsDto, CountsDto, DeniedDto, DeniedListDto, PendingDto, ProfilesDto, RuleDto,
    SettingsDto, SnapshotDto,
};
use crate::application::ipc_commands::{
    BlocklistAdmin, BlocklistCommands, BlocklistQuery, CommandError, DeniedCommands, ModeCommands,
    ProfileCommands, ProfileEditor, ProfileListSource, ProfileNetworkAdmin, PromptCommands,
    PromptViewSource, RuleCommands, RuleListSource, SettingsCommands, SnapshotSource,
    WindowCommands,
};
use crate::application::ipc_parse::WindowTarget;
use crate::application::prompt_flow::NanoClock;
use crate::application::prompt_notify::Notifier;
use crate::application::record_alert::{AlertLevel, AlertRecord, AlertSink};
use crate::application::record_event::NewEvent;
use crate::application::settings::{Settings, SettingsPatch, SettingsStore};
use crate::application::sound::SoundConfig;
use crate::application::sync_config::{ConfigSink, DaemonSnapshot, MAX_RULES};
use crate::application::tray_menu::{ActionId, TrayCommands};
use crate::domain::blocklist::SubscriptionName;
use crate::domain::profile::ProfileName;
use crate::domain::prompt::{AnswerOutcome, Decision, Mode, PromptId, PromptView};
use crate::domain::rule::{Rule, RuleScope, build_rule};
use crate::domain::value::{RuleDuration, RuleName, Verdict};

use super::core::{AgentCore, AgentLauncher};
use super::history::RetentionPolicy;
use super::state::{connection_from_row, event_dto, lock};

/// Most alerts kept for diagnostics; the oldest leaves on overflow.
const ALERTS_CAP: usize = 32;

/// Oldest daemon event timestamp (relative to now) still allowed to tone.
const TONE_MAX_AGE_NANOS: i64 = 5_000_000_000;

const fn within_tone_window(now_nanos: i64, timestamp_nanos: i64) -> bool {
    now_nanos.saturating_sub(timestamp_nanos) <= TONE_MAX_AGE_NANOS
}

/// Insert or replace `rule` in the cached rule set. A new name is refused
/// once the cache holds `cap` entries, so a stream of `ChangeRule` saves
/// cannot grow the cache without bound. Returns whether the cache changed.
fn upsert_rule(rules: &mut Vec<Rule>, rule: Rule, cap: usize) -> bool {
    if let Some(slot) = rules.iter_mut().find(|cached| cached.name == rule.name) {
        *slot = rule;
        true
    } else if rules.len() >= cap {
        warn!(
            name = rule.name.as_str(),
            cap, "rule cache is full; the rule is not cached until the next Subscribe"
        );
        false
    } else {
        rules.push(rule);
        true
    }
}

fn ensure_online(
    link: &crate::adapters::secondary::daemon_link::DaemonLinkAdapter,
) -> Result<(), CommandError> {
    if link.is_online() {
        Ok(())
    } else {
        Err(CommandError::Unavailable("daemon offline".into()))
    }
}

fn link_error(error: &LinkError) -> CommandError {
    match error {
        LinkError::Offline | LinkError::Closed => CommandError::Unavailable(error.to_string()),
        LinkError::Timeout | LinkError::Rejected(_) | LinkError::Busy => {
            CommandError::Failed(error.to_string())
        }
    }
}

/// The daemon's `DefaultAction` from the config JSON it sent with `Subscribe`.
/// An absent, unparseable or unknown value means deny, matching the daemon's
/// own treatment of an empty action.
pub(crate) fn default_verdict(config_json: &str) -> Verdict {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(config_json) else {
        return Verdict::Deny;
    };
    value
        .get("DefaultAction")
        .or_else(|| value.get("defaultAction"))
        .and_then(serde_json::Value::as_str)
        .and_then(|text| text.parse::<Verdict>().ok())
        .unwrap_or(Verdict::Deny)
}

impl<N, W> AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    pub(crate) fn refresh_tray(&self) {
        let _ = self.inner.tray_refresh.try_send(());
    }

    async fn allow_denied(&self, id: u64, duration: RuleDuration) -> Result<(), CommandError> {
        let Some(connection) = self.inner.recent.connection(id) else {
            return Err(CommandError::NotFound(format!("denied connection {id}")));
        };
        let now = self.inner.clock.now_secs();
        let rule = build_rule(
            &connection,
            RuleScope::ProcessAndHost,
            Verdict::Allow,
            duration,
            now,
        )
        .map_err(|error| CommandError::Failed(error.to_string()))?;
        self.save(rule).await?;
        self.inner.recent.remove(id);
        Ok(())
    }
}

impl<N, W> PromptCommands for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    async fn answer(&self, id: PromptId, decision: Decision) -> Result<(), CommandError> {
        match self.inner.flow.answer(id, decision).await {
            AnswerOutcome::Applied | AnswerOutcome::AlreadyAnswered(_) => Ok(()),
            AnswerOutcome::NotFound => Err(CommandError::NotFound(format!("prompt {}", id.0))),
        }
    }
}

impl<N, W> ModeCommands for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    async fn set_mode(&self, mode: Mode) -> Result<(), CommandError> {
        let result = self.inner.mode.set_mode(mode).await;
        self.refresh_tray();
        result
    }

    async fn pause_filtering(&self, minutes: NonZeroU32) -> Result<(), CommandError> {
        let result = self.inner.mode.pause_filtering(minutes).await;
        self.refresh_tray();
        result
    }

    async fn resume_filtering(&self) -> Result<(), CommandError> {
        let result = self.inner.mode.resume_filtering().await;
        self.refresh_tray();
        result
    }
}

impl<N, W> SettingsCommands for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    async fn update_settings(&self, patch: SettingsPatch) -> Result<SettingsDto, CommandError> {
        let _guard = self.inner.mode.settings_lock().lock().await;
        let failed = |error: &dyn std::fmt::Display| CommandError::Failed(error.to_string());
        let current = self
            .inner
            .settings
            .load_settings()
            .map_err(|error| failed(&error))?;
        let next = current.with_patch(&patch).map_err(|error| failed(&error))?;
        self.inner
            .settings
            .save_settings(&next)
            .map_err(|error| failed(&error))?;
        self.inner.flow.set_limits(next.prompt_limits());
        *lock(&self.inner.retention) = RetentionPolicy::from_settings(&next);
        self.inner
            .sound
            .set_config(SoundConfig::from_settings(&next));
        self.refresh_tray();
        Ok(next.to_dto(self.inner.cell.get(), cfg!(feature = "geoip")))
    }
}

impl<N, W> RuleCommands for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    async fn toggle(&self, name: RuleName, enabled: bool) -> Result<(), CommandError> {
        let _guard = self.inner.rules_lock.lock().await;
        ensure_online(&self.inner.link)?;
        let current = {
            let rules = lock(&self.inner.rules);
            rules.iter().find(|rule| rule.name == name).cloned()
        };
        let Some(mut rule) = current else {
            return Err(CommandError::NotFound(format!("rule {}", name.as_str())));
        };
        if rule.enabled == enabled {
            return Ok(());
        }
        let action = if enabled {
            ConfigAction::EnableRule(rule.clone())
        } else {
            ConfigAction::DisableRule(rule.clone())
        };
        self.inner
            .link
            .send(action)
            .await
            .map_err(|error| link_error(&error))?;
        rule.enabled = enabled;
        let mut rules = lock(&self.inner.rules);
        if let Some(slot) = rules.iter_mut().find(|cached| cached.name == name) {
            *slot = rule;
        }
        drop(rules);
        Ok(())
    }

    async fn save(&self, rule: Rule) -> Result<(), CommandError> {
        let _guard = self.inner.rules_lock.lock().await;
        ensure_online(&self.inner.link)?;
        self.inner
            .link
            .send(ConfigAction::ChangeRule(rule.clone()))
            .await
            .map_err(|error| link_error(&error))?;
        let mut rules = lock(&self.inner.rules);
        upsert_rule(&mut rules, rule, MAX_RULES);
        drop(rules);
        Ok(())
    }

    async fn delete(&self, name: RuleName) -> Result<(), CommandError> {
        let _guard = self.inner.rules_lock.lock().await;
        ensure_online(&self.inner.link)?;
        self.inner
            .link
            .send(ConfigAction::DeleteRule(name.clone()))
            .await
            .map_err(|error| link_error(&error))?;
        let mut rules = lock(&self.inner.rules);
        rules.retain(|rule| rule.name != name);
        drop(rules);
        Ok(())
    }
}

impl<N, W> ProfileCommands for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    async fn switch(&self, name: ProfileName) -> Result<(), CommandError> {
        let result = self
            .inner
            .profiles
            .switch(&name)
            .await
            .map_err(CommandError::from);
        self.refresh_tray();
        result
    }
}

impl<N, W> ProfileListSource for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    async fn profiles(&self) -> Result<ProfilesDto, CommandError> {
        self.inner
            .profiles
            .profiles()
            .await
            .map_err(CommandError::from)
    }
}

impl<N, W> ProfileEditor for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    async fn save_profile(
        &self,
        name: ProfileName,
        rules: BTreeSet<RuleName>,
    ) -> Result<(), CommandError> {
        let result = self
            .inner
            .profiles
            .save_profile(name, rules)
            .await
            .map_err(CommandError::from);
        self.refresh_tray();
        result
    }

    async fn delete_profile(&self, name: ProfileName) -> Result<(), CommandError> {
        let result = self
            .inner
            .profiles
            .delete_profile(&name)
            .await
            .map_err(CommandError::from);
        self.refresh_tray();
        result
    }
}

impl<N, W> ProfileNetworkAdmin for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    async fn set_network_binding(
        &self,
        connection_id: String,
        profile: ProfileName,
    ) -> Result<(), CommandError> {
        let result = self
            .inner
            .profiles
            .set_network_binding(connection_id, profile)
            .await
            .map_err(CommandError::from);
        self.refresh_tray();
        result
    }

    async fn remove_network_binding(&self, connection_id: String) -> Result<(), CommandError> {
        self.inner
            .profiles
            .remove_network_binding(&connection_id)
            .await
            .map_err(CommandError::from)
    }

    async fn set_auto_switch(&self, enabled: bool) -> Result<(), CommandError> {
        let result = self
            .inner
            .profiles
            .set_auto_switch(enabled)
            .await
            .map_err(CommandError::from);
        self.refresh_tray();
        result
    }
}

impl<N, W> BlocklistCommands for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    async fn refresh(&self, name: SubscriptionName) -> Result<(), CommandError> {
        self.inner.blocklists.refresh(name).await
    }
}

impl<N, W> BlocklistQuery for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    async fn blocklists(&self) -> Result<BlocklistsDto, CommandError> {
        self.inner.blocklists.blocklists().await
    }
}

impl<N, W> BlocklistAdmin for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    async fn set_blocklist_enabled(
        &self,
        name: SubscriptionName,
        enabled: bool,
    ) -> Result<(), CommandError> {
        self.inner
            .blocklists
            .set_blocklist_enabled(name, enabled)
            .await
    }

    async fn add_blocklist(&self, mut entry: NewBlocklist) -> Result<(), CommandError> {
        if entry.refresh.is_none() {
            let settings = self.inner.settings.load_settings().unwrap_or_else(|error| {
                warn!(%error, "cannot read settings for blocklist cadence; using the default");
                Settings::default()
            });
            entry.refresh = Some(settings.blocklist_refresh);
        }
        self.inner.blocklists.add_blocklist(entry).await
    }
}

impl<N, W> SnapshotSource for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    fn snapshot(&self) -> impl Future<Output = SnapshotDto> + Send {
        let pending = self
            .inner
            .flow
            .open_prompts()
            .into_iter()
            .map(|open| PendingDto {
                prompt_id: open.id.0,
                process: open.view.process_path,
                destination: open.view.destination,
                age_secs: open.age_secs,
            })
            .collect();
        let stats = lock(&self.inner.stats).clone();
        let mode = self.inner.cell.get().as_str().to_owned();
        let daemon_online = self.inner.link.is_online();
        let settings = self.inner.settings.load_settings().unwrap_or_else(|error| {
            warn!(%error, "cannot read settings for snapshot; reporting defaults");
            Settings::default()
        });
        let settings = settings.to_dto(self.inner.cell.get(), cfg!(feature = "geoip"));
        async move {
            let profile = self
                .inner
                .profiles
                .summary()
                .await
                .active
                .map(|name| name.to_string());
            SnapshotDto {
                mode,
                daemon_online,
                profile,
                pending,
                counts: CountsDto::from(&stats),
                rules: stats.rules,
                settings,
            }
        }
    }
}

impl<N, W> RuleListSource for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    fn list_rules(&self) -> impl Future<Output = Result<Vec<RuleDto>, CommandError>> + Send {
        let result = ensure_online(&self.inner.link).map(|()| {
            let rules = lock(&self.inner.rules);
            rules.iter().map(RuleDto::from).collect()
        });
        std::future::ready(result)
    }
}

impl<N, W> PromptViewSource for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    fn prompt_view(
        &self,
        id: PromptId,
    ) -> impl Future<Output = Result<PromptView, CommandError>> + Send {
        std::future::ready(
            self.inner
                .flow
                .view(id)
                .ok_or_else(|| CommandError::NotFound(format!("prompt {}", id.0))),
        )
    }
}

impl<N, W> DeniedCommands for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    fn recently_denied(&self) -> impl Future<Output = Result<DeniedListDto, CommandError>> + Send {
        let items = self
            .inner
            .recent
            .snapshot()
            .into_iter()
            .map(|item| DeniedDto {
                id: item.id,
                label: item.label,
            })
            .collect();
        std::future::ready(Ok(DeniedListDto { items }))
    }

    async fn allow_denied(&self, id: u64, duration: RuleDuration) -> Result<(), CommandError> {
        Self::allow_denied(self, id, duration).await
    }
}

impl<N, W> WindowCommands for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    fn open_window(
        &self,
        target: WindowTarget,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        let result = match target {
            WindowTarget::Monitor => self.inner.launcher.launch_monitor(),
            WindowTarget::Rules => self.inner.launcher.launch_monitor_rules(),
            WindowTarget::Settings => self.inner.launcher.launch_settings(),
        };
        std::future::ready(result.map_err(|error| CommandError::Failed(error.to_string())))
    }
}

impl<N, W> StatsSink for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    fn ingest(&self, stats: StatsSnapshot, events: Vec<NewEvent>) {
        *lock(&self.inner.stats) = stats;
        let now = self.inner.clock.now_nanos();
        for event in events {
            if event.row.verdict != Verdict::Allow {
                let connection = connection_from_row(&event.row, event.uid);
                self.inner.recent.push(&connection);
            }
            // The single source of verdict tones is daemon-reported events:
            // the daemon echoes every connection, including AskRule answers.
            // A backlog event from a reconnect is too old to announce.
            if within_tone_window(now, event.row.timestamp_nanos) {
                self.inner.sound.play_verdict(event.row.verdict);
            }
            self.inner.subscribers.publish(event_dto(&event));
            self.inner.ingress.push(event);
        }
    }
}

impl<N, W> ConfigSink for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    fn replace(&self, snapshot: DaemonSnapshot) {
        let verdict = default_verdict(&snapshot.config_json);
        self.inner
            .flow
            .set_default_decision(Decision::once(verdict));
        if snapshot.skipped_rules > 0 {
            warn!(
                skipped = snapshot.skipped_rules,
                "daemon sent rules that failed validation"
            );
        }
        let mut rules = snapshot.rules;
        if rules.len() > MAX_RULES {
            warn!(
                sent = rules.len(),
                cap = MAX_RULES,
                "daemon sent more rules than the cache holds; truncating"
            );
            rules.truncate(MAX_RULES);
        }
        *lock(&self.inner.rules) = rules;
    }
}

impl<N, W> AlertSink for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    fn push(&self, alert: AlertRecord) {
        match alert.level {
            AlertLevel::Error | AlertLevel::Warning => {
                warn!(id = alert.id, "daemon alert: {}", alert.message);
            }
            AlertLevel::Info => {
                tracing::info!(id = alert.id, "daemon alert: {}", alert.message);
            }
        }
        let mut alerts = lock(&self.inner.alerts);
        if alerts.len() >= ALERTS_CAP {
            alerts.pop_front();
        }
        alerts.push_back(alert);
    }
}

impl<N, W> TrayCommands for AgentCore<N, W>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    async fn act(&self, id: ActionId) {
        match id {
            ActionId::SetMode(setting) => {
                if let Err(error) = self.set_mode(Mode::from(setting)).await {
                    warn!(%error, "tray could not switch mode");
                }
            }
            ActionId::SwitchProfile(name) => {
                if let Err(error) = self.inner.profiles.switch(&name).await {
                    warn!(%error, "tray could not switch profile");
                }
            }
            ActionId::Pause(minutes) => {
                if let Some(minutes) = NonZeroU32::new(minutes)
                    && let Err(error) = self.pause_filtering(minutes).await
                {
                    warn!(%error, "tray could not pause filtering");
                }
            }
            ActionId::Resume => {
                if let Err(error) = self.inner.mode.pause_handler().resume_now().await {
                    warn!(%error, "tray could not resume filtering");
                }
            }
            ActionId::OpenMonitor => {
                if let Err(error) = self.inner.launcher.launch_monitor() {
                    warn!(%error, "could not open the monitor window");
                }
            }
            ActionId::OpenPrompt => {
                if let Some(open) = self.inner.flow.open_prompts().into_iter().next()
                    && let Err(error) = self.inner.launcher.open_prompt(open.id, None)
                {
                    warn!(%error, "could not open the prompt window");
                }
            }
            ActionId::AllowDeniedOnce(entry) => {
                if let Err(error) = Self::allow_denied(self, entry, RuleDuration::Once).await {
                    warn!(%error, "tray could not allow the denied connection");
                }
            }
            ActionId::AllowDeniedAlways(entry) => {
                if let Err(error) = Self::allow_denied(self, entry, RuleDuration::Always).await {
                    warn!(%error, "tray could not allow the denied connection");
                }
            }
            ActionId::OpenControlCenter => {
                if let Err(error) = self.inner.launcher.launch_control_center() {
                    warn!(%error, "could not open the control center window");
                }
            }
            ActionId::Quit => self.inner.quit.notify_one(),
        }
        self.refresh_tray();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::rule::{Operand, Operator};

    type R = Result<(), Box<dyn std::error::Error>>;

    fn rule(name: &str) -> Result<Rule, Box<dyn std::error::Error>> {
        Ok(Rule {
            name: name.parse()?,
            description: String::new(),
            enabled: true,
            precedence: false,
            nolog: false,
            verdict: Verdict::Allow,
            duration: "always".parse()?,
            operator: Operator::simple(Operand::DestHost, "example.com", false)?,
            created: 1,
        })
    }

    #[test]
    fn upsert_rule_caps_new_names_and_replaces_existing_ones() -> R {
        let mut rules: Vec<Rule> = Vec::new();
        assert!(upsert_rule(&mut rules, rule("one")?, 2));
        assert!(upsert_rule(&mut rules, rule("two")?, 2));
        // A third new name is refused once the cap is reached.
        assert!(!upsert_rule(&mut rules, rule("three")?, 2));
        assert_eq!(rules.len(), 2);
        assert!(rules.iter().all(|cached| cached.name.as_str() != "three"));
        // Replacing an existing name still works at the cap.
        let mut replacement = rule("one")?;
        replacement.enabled = false;
        assert!(upsert_rule(&mut rules, replacement, 2));
        assert_eq!(rules.len(), 2);
        let one = rules
            .iter()
            .find(|cached| cached.name.as_str() == "one")
            .ok_or("missing one")?;
        assert!(!one.enabled);
        Ok(())
    }

    #[test]
    fn only_recent_events_are_inside_the_tone_window() {
        let now = 1_800_000_000_000_000_000_i64;
        assert!(within_tone_window(now, now));
        assert!(within_tone_window(now, now - 5_000_000_000));
        assert!(!within_tone_window(now, now - 5_000_000_001));
        assert!(!within_tone_window(now, 1_700_000_000_000_000_000));
        // A timestamp slightly ahead of the local clock stays fresh.
        assert!(within_tone_window(now, now + 1_000_000_000));
    }
}
