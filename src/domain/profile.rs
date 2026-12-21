//! Profiles: named sets of Informant-managed rules to keep enabled.
//!
//! `OpenSnitch` has no native profiles. A [`Profile`] lists the managed rules
//! that must be *enabled*; every other managed rule is disabled. Switching is
//! expressed as a minimal list of [`RuleChange`]s. Pure domain code: no traits,
//! no I/O.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use thiserror::Error;

use super::value::RuleName;

/// Maximum profile name length in characters.
pub const PROFILE_NAME_MAX: usize = 48;

/// Errors from profile operations.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProfileError {
    /// The name is empty, too long, or contains control characters.
    #[error("invalid profile name: {0}")]
    InvalidName(&'static str),
    /// A profile with this name already exists.
    #[error("profile {0:?} already exists")]
    Duplicate(String),
    /// No profile has this name.
    #[error("profile {0:?} not found")]
    NotFound(String),
}

/// A validated profile name: trimmed, 1..=48 characters, no control characters.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProfileName(Box<str>);

impl ProfileName {
    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for ProfileName {
    type Err = ProfileError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let t = s.trim();
        if t.is_empty() {
            return Err(ProfileError::InvalidName("empty"));
        }
        if t.chars().count() > PROFILE_NAME_MAX {
            return Err(ProfileError::InvalidName("longer than 48 characters"));
        }
        if t.chars().any(char::is_control) {
            return Err(ProfileError::InvalidName("contains control characters"));
        }
        Ok(Self(t.into()))
    }
}

impl TryFrom<&str> for ProfileName {
    type Error = ProfileError;

    fn try_from(s: &str) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl fmt::Display for ProfileName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A profile: the managed rules that should be enabled under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// Profile name.
    pub name: ProfileName,
    /// Managed rules that are enabled; all other managed rules are disabled.
    pub enabled_rules: BTreeSet<RuleName>,
}

/// One enable/disable step needed to reach a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleChange {
    /// Rule to change.
    pub rule: RuleName,
    /// Desired state.
    pub enable: bool,
}

/// Minimal changes to bring `managed` (rule, currently enabled) to `target`.
///
/// Only rules whose state differs are listed, sorted by name. Rules absent
/// from `managed` are never touched. Applying the result makes a second call
/// return an empty list.
#[must_use]
pub fn diff(managed: &[(RuleName, bool)], target: &Profile) -> Vec<RuleChange> {
    let current: BTreeMap<&RuleName, bool> = managed.iter().map(|(n, e)| (n, *e)).collect();
    current
        .into_iter()
        .filter_map(|(rule, enabled)| {
            let want = target.enabled_rules.contains(rule);
            (want != enabled).then(|| RuleChange {
                rule: rule.clone(),
                enable: want,
            })
        })
        .collect()
}

/// The collection of profiles and which one is active.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Profiles {
    /// All profiles, in insertion order.
    pub items: Vec<Profile>,
    /// The currently active profile, if any.
    pub active: Option<ProfileName>,
}

impl Profiles {
    /// Look a profile up by name.
    #[must_use]
    pub fn get(&self, name: &ProfileName) -> Option<&Profile> {
        self.items.iter().find(|p| &p.name == name)
    }

    /// Add a profile.
    ///
    /// # Errors
    /// [`ProfileError::Duplicate`] when the name is taken.
    pub fn add(&mut self, profile: Profile) -> Result<(), ProfileError> {
        if self.get(&profile.name).is_some() {
            return Err(ProfileError::Duplicate(profile.name.to_string()));
        }
        self.items.push(profile);
        Ok(())
    }

    /// Rename a profile; the active marker follows the rename.
    ///
    /// # Errors
    /// [`ProfileError::NotFound`] or [`ProfileError::Duplicate`] (a no-op
    /// rename to the same name succeeds).
    pub fn rename(&mut self, from: &ProfileName, to: ProfileName) -> Result<(), ProfileError> {
        if from != &to && self.get(&to).is_some() {
            return Err(ProfileError::Duplicate(to.to_string()));
        }
        let profile = self
            .items
            .iter_mut()
            .find(|p| &p.name == from)
            .ok_or_else(|| ProfileError::NotFound(from.to_string()))?;
        profile.name = to.clone();
        if self.active.as_ref() == Some(from) {
            self.active = Some(to);
        }
        Ok(())
    }

    /// Remove a profile; removing the active one clears `active`.
    ///
    /// # Errors
    /// [`ProfileError::NotFound`].
    pub fn remove(&mut self, name: &ProfileName) -> Result<Profile, ProfileError> {
        let idx = self
            .items
            .iter()
            .position(|p| &p.name == name)
            .ok_or_else(|| ProfileError::NotFound(name.to_string()))?;
        if self.active.as_ref() == Some(name) {
            self.active = None;
        }
        Ok(self.items.remove(idx))
    }

    /// Make `name` active and return the changes needed given the managed
    /// rules' current state.
    ///
    /// # Errors
    /// [`ProfileError::NotFound`]; `active` is unchanged then.
    pub fn switch(
        &mut self,
        name: &ProfileName,
        managed: &[(RuleName, bool)],
    ) -> Result<Vec<RuleChange>, ProfileError> {
        let changes = diff(
            managed,
            self.get(name)
                .ok_or_else(|| ProfileError::NotFound(name.to_string()))?,
        );
        self.active = Some(name.clone());
        Ok(changes)
    }
}

/// Opt-in association of a network connection (`NetworkManager` connection id,
/// e.g. a Wi-Fi SSID) with a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkBinding {
    /// Connection identifier as reported by the network stack.
    pub connection_id: String,
    /// Profile to activate on that network.
    pub profile: ProfileName,
}

/// The profile bound to `connection_id`, if any (first match wins).
#[must_use]
pub fn profile_for_network<'a>(
    bindings: &'a [NetworkBinding],
    connection_id: &str,
) -> Option<&'a ProfileName> {
    bindings
        .iter()
        .find(|b| b.connection_id == connection_id)
        .map(|b| &b.profile)
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn rn(s: &str) -> Result<RuleName, Box<dyn std::error::Error>> {
        Ok(s.parse()?)
    }

    fn profile(name: &str, rules: &[&str]) -> Result<Profile, Box<dyn std::error::Error>> {
        let mut enabled_rules = BTreeSet::new();
        for r in rules {
            enabled_rules.insert(rn(r)?);
        }
        Ok(Profile {
            name: name.parse()?,
            enabled_rules,
        })
    }

    fn apply(managed: &mut [(RuleName, bool)], changes: &[RuleChange]) {
        for c in changes {
            for (n, e) in managed.iter_mut() {
                if *n == c.rule {
                    *e = c.enable;
                }
            }
        }
    }

    #[test]
    fn name_validation() -> R {
        assert_eq!("  Work  ".parse::<ProfileName>()?.as_str(), "Work");
        assert!("".parse::<ProfileName>().is_err());
        assert!("   ".parse::<ProfileName>().is_err());
        assert!("a\nb".parse::<ProfileName>().is_err());
        assert!("x".repeat(48).parse::<ProfileName>().is_ok());
        assert!("x".repeat(49).parse::<ProfileName>().is_err());
        Ok(())
    }

    #[test]
    fn diff_is_minimal_sorted_and_idempotent() -> R {
        let mut managed = vec![
            (rn("c")?, true),
            (rn("a")?, false),
            (rn("b")?, true),
            (rn("d")?, false),
        ];
        let target = profile("p", &["a", "b"])?;
        let changes = diff(&managed, &target);
        assert_eq!(
            changes,
            vec![
                RuleChange {
                    rule: rn("a")?,
                    enable: true
                },
                RuleChange {
                    rule: rn("c")?,
                    enable: false
                },
            ]
        );
        apply(&mut managed, &changes);
        assert_eq!(diff(&managed, &target), Vec::new());
        Ok(())
    }

    #[test]
    fn unmanaged_rules_untouched() -> R {
        let managed = vec![(rn("a")?, false)];
        let target = profile("p", &["a", "unmanaged"])?;
        let changes = diff(&managed, &target);
        assert_eq!(changes.len(), 1);
        assert!(changes.iter().all(|c| c.rule.as_str() == "a"));
        Ok(())
    }

    #[test]
    fn add_rename_remove_switch() -> R {
        let mut ps = Profiles::default();
        ps.add(profile("Home", &["a"])?)?;
        ps.add(profile("Work", &["b"])?)?;
        assert!(matches!(
            ps.add(profile("Home", &[])?),
            Err(ProfileError::Duplicate(_))
        ));

        let home: ProfileName = "Home".parse()?;
        let work: ProfileName = "Work".parse()?;
        let mut managed = vec![(rn("a")?, false), (rn("b")?, true)];

        let first = ps.switch(&home, &managed)?;
        assert_eq!(first.len(), 2);
        assert_eq!(ps.active.as_ref(), Some(&home));
        apply(&mut managed, &first);
        assert_eq!(ps.switch(&home, &managed)?, Vec::new());

        let office: ProfileName = "Office".parse()?;
        assert!(matches!(
            ps.rename(&home, work),
            Err(ProfileError::Duplicate(_))
        ));
        ps.rename(&home, office.clone())?;
        assert_eq!(ps.active.as_ref(), Some(&office));
        assert!(matches!(
            ps.rename(&home, "Other".parse()?),
            Err(ProfileError::NotFound(_))
        ));

        assert!(matches!(
            ps.switch(&home, &managed),
            Err(ProfileError::NotFound(_))
        ));
        assert_eq!(ps.active.as_ref(), Some(&office));

        ps.remove(&office)?;
        assert!(ps.active.is_none());
        assert_eq!(ps.items.len(), 1);
        assert!(ps.remove(&office).is_err());
        Ok(())
    }

    #[test]
    fn network_binding_lookup() -> R {
        let bindings = vec![
            NetworkBinding {
                connection_id: "Cafe".into(),
                profile: "Public".parse()?,
            },
            NetworkBinding {
                connection_id: "Home".into(),
                profile: "Home".parse()?,
            },
        ];
        assert_eq!(
            profile_for_network(&bindings, "Home").map(ProfileName::as_str),
            Some("Home")
        );
        assert!(profile_for_network(&bindings, "Other").is_none());
        Ok(())
    }
}
