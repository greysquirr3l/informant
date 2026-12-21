//! Use case: fetch one blocklist subscription (or every due one), replace its
//! normalised list atomically and update its metadata.
//!
//! A refresh that downloaded nothing new (304 Not Modified) still records the
//! check time so the scheduler does not retry it every tick, but leaves the
//! list files untouched. Rule changes are never part of a refresh: the daemon
//! reloads `lists.*` directories on its own (4 s poll), so re-sending
//! `CHANGE_RULE` on every refresh would be a daemon write for no change.

use std::future::Future;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::application::blocklist_records::{BlocklistRecord, StoreError, Validators};
use crate::domain::blocklist::{BlocklistKind, BlocklistUrl, SubscriptionName, due};

/// Outcome of one download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchOutcome {
    /// The server said the list has not changed (304).
    NotModified,
    /// A new list was written; `entry_count` entries were accepted.
    Fetched {
        /// Accepted entries in the new list.
        entry_count: u32,
        /// Validators to send on the next request.
        validators: Validators,
    },
}

/// Why a list could not be fetched or stored.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FetchError {
    /// The response body exceeded the configured cap.
    #[error("list is larger than {0} bytes")]
    Oversize(u64),
    /// The server answered with a status other than 200 or 304.
    #[error("server answered HTTP {0}")]
    Status(u16),
    /// The request failed (DNS, TLS, connection, timeout, bad headers).
    #[error("network: {0}")]
    Network(String),
    /// The response could not be written or parsed.
    #[error("could not store the list: {0}")]
    Io(String),
}

/// Reads subscriptions.
pub trait RefreshRead: Sync {
    /// One subscription, or `None` when it is not subscribed.
    ///
    /// # Errors
    /// Fails when the metadata cannot be read.
    fn get(&self, name: &SubscriptionName) -> Result<Option<BlocklistRecord>, StoreError>;
    /// Every subscription.
    ///
    /// # Errors
    /// Fails when the metadata cannot be read.
    fn all(&self) -> Result<Vec<BlocklistRecord>, StoreError>;
}

/// Writes subscriptions.
pub trait RefreshWrite: Sync {
    /// Insert or replace `record` by its name.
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

/// Storage seen by the refresh handler.
pub trait RefreshStore: RefreshRead + RefreshWrite {}

impl<T: RefreshRead + RefreshWrite> RefreshStore for T {}

/// Downloads a list and stores its normalised entries.
pub trait ListFetcher: Sync {
    /// Fetch `url` (conditional on `validators`), normalise entries of `kind`
    /// into `dir` atomically and report what happened.
    fn fetch(
        &self,
        url: &BlocklistUrl,
        kind: BlocklistKind,
        validators: &Validators,
        dir: &Path,
    ) -> impl Future<Output = Result<FetchOutcome, FetchError>> + Send;
}

/// What one refresh did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshOutcome {
    /// A new list was written with this many entries.
    Updated(u32),
    /// The server answered 304; list files were left as they were.
    NotModified,
    /// The subscription is disabled and was not fetched.
    Disabled,
}

/// Why a refresh failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RefreshError {
    /// No subscription has this name.
    #[error("blocklist {0} not found")]
    NotFound(SubscriptionName),
    /// The refresh did not finish in time.
    #[error("blocklist refresh timed out")]
    Timeout,
    /// The metadata store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The download or its storage failed.
    #[error(transparent)]
    Fetch(#[from] FetchError),
}

/// Refreshes blocklist subscriptions.
#[derive(Debug)]
pub struct RefreshBlocklist<S: RefreshStore, F: ListFetcher> {
    store: S,
    fetcher: F,
}

impl<S: RefreshStore, F: ListFetcher> RefreshBlocklist<S, F> {
    /// Wrap the store and fetcher.
    pub const fn new(store: S, fetcher: F) -> Self {
        Self { store, fetcher }
    }

    /// Names of subscriptions due at `now`, per [`due`].
    ///
    /// # Errors
    /// Fails when the subscriptions cannot be read.
    pub fn due(&self, now: i64) -> Result<Vec<SubscriptionName>, StoreError> {
        Ok(self
            .store
            .all()?
            .into_iter()
            .filter(|record| due(&record.subscription, now))
            .map(|record| record.subscription.name)
            .collect())
    }

    /// Refresh `name` at `now`. A disabled subscription is a no-op
    /// ([{`RefreshOutcome::Disabled`}]) and is never fetched.
    ///
    /// # Errors
    /// `NotFound` when the subscription is unknown; `Store` or `Fetch` when
    /// the metadata or the list could not be read or written. On `Fetch` the
    /// old list and metadata stay in place.
    pub async fn refresh(
        &self,
        name: &SubscriptionName,
        now: i64,
    ) -> Result<RefreshOutcome, RefreshError> {
        let mut record = self
            .store
            .get(name)?
            .ok_or_else(|| RefreshError::NotFound(name.clone()))?;
        if !record.subscription.enabled {
            return Ok(RefreshOutcome::Disabled);
        }
        let dir = self.store.list_dir(name)?;
        let outcome = self
            .fetcher
            .fetch(
                &record.subscription.url,
                record.subscription.kind,
                &record.validators,
                &dir,
            )
            .await?;
        match outcome {
            FetchOutcome::NotModified => {
                record.subscription.last_fetched = Some(now);
                self.store.put(&record)?;
                Ok(RefreshOutcome::NotModified)
            }
            FetchOutcome::Fetched {
                entry_count,
                validators,
            } => {
                record.subscription.last_fetched = Some(now);
                record.subscription.entry_count = entry_count;
                record.validators = validators;
                self.store.put(&record)?;
                Ok(RefreshOutcome::Updated(entry_count))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::blocklist::{BlocklistSubscription, Refresh};
    use std::sync::{Arc, Mutex};

    type R = Result<(), Box<dyn std::error::Error>>;

    fn record(
        enabled: bool,
        last: Option<i64>,
    ) -> Result<BlocklistRecord, Box<dyn std::error::Error>> {
        Ok(BlocklistRecord {
            subscription: BlocklistSubscription {
                name: SubscriptionName::new("My List"),
                url: "https://example.com/list.txt".parse()?,
                kind: BlocklistKind::Hosts,
                refresh: Refresh::Hourly,
                last_fetched: last,
                entry_count: 7,
                enabled,
            },
            validators: Validators {
                etag: Some("\"v1\"".into()),
                last_modified: None,
            },
        })
    }

    #[derive(Default, Clone)]
    struct Store(Arc<Mutex<Vec<BlocklistRecord>>>);

    impl RefreshRead for Store {
        fn get(&self, name: &SubscriptionName) -> Result<Option<BlocklistRecord>, StoreError> {
            Ok(self
                .0
                .lock()
                .map_err(|e| StoreError::Io(e.to_string()))?
                .iter()
                .find(|r| &r.subscription.name == name)
                .cloned())
        }
        fn all(&self) -> Result<Vec<BlocklistRecord>, StoreError> {
            self.0
                .lock()
                .map(|v| v.clone())
                .map_err(|e| StoreError::Io(e.to_string()))
        }
    }

    impl RefreshWrite for Store {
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
            Ok(PathBuf::from(format!("/data/{}", name.as_str())))
        }
    }

    #[derive(Clone)]
    struct Fetcher {
        outcome: Arc<Mutex<Result<FetchOutcome, FetchError>>>,
        calls: Arc<Mutex<usize>>,
    }

    impl ListFetcher for Fetcher {
        fn fetch(
            &self,
            _url: &BlocklistUrl,
            _kind: BlocklistKind,
            _validators: &Validators,
            dir: &Path,
        ) -> impl Future<Output = Result<FetchOutcome, FetchError>> + Send {
            assert_eq!(dir, Path::new("/data/My-List"));
            if let Ok(mut calls) = self.calls.lock() {
                *calls += 1;
            }
            let outcome = self.outcome.lock().map_or_else(
                |_| Err(FetchError::Io("poisoned".into())),
                |guard| match &*guard {
                    Ok(value) => Ok(value.clone()),
                    Err(error) => Err(error.clone()),
                },
            );
            async move { outcome }
        }
    }

    fn fetcher(outcome: Result<FetchOutcome, FetchError>) -> Fetcher {
        Fetcher {
            outcome: Arc::new(Mutex::new(outcome)),
            calls: Arc::new(Mutex::new(0)),
        }
    }

    #[tokio::test]
    async fn not_modified_updates_only_the_check_time() -> R {
        let store = Store::default();
        let initial = record(true, Some(100))?;
        RefreshWrite::put(&store, &initial)?;
        let fetch = fetcher(Ok(FetchOutcome::NotModified));
        let handler = RefreshBlocklist::new(store.clone(), fetch.clone());
        assert_eq!(
            handler.refresh(&initial.subscription.name, 500).await?,
            RefreshOutcome::NotModified
        );
        let stored = RefreshRead::get(&store, &initial.subscription.name)?.ok_or("missing")?;
        assert_eq!(stored.subscription.last_fetched, Some(500));
        assert_eq!(stored.subscription.entry_count, 7);
        assert_eq!(stored.validators, initial.validators);
        Ok(())
    }

    #[tokio::test]
    async fn fetched_list_replaces_count_and_validators() -> R {
        let store = Store::default();
        let initial = record(true, Some(100))?;
        RefreshWrite::put(&store, &initial)?;
        let next = Validators {
            etag: Some("\"v2\"".into()),
            last_modified: Some("Mon, 01 Jan 2024 00:00:00 GMT".into()),
        };
        let fetch = fetcher(Ok(FetchOutcome::Fetched {
            entry_count: 1234,
            validators: next.clone(),
        }));
        let handler = RefreshBlocklist::new(store.clone(), fetch.clone());
        assert_eq!(
            handler.refresh(&initial.subscription.name, 900).await?,
            RefreshOutcome::Updated(1234)
        );
        let stored = RefreshRead::get(&store, &initial.subscription.name)?.ok_or("missing")?;
        assert_eq!(stored.subscription.last_fetched, Some(900));
        assert_eq!(stored.subscription.entry_count, 1234);
        assert_eq!(stored.validators, next);
        Ok(())
    }

    #[tokio::test]
    async fn disabled_subscription_is_never_fetched() -> R {
        let store = Store::default();
        let initial = record(false, None)?;
        RefreshWrite::put(&store, &initial)?;
        let fetch = fetcher(Err(FetchError::Oversize(1)));
        let handler = RefreshBlocklist::new(store.clone(), fetch.clone());
        assert_eq!(
            handler.refresh(&initial.subscription.name, 900).await?,
            RefreshOutcome::Disabled
        );
        assert_eq!(fetch.calls.lock().map_err(|e| e.to_string())?.to_owned(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn failed_fetch_leaves_metadata_untouched() -> R {
        let store = Store::default();
        let initial = record(true, Some(100))?;
        RefreshWrite::put(&store, &initial)?;
        let fetch = fetcher(Err(FetchError::Status(500)));
        let handler = RefreshBlocklist::new(store.clone(), fetch.clone());
        assert_eq!(
            handler.refresh(&initial.subscription.name, 900).await,
            Err(RefreshError::Fetch(FetchError::Status(500)))
        );
        assert_eq!(
            RefreshRead::get(&store, &initial.subscription.name)?,
            Some(initial)
        );
        Ok(())
    }

    #[tokio::test]
    async fn unknown_name_is_not_found() -> R {
        let store = Store::default();
        let fetch = fetcher(Ok(FetchOutcome::NotModified));
        let handler = RefreshBlocklist::new(store.clone(), fetch.clone());
        let name = SubscriptionName::new("Missing");
        assert_eq!(
            handler.refresh(&name, 0).await,
            Err(RefreshError::NotFound(name.clone()))
        );
        assert_eq!(fetch.calls.lock().map_err(|e| e.to_string())?.to_owned(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn due_uses_the_domain_rule() -> R {
        let store = Store::default();
        let hourly = record(true, Some(1000))?;
        RefreshWrite::put(&store, &hourly)?;
        let mut disabled = hourly.clone();
        disabled.subscription.name = SubscriptionName::new("Off");
        disabled.subscription.enabled = false;
        RefreshWrite::put(&store, &disabled)?;
        let mut never = hourly;
        never.subscription.name = SubscriptionName::new("Fresh");
        never.subscription.last_fetched = None;
        RefreshWrite::put(&store, &never)?;
        let fetch = fetcher(Ok(FetchOutcome::NotModified));
        let handler = RefreshBlocklist::new(store, fetch);
        let due_names = |now| -> Result<Vec<String>, Box<dyn std::error::Error>> {
            Ok(handler
                .due(now)?
                .into_iter()
                .map(|n| n.as_str().to_owned())
                .collect())
        };
        assert_eq!(due_names(1000 + 3599)?, vec!["Fresh".to_owned()]);
        assert_eq!(
            due_names(1000 + 3600)?,
            vec!["My-List".to_owned(), "Fresh".to_owned()]
        );
        Ok(())
    }
}
