//! Use cases: list subscriptions (with the bundled suggestions), add one, and
//! enable or disable one through a single daemon `lists.*` deny rule.
//!
//! Enabling or disabling sends `CHANGE_RULE` with the rule's `enabled` flag
//! and stores the new state only after the daemon confirms it, so a daemon
//! refusal leaves the persisted state unchanged. Repeating a toggle that is
//! already in effect is a no-op that sends nothing.

use std::future::Future;
use std::path::PathBuf;

use thiserror::Error;

use crate::application::blocklist_records::{BlocklistRecord, StoreError, Validators};
use crate::application::daemon_link::LinkError;
use crate::application::settings::DEFAULT_BLOCKLIST_REFRESH;
use crate::domain::blocklist::{
    BlocklistKind, BlocklistSubscription, BlocklistUrl, Refresh, SubscriptionName, SuggestedList,
    blocklist_rule, suggested_defaults,
};
use crate::domain::rule::Rule;
use crate::domain::value::DomainError;

/// Reads every subscription, for the Blocklists screen.
pub trait BlocklistCatalog: Sync {
    /// Every stored subscription.
    ///
    /// # Errors
    /// Fails when the metadata cannot be read.
    fn all(&self) -> Result<Vec<BlocklistRecord>, StoreError>;
}

/// Looks up and stores subscriptions, and resolves their list directories.
pub trait BlocklistRepository: Sync {
    /// One subscription, or `None`.
    ///
    /// # Errors
    /// Fails when the metadata cannot be read.
    fn get(&self, name: &SubscriptionName) -> Result<Option<BlocklistRecord>, StoreError>;
    /// Insert or replace a record by name.
    ///
    /// # Errors
    /// Fails when the metadata cannot be written.
    fn put(&self, record: &BlocklistRecord) -> Result<(), StoreError>;
    /// Absolute directory the daemon reads for `name`, created if missing.
    ///
    /// # Errors
    /// Fails when the directory cannot be created.
    fn list_dir(&self, name: &SubscriptionName) -> Result<PathBuf, StoreError>;
}

/// Sends a rule change to the daemon and waits for its verdict.
pub trait RuleApplier: Sync {
    /// Add or replace `rule` (`CHANGE_RULE`).
    fn apply(&self, rule: Rule) -> impl Future<Output = Result<(), LinkError>> + Send;
}

/// A subscription to add, all values already parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBlocklist {
    /// Slug identifying the subscription.
    pub name: SubscriptionName,
    /// `https://` URL that passed the SSRF guard.
    pub url: BlocklistUrl,
    /// What the list contains.
    pub kind: BlocklistKind,
    /// Refresh cadence; `None` stores the built-in default.
    pub refresh: Option<Refresh>,
}

/// Subscriptions plus the suggestions offered to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    /// Stored subscriptions.
    pub subscriptions: Vec<BlocklistRecord>,
    /// Curated lists; never subscribed or enabled automatically.
    pub suggestions: Vec<SuggestedList>,
}

/// Why a blocklist command failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ManageError {
    /// No subscription has this name.
    #[error("blocklist {0} not found")]
    NotFound(SubscriptionName),
    /// The name is taken by a subscription with a different URL or kind.
    #[error("a blocklist named {0} already exists with a different URL or kind")]
    NameTaken(SubscriptionName),
    /// The list directory path is not valid UTF-8.
    #[error("blocklist directory is not valid UTF-8")]
    BadPath,
    /// The metadata store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The daemon did not take the rule change.
    #[error(transparent)]
    Link(#[from] LinkError),
    /// The rule could not be built from the subscription.
    #[error(transparent)]
    Domain(#[from] DomainError),
}

/// Lists subscriptions and suggestions.
#[derive(Debug)]
pub struct ListBlocklists<S: BlocklistCatalog> {
    store: S,
}

impl<S: BlocklistCatalog> ListBlocklists<S> {
    /// Wrap the store.
    pub const fn new(store: S) -> Self {
        Self { store }
    }

    /// Every stored subscription plus the bundled suggestions. Suggestions are
    /// always `enabled_by_default: false` and never written to the store here.
    ///
    /// # Errors
    /// Fails when the subscriptions cannot be read.
    pub fn list(&self) -> Result<Listing, StoreError> {
        Ok(Listing {
            subscriptions: self.store.all()?,
            suggestions: suggested_defaults(),
        })
    }
}

/// Adds subscriptions and toggles their rules.
#[derive(Debug)]
pub struct EditBlocklist<S: BlocklistRepository, A: RuleApplier> {
    store: S,
    rules: A,
}

impl<S: BlocklistRepository, A: RuleApplier> EditBlocklist<S, A> {
    /// Wrap the store and the daemon rule sender.
    pub const fn new(store: S, rules: A) -> Self {
        Self { store, rules }
    }

    /// Add a disabled subscription. Adding the same name with the same URL and
    /// kind again is a no-op; a different URL or kind under the same name is
    /// refused. Nothing is sent to the daemon until the subscription is enabled.
    ///
    /// # Errors
    /// Fails with the store's error or `NameTaken`.
    pub fn add(&self, entry: NewBlocklist) -> Result<(), ManageError> {
        if let Some(existing) = self.store.get(&entry.name)? {
            let same =
                existing.subscription.url == entry.url && existing.subscription.kind == entry.kind;
            return if same {
                Ok(())
            } else {
                Err(ManageError::NameTaken(entry.name))
            };
        }
        let record = BlocklistRecord {
            subscription: BlocklistSubscription {
                name: entry.name,
                url: entry.url,
                kind: entry.kind,
                refresh: entry.refresh.unwrap_or(DEFAULT_BLOCKLIST_REFRESH),
                last_fetched: None,
                entry_count: 0,
                enabled: false,
            },
            validators: Validators::default(),
        };
        self.store.put(&record)?;
        Ok(())
    }

    /// Enable or disable `name` at `now` (unix seconds), pushing the single
    /// deny rule to the daemon. Setting the state the subscription already has
    /// is a no-op that sends nothing.
    ///
    /// # Errors
    /// `NotFound` when the name is unknown; `Link` when the daemon is offline
    /// or refuses (the stored state stays unchanged); `Store` or `Domain` when
    /// the directory cannot be resolved or the rule cannot be built.
    pub async fn set_enabled(
        &self,
        name: &SubscriptionName,
        enabled: bool,
        now: i64,
    ) -> Result<(), ManageError> {
        let mut record = self
            .store
            .get(name)?
            .ok_or_else(|| ManageError::NotFound(name.clone()))?;
        if record.subscription.enabled == enabled {
            return Ok(());
        }
        let dir = self.store.list_dir(name)?;
        let dir_text = dir.to_str().ok_or(ManageError::BadPath)?;
        record.subscription.enabled = enabled;
        let rule = blocklist_rule(&record.subscription, dir_text, now)?;
        self.rules.apply(rule).await?;
        self.store.put(&record)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::blocklist::suggested_defaults;
    use std::future::Future;
    use std::sync::{Arc, Mutex};

    type R = Result<(), Box<dyn std::error::Error>>;

    #[derive(Default, Clone)]
    struct Store(Arc<Mutex<Vec<BlocklistRecord>>>);

    impl BlocklistCatalog for Store {
        fn all(&self) -> Result<Vec<BlocklistRecord>, StoreError> {
            self.0
                .lock()
                .map(|v| v.clone())
                .map_err(|e| StoreError::Io(e.to_string()))
        }
    }

    impl BlocklistRepository for Store {
        fn get(&self, name: &SubscriptionName) -> Result<Option<BlocklistRecord>, StoreError> {
            Ok(self
                .0
                .lock()
                .map_err(|e| StoreError::Io(e.to_string()))?
                .iter()
                .find(|r| &r.subscription.name == name)
                .cloned())
        }
        fn put(&self, record: &BlocklistRecord) -> Result<(), StoreError> {
            let mut all = self.0.lock().map_err(|e| StoreError::Io(e.to_string()))?;
            match all
                .iter_mut()
                .find(|r| r.subscription.name == record.subscription.name)
            {
                Some(slot) => *slot = record.clone(),
                None => all.push(record.clone()),
            }
            drop(all);
            Ok(())
        }
        fn list_dir(&self, name: &SubscriptionName) -> Result<PathBuf, StoreError> {
            Ok(PathBuf::from(format!("/data/blocklists/{}", name.as_str())))
        }
    }

    #[derive(Default, Clone)]
    struct Rules {
        sent: Arc<Mutex<Vec<Rule>>>,
        fail: Arc<Mutex<Option<LinkError>>>,
    }

    impl RuleApplier for Rules {
        fn apply(&self, rule: Rule) -> impl Future<Output = Result<(), LinkError>> + Send {
            if let Ok(mut sent) = self.sent.lock() {
                sent.push(rule);
            }
            let failure = self.fail.lock().ok().and_then(|mut f| f.take());
            std::future::ready(failure.map_or(Ok(()), Err))
        }
    }

    fn new_list() -> Result<NewBlocklist, Box<dyn std::error::Error>> {
        Ok(NewBlocklist {
            name: SubscriptionName::new("My List"),
            url: "https://example.com/list.txt".parse()?,
            kind: BlocklistKind::Hosts,
            refresh: Some(Refresh::Daily),
        })
    }

    #[test]
    fn suggestions_are_offered_and_never_stored() -> R {
        let store = Store::default();
        let listing = ListBlocklists::new(store).list()?;
        assert_eq!(listing.subscriptions, Vec::new());
        assert_eq!(listing.suggestions, suggested_defaults());
        assert!(listing.suggestions.iter().all(|s| !s.enabled_by_default));
        Ok(())
    }

    #[test]
    fn add_is_idempotent_and_refuses_a_conflicting_url() -> R {
        let store = Store::default();
        let rules = Rules::default();
        let edit = EditBlocklist::new(store.clone(), rules.clone());
        let entry = new_list()?;
        edit.add(entry.clone())?;
        edit.add(entry.clone())?;
        assert_eq!(store.all()?.len(), 1);
        let stored = store.all()?;
        assert!(stored.first().is_some_and(|r| !r.subscription.enabled));
        assert!(rules.sent.lock().map_err(|e| e.to_string())?.is_empty());

        let mut other = entry;
        other.url = "https://example.com/other.txt".parse()?;
        assert_eq!(
            edit.add(other),
            Err(ManageError::NameTaken(SubscriptionName::new("My List")))
        );
        Ok(())
    }

    #[tokio::test]
    async fn enabling_sends_one_deny_rule_and_is_idempotent() -> R {
        let store = Store::default();
        let rules = Rules::default();
        let edit = EditBlocklist::new(store.clone(), rules.clone());
        let entry = new_list()?;
        let name = entry.name.clone();
        edit.add(entry)?;
        edit.set_enabled(&name, true, 100).await?;
        edit.set_enabled(&name, true, 200).await?;
        let sent = rules.sent.lock().map_err(|e| e.to_string())?.clone();
        assert_eq!(sent.len(), 1);
        let rule = sent.first().ok_or("no rule")?;
        assert!(rule.enabled);
        assert_eq!(rule.duration, crate::domain::value::RuleDuration::Always);
        assert_eq!(rule.verdict, crate::domain::value::Verdict::Deny);
        assert_eq!(rule.operator.data(), "/data/blocklists/My-List");
        assert_eq!(
            rule.operator.operand(),
            &crate::domain::rule::Operand::ListsDomains
        );
        assert_eq!(rule.name.as_str(), "informant-blocklist-My-List");

        edit.set_enabled(&name, false, 300).await?;
        let sent = rules.sent.lock().map_err(|e| e.to_string())?.clone();
        assert_eq!(sent.len(), 2);
        assert!(sent.get(1).is_some_and(|r| !r.enabled));
        assert!(!store.get(&name)?.ok_or("missing")?.subscription.enabled);
        Ok(())
    }

    #[test]
    fn missing_cadence_stores_the_built_in_default() -> R {
        let store = Store::default();
        let rules = Rules::default();
        let edit = EditBlocklist::new(store.clone(), rules);
        let mut entry = new_list()?;
        entry.refresh = None;
        edit.add(entry)?;
        let stored = store.all()?;
        assert!(
            stored
                .first()
                .is_some_and(|r| r.subscription.refresh == Refresh::Daily)
        );
        Ok(())
    }

    #[tokio::test]
    async fn daemon_refusal_leaves_the_state_unchanged() -> R {
        let store = Store::default();
        let rules = Rules::default();
        let edit = EditBlocklist::new(store.clone(), rules.clone());
        let entry = new_list()?;
        let name = entry.name.clone();
        edit.add(entry)?;
        *rules.fail.lock().map_err(|e| e.to_string())? = Some(LinkError::Offline);
        assert_eq!(
            edit.set_enabled(&name, true, 1).await,
            Err(ManageError::Link(LinkError::Offline))
        );
        assert!(!store.get(&name)?.ok_or("missing")?.subscription.enabled);
        Ok(())
    }

    #[tokio::test]
    async fn unknown_subscription_is_not_found() -> R {
        let store = Store::default();
        let rules = Rules::default();
        let edit = EditBlocklist::new(store.clone(), rules.clone());
        let name = SubscriptionName::new("Ghost");
        assert_eq!(
            edit.set_enabled(&name, true, 1).await,
            Err(ManageError::NotFound(name))
        );
        assert!(rules.sent.lock().map_err(|e| e.to_string())?.is_empty());
        Ok(())
    }
}
