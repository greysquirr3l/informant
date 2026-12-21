//! Use case: store, edit and activate profiles, and auto-switch on a network
//! change.
//!
//! A profile is a named set of managed rules to enable; every other managed
//! rule is disabled. Switching computes the minimal enable/disable list with
//! [`domain::profile::diff`], sends only the differing rules through the
//! daemon link, and persists the active profile only after every change was
//! acknowledged. Switching to the profile that is already in effect therefore
//! sends nothing the second time.
//!
//! The store is a small TOML file under the user's config directory; the two
//! narrow ports below keep the file and the daemon link outside this module.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use thiserror::Error;

use crate::application::daemon_link::LinkError;
use crate::application::ipc::{NetworkBindingDto, ProfileDto, ProfilesDto};
use crate::domain::profile::{
    NetworkBinding, Profile, ProfileError as DomainProfileError, ProfileName, Profiles, diff,
    profile_for_network,
};
use crate::domain::rule::Rule;
use crate::domain::value::RuleName;

/// Largest profiles file that is read.
pub const MAX_PROFILES_BYTES: u64 = 256 * 1024;

/// Longest accepted network connection id in characters.
pub const CONNECTION_ID_MAX: usize = 256;

/// Why the profiles file could not be read or written.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProfileStoreError {
    /// File system error.
    #[error("profiles file I/O: {0}")]
    Io(String),
    /// The file is not valid TOML or holds an invalid profile value.
    #[error("profiles file parse: {0}")]
    Parse(String),
    /// The file exceeds [`MAX_PROFILES_BYTES`].
    #[error("profiles file is larger than {0} bytes")]
    TooLarge(u64),
    /// The path is relative, under `/etc`, contains `..`, or escapes its
    /// config directory through a symlink.
    #[error("forbidden profiles path: {0}")]
    ForbiddenPath(String),
}

/// Everything the profiles screen and the tray switcher show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileConfig {
    /// Profiles and the active marker.
    pub profiles: Profiles,
    /// Network connection id to profile bindings.
    pub bindings: Vec<NetworkBinding>,
    /// Whether a network change may activate a bound profile.
    pub auto_switch: bool,
}

impl ProfileConfig {
    /// Every rule named by any profile: the rules the profile system manages.
    ///
    /// Rules outside this set are never enabled or disabled by a switch.
    #[must_use]
    pub fn managed_names(&self) -> BTreeSet<RuleName> {
        self.profiles
            .items
            .iter()
            .flat_map(|profile| profile.enabled_rules.iter().cloned())
            .collect()
    }

    /// The profile bound to `connection_id`, when that profile still exists.
    #[must_use]
    pub fn binding_target(&self, connection_id: &str) -> Option<&ProfileName> {
        profile_for_network(&self.bindings, connection_id)
            .filter(|name| self.profiles.get(name).is_some())
    }
}

/// What went wrong while editing or switching profiles.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProfileError {
    /// No profile has this name.
    #[error("{0} not found")]
    NotFound(String),
    /// The daemon link is offline or closed.
    #[error("unavailable: {0}")]
    Unavailable(String),
    /// A value was not acceptable.
    #[error("{0}")]
    Invalid(String),
    /// The operation failed part-way; nothing was silently ignored.
    #[error("{0}")]
    Failed(String),
    /// The profiles file could not be read or written.
    #[error(transparent)]
    Store(#[from] ProfileStoreError),
}

/// Reads and writes the profiles file.
pub trait ProfileStore: Sync {
    /// Load the saved configuration; a missing file is an empty default.
    ///
    /// # Errors
    /// Fails when the file is unreadable, invalid, oversized or a forbidden path.
    fn load(&self) -> Result<ProfileConfig, ProfileStoreError>;

    /// Replace the saved configuration atomically.
    ///
    /// # Errors
    /// Fails when the file cannot be written safely.
    fn save(&self, config: &ProfileConfig) -> Result<(), ProfileStoreError>;
}

/// The daemon rules a profile switch needs.
pub trait ProfileRuleLink: Sync {
    /// Every rule the daemon last reported.
    #[must_use]
    fn loaded(&self) -> Vec<Rule>;

    /// Whether the daemon stream is attached.
    #[must_use]
    fn online(&self) -> bool;

    /// Send `ENABLE_RULE` or `DISABLE_RULE` for `rule` and wait for the
    /// daemon's answer.
    fn set_enabled(
        &self,
        rule: Rule,
        enable: bool,
    ) -> impl Future<Output = Result<(), LinkError>> + Send;
}

/// Parse a `NetworkManager` connection id at the boundary.
///
/// # Errors
/// Rejects an empty, control-character or longer-than-[`CONNECTION_ID_MAX`]
/// value with a reason.
pub fn parse_connection_id(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty connection id");
    }
    if trimmed.chars().count() > CONNECTION_ID_MAX {
        return Err("connection id is too long");
    }
    if trimmed.chars().any(char::is_control) {
        return Err("connection id contains control characters");
    }
    Ok(trimmed.to_owned())
}

/// The profile activated on an automatic network switch, if any. Pure: the
/// opt-in flag and the first matching binding decide.
#[must_use]
pub fn auto_switch_target<'a>(
    config: &'a ProfileConfig,
    connection_id: &str,
) -> Option<&'a ProfileName> {
    if !config.auto_switch {
        return None;
    }
    config.binding_target(connection_id)
}

/// Two names of the tray and snapshot summary: every profile plus the active
/// one, loaded best-effort.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileSummary {
    /// Profile names in insertion order.
    pub names: Vec<ProfileName>,
    /// Active profile, if any.
    pub active: Option<ProfileName>,
}

/// The profile use case behind the IPC ports, tray and auto-switch task.
///
/// One lock serialises file writes and rule changes so a network change cannot
/// race a manual switch or edit. The latest primary connection id is kept so
/// enabling auto-switch (or binding the current network) can apply the binding
/// immediately.
#[derive(Debug)]
pub struct ProfileService<S: ProfileStore + Send + Sync + 'static, R: ProfileRuleLink> {
    store: Arc<S>,
    rules: R,
    lock: tokio::sync::Mutex<()>,
    network: Mutex<Option<String>>,
}

impl<S: ProfileStore + Send + Sync + 'static, R: ProfileRuleLink> ProfileService<S, R> {
    /// Build the service from the store and the daemon rule link.
    pub fn new(store: S, rules: R) -> Self {
        Self {
            store: Arc::new(store),
            rules,
            lock: tokio::sync::Mutex::new(()),
            network: Mutex::new(None),
        }
    }

    fn network_snapshot(&self) -> Option<String> {
        self.network
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn join_error(error: &tokio::task::JoinError) -> ProfileError {
        ProfileError::Failed(format!("profiles file task failed: {error}"))
    }

    /// Read the store on the blocking pool: the file read must not stall the
    /// agent's current-thread runtime.
    async fn load(&self) -> Result<ProfileConfig, ProfileError> {
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || store.load())
            .await
            .map_err(|error| Self::join_error(&error))?
            .map_err(ProfileError::from)
    }

    /// Write the store on the blocking pool: fsync of the file and its
    /// directory must not stall prompt-deadline ticks.
    async fn save(&self, config: &ProfileConfig) -> Result<(), ProfileError> {
        let store = Arc::clone(&self.store);
        let config = config.clone();
        tokio::task::spawn_blocking(move || store.save(&config))
            .await
            .map_err(|error| Self::join_error(&error))?
            .map_err(ProfileError::from)
    }

    /// Profiles, bindings, auto-switch and current network for the Profiles
    /// screen.
    ///
    /// # Errors
    /// Fails when the profiles file cannot be read.
    pub async fn profiles(&self) -> Result<ProfilesDto, ProfileError> {
        let _guard = self.lock.lock().await;
        let config = self.load().await?;
        let current = self.network_snapshot();
        Ok(to_dto(&config, current.as_deref()))
    }

    /// Names and active marker for the tray and snapshot, best-effort.
    ///
    /// Reads the store on the blocking pool so the agent's current-thread
    /// runtime is not stalled; a load failure yields an empty summary.
    #[must_use]
    pub async fn summary(&self) -> ProfileSummary {
        self.load().await.map_or_else(
            |_| ProfileSummary::default(),
            |config| ProfileSummary {
                names: config
                    .profiles
                    .items
                    .into_iter()
                    .map(|profile| profile.name)
                    .collect(),
                active: config.profiles.active,
            },
        )
    }

    /// Create a profile or replace its enabled rule set.
    ///
    /// # Errors
    /// Fails when the file cannot be read or written, or the name is refused.
    pub async fn save_profile(
        &self,
        name: ProfileName,
        rules: BTreeSet<RuleName>,
    ) -> Result<(), ProfileError> {
        let _guard = self.lock.lock().await;
        let mut config = self.load().await?;
        let profile = Profile {
            name: name.clone(),
            enabled_rules: rules,
        };
        if let Some(slot) = config.profiles.items.iter_mut().find(|p| p.name == name) {
            if slot.enabled_rules == profile.enabled_rules {
                return Ok(());
            }
            *slot = profile;
        } else {
            config.profiles.add(profile).map_err(domain_error)?;
        }
        self.save(&config).await?;
        Ok(())
    }

    /// Remove a profile and every network binding that pointed at it.
    ///
    /// # Errors
    /// Fails when no profile has that name or the file cannot be written.
    pub async fn delete_profile(&self, name: &ProfileName) -> Result<(), ProfileError> {
        let _guard = self.lock.lock().await;
        let mut config = self.load().await?;
        config.profiles.remove(name).map_err(domain_error)?;
        config.bindings.retain(|binding| &binding.profile != name);
        self.save(&config).await?;
        Ok(())
    }

    /// Map a network connection id to a profile.
    ///
    /// # Errors
    /// Fails when the profile does not exist, the file cannot be written, or
    /// auto-switch is on for the current network and applying it fails.
    pub async fn set_network_binding(
        &self,
        connection_id: String,
        profile: ProfileName,
    ) -> Result<(), ProfileError> {
        let apply_now = {
            let _guard = self.lock.lock().await;
            let mut config = self.load().await?;
            if config.profiles.get(&profile).is_none() {
                return Err(ProfileError::NotFound(format!("profile {profile}")));
            }
            let binding = NetworkBinding {
                connection_id: connection_id.clone(),
                profile,
            };
            if let Some(slot) = config
                .bindings
                .iter_mut()
                .find(|b| b.connection_id == connection_id)
            {
                if *slot != binding {
                    *slot = binding;
                    self.save(&config).await?;
                }
            } else {
                config.bindings.push(binding);
                self.save(&config).await?;
            }
            let enabled = config.auto_switch;
            enabled && self.network_snapshot().as_deref() == Some(connection_id.as_str())
        };
        if apply_now {
            self.switch_bound(&connection_id).await?;
        }
        Ok(())
    }

    /// Remove the binding for a connection id; removing a missing binding is a
    /// no-op.
    ///
    /// # Errors
    /// Fails when the file cannot be read or written.
    pub async fn remove_network_binding(&self, connection_id: &str) -> Result<(), ProfileError> {
        let _guard = self.lock.lock().await;
        let mut config = self.load().await?;
        let before = config.bindings.len();
        config
            .bindings
            .retain(|binding| binding.connection_id != connection_id);
        if config.bindings.len() == before {
            return Ok(());
        }
        self.save(&config).await?;
        Ok(())
    }

    /// Turn the opt-in auto-switch on or off. Enabling it applies the current
    /// network's binding immediately when one exists.
    ///
    /// # Errors
    /// Fails when the file cannot be read or written, or applying the current
    /// binding fails.
    pub async fn set_auto_switch(&self, enabled: bool) -> Result<(), ProfileError> {
        {
            let _guard = self.lock.lock().await;
            let mut config = self.load().await?;
            if config.auto_switch != enabled {
                config.auto_switch = enabled;
                self.save(&config).await?;
            }
        }
        if enabled && let Some(connection_id) = self.network_snapshot() {
            self.switch_bound(&connection_id).await?;
        }
        Ok(())
    }

    /// Record the primary connection id reported by `NetworkManager` and apply
    /// the bound profile when auto-switch is on.
    ///
    /// # Errors
    /// Fails when the file is unreadable or switching the bound profile fails.
    pub async fn network_changed(
        &self,
        connection_id: Option<String>,
    ) -> Result<Option<ProfileName>, ProfileError> {
        {
            let mut current = self.network.lock().unwrap_or_else(PoisonError::into_inner);
            (*current).clone_from(&connection_id);
        }
        let Some(connection_id) = connection_id else {
            return Ok(None);
        };
        self.switch_bound(&connection_id).await
    }

    async fn switch_bound(&self, connection_id: &str) -> Result<Option<ProfileName>, ProfileError> {
        let target = {
            let _guard = self.lock.lock().await;
            let config = self.load().await?;
            auto_switch_target(&config, connection_id).cloned()
        };
        let Some(name) = target else {
            return Ok(None);
        };
        self.switch(&name).await?;
        Ok(Some(name))
    }

    /// Activate `name`, sending only the rule changes that differ from the
    /// current daemon state.
    ///
    /// The active marker is persisted only after every change succeeded. A
    /// failed change reports how many were applied; the rule cache reflects
    /// the accepted ones, so retrying recomputes the remainder.
    ///
    /// # Errors
    /// [`ProfileError::NotFound`] for an unknown profile,
    /// [`ProfileError::Unavailable`] when the daemon is offline and changes
    /// are needed, or [`ProfileError::Failed`] when a change fails.
    pub async fn switch(&self, name: &ProfileName) -> Result<(), ProfileError> {
        let _guard = self.lock.lock().await;
        let mut config = self.load().await?;
        let target = config
            .profiles
            .get(name)
            .cloned()
            .ok_or_else(|| ProfileError::NotFound(format!("profile {name}")))?;
        let loaded = self.rules.loaded();
        let by_name: BTreeMap<&RuleName, &Rule> =
            loaded.iter().map(|rule| (&rule.name, rule)).collect();
        let managed: Vec<(RuleName, bool)> = config
            .managed_names()
            .into_iter()
            .map(|rule_name| {
                let enabled = by_name.get(&rule_name).is_some_and(|rule| rule.enabled);
                (rule_name, enabled)
            })
            .collect();
        let changes = diff(&managed, &target);
        if changes.is_empty() {
            if config.profiles.active.as_ref() != Some(name) {
                config.profiles.active = Some(name.clone());
                self.save(&config).await?;
            }
            return Ok(());
        }
        if !self.rules.online() {
            return Err(ProfileError::Unavailable("daemon offline".into()));
        }
        let mut pending: Vec<(Rule, bool)> = Vec::with_capacity(changes.len());
        for change in &changes {
            let rule = by_name.get(&change.rule).copied().ok_or_else(|| {
                ProfileError::Failed(format!(
                    "profile {name} needs rule {}, which the daemon has not loaded",
                    change.rule.as_str()
                ))
            })?;
            pending.push((rule.clone(), change.enable));
        }
        let total = pending.len();
        for (index, (rule, enable)) in pending.into_iter().enumerate() {
            let rule_name = rule.name.clone();
            if let Err(error) = self.rules.set_enabled(rule, enable).await {
                return Err(match error {
                    LinkError::Offline | LinkError::Closed => {
                        if index == 0 {
                            ProfileError::Unavailable(error.to_string())
                        } else {
                            ProfileError::Failed(format!(
                                "applied {index} of {total} changes, then rule {} failed: {error}",
                                rule_name.as_str()
                            ))
                        }
                    }
                    other => ProfileError::Failed(format!(
                        "applied {index} of {total} changes, then rule {} failed: {other}",
                        rule_name.as_str()
                    )),
                });
            }
        }
        config.profiles.active = Some(name.clone());
        self.save(&config).await?;
        Ok(())
    }
}

fn domain_error(error: DomainProfileError) -> ProfileError {
    match error {
        DomainProfileError::NotFound(name) => ProfileError::NotFound(format!("profile {name}")),
        other => ProfileError::Invalid(other.to_string()),
    }
}

/// Convert the stored configuration to the IPC reply DTO.
#[must_use]
pub fn to_dto(config: &ProfileConfig, current_network: Option<&str>) -> ProfilesDto {
    ProfilesDto {
        profiles: config
            .profiles
            .items
            .iter()
            .map(|profile| ProfileDto {
                name: profile.name.to_string(),
                rules: profile
                    .enabled_rules
                    .iter()
                    .map(|rule| rule.as_str().to_owned())
                    .collect(),
                active: config.profiles.active.as_ref() == Some(&profile.name),
            })
            .collect(),
        active: config.profiles.active.as_ref().map(ToString::to_string),
        auto_switch: config.auto_switch,
        bindings: config
            .bindings
            .iter()
            .map(|binding| NetworkBindingDto {
                connection_id: binding.connection_id.clone(),
                profile: binding.profile.to_string(),
            })
            .collect(),
        current_network: current_network.map(ToOwned::to_owned),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::rule::{Operand, Operator};
    use crate::domain::value::Verdict;
    use std::sync::{Arc, MutexGuard, PoisonError};

    type R = Result<(), Box<dyn std::error::Error>>;

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[derive(Debug, Clone, Default)]
    struct MemStore {
        config: Arc<Mutex<ProfileConfig>>,
        saves: Arc<Mutex<usize>>,
    }

    impl ProfileStore for MemStore {
        fn load(&self) -> Result<ProfileConfig, ProfileStoreError> {
            Ok(lock(&self.config).clone())
        }

        fn save(&self, config: &ProfileConfig) -> Result<(), ProfileStoreError> {
            *lock(&self.config) = config.clone();
            *lock(&self.saves) += 1;
            Ok(())
        }
    }

    #[derive(Debug, Clone)]
    struct FakeRules {
        rules: Arc<Mutex<Vec<Rule>>>,
        sent: Arc<Mutex<Vec<(String, bool)>>>,
        online: Arc<Mutex<bool>>,
        fail_rule: Arc<Mutex<Option<String>>>,
    }

    impl FakeRules {
        fn new(rules: Vec<Rule>) -> Self {
            Self {
                rules: Arc::new(Mutex::new(rules)),
                sent: Arc::new(Mutex::new(Vec::new())),
                online: Arc::new(Mutex::new(true)),
                fail_rule: Arc::new(Mutex::new(None)),
            }
        }

        fn set_online(&self, online: bool) {
            *lock(&self.online) = online;
        }

        fn fail_on(&self, rule: &str) {
            *lock(&self.fail_rule) = Some(rule.to_owned());
        }

        fn sent(&self) -> Vec<(String, bool)> {
            lock(&self.sent).clone()
        }

        fn clear_sent(&self) {
            lock(&self.sent).clear();
        }
    }

    impl ProfileRuleLink for FakeRules {
        fn loaded(&self) -> Vec<Rule> {
            lock(&self.rules).clone()
        }

        fn online(&self) -> bool {
            *lock(&self.online)
        }

        fn set_enabled(
            &self,
            rule: Rule,
            enable: bool,
        ) -> impl Future<Output = Result<(), LinkError>> + Send {
            if !self.online() {
                return std::future::ready(Err(LinkError::Offline));
            }
            let failed = lock(&self.fail_rule).clone();
            if failed.as_deref() == Some(rule.name.as_str()) {
                *lock(&self.fail_rule) = None;
                return std::future::ready(Err(LinkError::Rejected("refused by test".into())));
            }
            lock(&self.sent).push((rule.name.as_str().to_owned(), enable));
            let mut rules = lock(&self.rules);
            if let Some(slot) = rules.iter_mut().find(|cached| cached.name == rule.name) {
                slot.enabled = enable;
            }
            drop(rules);
            std::future::ready(Ok(()))
        }
    }

    fn rule(name: &str, enabled: bool) -> Result<Rule, Box<dyn std::error::Error>> {
        Ok(Rule {
            name: name.parse()?,
            description: String::new(),
            enabled,
            precedence: false,
            nolog: false,
            verdict: Verdict::Allow,
            duration: "always".parse()?,
            operator: Operator::simple(Operand::DestHost, "example.com", false)?,
            created: 1,
        })
    }

    fn names(values: &[&str]) -> Result<BTreeSet<RuleName>, Box<dyn std::error::Error>> {
        values
            .iter()
            .map(|value| value.parse::<RuleName>())
            .collect::<Result<BTreeSet<_>, _>>()
            .map_err(Into::into)
    }

    fn service(
        rules: &[Rule],
        profile: &str,
        enabled: &[&str],
    ) -> Result<(ProfileService<MemStore, FakeRules>, FakeRules), Box<dyn std::error::Error>> {
        let store = MemStore::default();
        let config = ProfileConfig {
            profiles: Profiles {
                items: vec![Profile {
                    name: profile.parse()?,
                    enabled_rules: names(enabled)?,
                }],
                active: None,
            },
            bindings: Vec::new(),
            auto_switch: false,
        };
        store.save(&config)?;
        let fake = FakeRules::new(rules.to_vec());
        Ok((ProfileService::new(store, fake.clone()), fake))
    }

    #[derive(Debug, Clone, Copy)]
    struct FailStore;

    impl ProfileStore for FailStore {
        fn load(&self) -> Result<ProfileConfig, ProfileStoreError> {
            Err(ProfileStoreError::Io("unavailable in test".to_owned()))
        }

        fn save(&self, _config: &ProfileConfig) -> Result<(), ProfileStoreError> {
            Err(ProfileStoreError::Io("unavailable in test".to_owned()))
        }
    }

    #[tokio::test]
    async fn summary_lists_names_and_active_and_defaults_on_load_error() -> R {
        let store = MemStore::default();
        store.save(&ProfileConfig {
            profiles: Profiles {
                items: vec![
                    Profile {
                        name: "Home".parse()?,
                        enabled_rules: names(&["allow-a"])?,
                    },
                    Profile {
                        name: "Work".parse()?,
                        enabled_rules: names(&["allow-b"])?,
                    },
                ],
                active: Some("Work".parse()?),
            },
            bindings: Vec::new(),
            auto_switch: false,
        })?;
        let service = ProfileService::new(store, FakeRules::new(Vec::new()));
        let summary = service.summary().await;
        let expected = vec![
            "Home".parse::<ProfileName>()?,
            "Work".parse::<ProfileName>()?,
        ];
        assert_eq!(summary.names, expected);
        assert_eq!(
            summary.active.as_ref().map(ProfileName::as_str),
            Some("Work")
        );

        let failing = ProfileService::new(FailStore, FakeRules::new(Vec::new()));
        assert_eq!(failing.summary().await, ProfileSummary::default());
        Ok(())
    }

    #[tokio::test]
    async fn switching_twice_sends_nothing_the_second_time() -> R {
        let (service, rules) = service(&[rule("allow-a", false)?], "Home", &["allow-a"])?;
        let home: ProfileName = "Home".parse()?;
        service.switch(&home).await?;
        assert_eq!(rules.sent(), vec![("allow-a".to_owned(), true)]);
        let snapshot = service.profiles().await?;
        assert_eq!(snapshot.active.as_deref(), Some("Home"));

        service.switch(&home).await?;
        assert_eq!(
            rules.sent(),
            vec![("allow-a".to_owned(), true)],
            "the second switch must not notify the daemon"
        );
        Ok(())
    }

    #[tokio::test]
    async fn switch_applies_only_the_minimal_diff() -> R {
        let store = MemStore::default();
        store.save(&ProfileConfig {
            profiles: Profiles {
                items: vec![
                    Profile {
                        name: "Home".parse()?,
                        enabled_rules: names(&["allow-a"])?,
                    },
                    Profile {
                        name: "Work".parse()?,
                        enabled_rules: names(&["allow-b"])?,
                    },
                ],
                active: Some("Home".parse()?),
            },
            bindings: Vec::new(),
            auto_switch: false,
        })?;
        let fake = FakeRules::new(vec![
            rule("allow-a", true)?,
            rule("allow-b", false)?,
            rule("unmanaged-c", true)?,
        ]);
        let service = ProfileService::new(store, fake.clone());
        let work: ProfileName = "Work".parse()?;
        service.switch(&work).await?;
        assert_eq!(
            fake.sent(),
            vec![("allow-a".to_owned(), false), ("allow-b".to_owned(), true)]
        );
        let loaded = fake.loaded();
        let unmanaged = loaded
            .iter()
            .find(|r| r.name.as_str() == "unmanaged-c")
            .ok_or("unmanaged rule")?;
        assert!(
            unmanaged.enabled,
            "rules outside every profile are untouched"
        );
        assert_eq!(service.profiles().await?.active.as_deref(), Some("Work"));
        Ok(())
    }

    #[tokio::test]
    async fn unknown_profile_and_offline_daemon_are_reported() -> R {
        let (service, rules) = service(&[rule("allow-a", false)?], "Home", &["allow-a"])?;
        let ghost: ProfileName = "Ghost".parse()?;
        assert!(matches!(
            service.switch(&ghost).await,
            Err(ProfileError::NotFound(message)) if message.contains("Ghost")
        ));

        rules.set_online(false);
        let home: ProfileName = "Home".parse()?;
        assert!(matches!(
            service.switch(&home).await,
            Err(ProfileError::Unavailable(_))
        ));
        assert_eq!(rules.sent(), Vec::new(), "nothing was sent while offline");
        assert_eq!(
            service.profiles().await?.active,
            None,
            "a refused switch leaves the active profile unchanged"
        );
        Ok(())
    }

    #[tokio::test]
    async fn offline_switch_with_no_changes_still_records_active() -> R {
        let (service, rules) = service(&[rule("allow-a", true)?], "Home", &["allow-a"])?;
        rules.set_online(false);
        let home: ProfileName = "Home".parse()?;
        service.switch(&home).await?;
        assert_eq!(rules.sent(), Vec::new());
        assert_eq!(service.profiles().await?.active.as_deref(), Some("Home"));
        Ok(())
    }

    #[tokio::test]
    async fn missing_profile_rule_fails_before_any_send() -> R {
        let (service, rules) = service(&[rule("allow-a", false)?], "Home", &["ghost"])?;
        let home: ProfileName = "Home".parse()?;
        match service.switch(&home).await {
            Err(ProfileError::Failed(message)) => assert!(message.contains("ghost"), "{message}"),
            other => return Err(format!("expected Failed, got {other:?}").into()),
        }
        assert_eq!(
            rules.sent(),
            Vec::new(),
            "precheck prevents a partial switch"
        );
        Ok(())
    }

    #[tokio::test]
    async fn partial_failure_is_reported_and_retry_finishes() -> R {
        let (service, rules) = service(
            &[rule("allow-a", false)?, rule("allow-b", false)?],
            "Home",
            &["allow-a", "allow-b"],
        )?;
        rules.fail_on("allow-b");
        let home: ProfileName = "Home".parse()?;
        match service.switch(&home).await {
            Err(ProfileError::Failed(message)) => {
                assert!(message.contains("applied 1 of 2"), "{message}");
            }
            other => return Err(format!("expected Failed, got {other:?}").into()),
        }
        assert_eq!(service.profiles().await?.active, None);
        assert_eq!(rules.sent(), vec![("allow-a".to_owned(), true)]);

        rules.clear_sent();
        service.switch(&home).await?;
        assert_eq!(
            rules.sent(),
            vec![("allow-b".to_owned(), true)],
            "retry applies only the remaining change"
        );
        assert_eq!(service.profiles().await?.active.as_deref(), Some("Home"));
        Ok(())
    }

    #[tokio::test]
    async fn saving_deleting_and_binding_persist() -> R {
        let store = MemStore::default();
        let fake = FakeRules::new(Vec::new());
        let service = ProfileService::new(store.clone(), fake);
        let home: ProfileName = "Home".parse()?;
        service
            .save_profile(home.clone(), names(&["allow-a"])?)
            .await?;
        let first_saves = *lock(&store.saves);
        service
            .save_profile(home.clone(), names(&["allow-a"])?)
            .await?;
        assert_eq!(
            *lock(&store.saves),
            first_saves,
            "unchanged save writes nothing"
        );
        service
            .save_profile(home.clone(), names(&["allow-a", "allow-b"])?)
            .await?;
        let dto = service.profiles().await?;
        assert_eq!(dto.profiles.len(), 1);
        let profile = dto.profiles.first().ok_or("profile")?;
        assert_eq!(profile.name, "Home");
        assert_eq!(profile.rules, vec!["allow-a", "allow-b"]);

        let ghost: ProfileName = "Ghost".parse()?;
        assert!(matches!(
            service
                .set_network_binding("HomeWiFi".to_owned(), ghost)
                .await,
            Err(ProfileError::NotFound(_))
        ));
        service
            .set_network_binding("HomeWiFi".to_owned(), home.clone())
            .await?;
        service.remove_network_binding("Missing").await?;
        let dto = service.profiles().await?;
        assert_eq!(dto.bindings.len(), 1);
        assert_eq!(
            dto.bindings.first().map(|b| b.connection_id.as_str()),
            Some("HomeWiFi")
        );

        service.delete_profile(&home).await?;
        let dto = service.profiles().await?;
        assert_eq!(dto.profiles, Vec::new());
        assert!(
            dto.bindings.is_empty(),
            "deleting a profile removes its bindings"
        );
        assert!(matches!(
            service.delete_profile(&home).await,
            Err(ProfileError::NotFound(_))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn auto_switch_is_opt_in_and_follows_bindings() -> R {
        let store = MemStore::default();
        store.save(&ProfileConfig {
            profiles: Profiles {
                items: vec![
                    Profile {
                        name: "Home".parse()?,
                        enabled_rules: names(&["allow-a"])?,
                    },
                    Profile {
                        name: "Work".parse()?,
                        enabled_rules: names(&["allow-b"])?,
                    },
                ],
                active: None,
            },
            bindings: Vec::new(),
            auto_switch: false,
        })?;
        let fake = FakeRules::new(vec![rule("allow-a", false)?, rule("allow-b", false)?]);
        let service = ProfileService::new(store, fake.clone());
        let home: ProfileName = "Home".parse()?;
        let work: ProfileName = "Work".parse()?;
        service
            .set_network_binding("HomeWiFi".to_owned(), home.clone())
            .await?;
        service
            .set_network_binding("OfficeWiFi".to_owned(), work.clone())
            .await?;

        assert_eq!(
            service.network_changed(Some("HomeWiFi".to_owned())).await?,
            None,
            "auto-switch is opt-in"
        );
        assert_eq!(fake.sent(), Vec::new());

        service.set_auto_switch(true).await?;
        assert_eq!(
            fake.sent(),
            vec![("allow-a".to_owned(), true)],
            "enabling applies the current network immediately"
        );
        assert_eq!(
            service
                .network_changed(Some("OfficeWiFi".to_owned()))
                .await?,
            Some(work)
        );
        assert_eq!(
            fake.sent(),
            vec![
                ("allow-a".to_owned(), true),
                ("allow-a".to_owned(), false),
                ("allow-b".to_owned(), true),
            ]
        );
        assert_eq!(service.profiles().await?.active.as_deref(), Some("Work"));
        assert_eq!(
            service
                .network_changed(Some("OfficeWiFi".to_owned()))
                .await?,
            Some("Work".parse()?),
            "repeating the same network is a no-op switch"
        );
        assert_eq!(fake.sent().len(), 3);
        assert_eq!(service.network_changed(None).await?, None);
        Ok(())
    }

    #[test]
    fn auto_switch_target_requires_flag_binding_and_existing_profile() -> R {
        let mut config = ProfileConfig {
            profiles: Profiles {
                items: vec![Profile {
                    name: "Home".parse()?,
                    enabled_rules: BTreeSet::new(),
                }],
                active: None,
            },
            bindings: vec![NetworkBinding {
                connection_id: "HomeWiFi".to_owned(),
                profile: "Home".parse()?,
            }],
            auto_switch: false,
        };
        assert!(auto_switch_target(&config, "HomeWiFi").is_none());
        config.auto_switch = true;
        assert_eq!(
            auto_switch_target(&config, "HomeWiFi").map(ProfileName::as_str),
            Some("Home")
        );
        assert!(auto_switch_target(&config, "Other").is_none());
        config.bindings = vec![NetworkBinding {
            connection_id: "Stale".to_owned(),
            profile: "Gone".parse()?,
        }];
        assert!(auto_switch_target(&config, "Stale").is_none());
        Ok(())
    }

    #[test]
    fn connection_ids_are_trimmed_and_validated() {
        assert_eq!(
            parse_connection_id("  HomeWiFi  "),
            Ok("HomeWiFi".to_owned())
        );
        assert!(parse_connection_id("").is_err());
        assert!(parse_connection_id("   ").is_err());
        assert!(parse_connection_id("a\nb").is_err());
        assert!(parse_connection_id(&"x".repeat(CONNECTION_ID_MAX + 1)).is_err());
    }
}
