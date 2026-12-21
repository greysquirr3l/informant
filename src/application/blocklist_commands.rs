//! The blocklist use cases behind the IPC ports and the agent's refresh timer.
//!
//! One lock serialises metadata writes and daemon rule changes, so a refresh
//! driven by the timer cannot overwrite a toggle that is being persisted at the
//! same time. Each refresh is bounded by [`REFRESH_TIMEOUT`].

use std::future::Future;
use std::time::Duration;

use tokio::sync::Mutex;

use crate::application::ask_rule::Clock;
use crate::application::blocklist_manage::{
    BlocklistCatalog, BlocklistRepository, EditBlocklist, ListBlocklists, ManageError,
    NewBlocklist, RuleApplier,
};
use crate::application::blocklist_records::StoreError;
use crate::application::blocklist_refresh::{
    ListFetcher, RefreshBlocklist, RefreshError, RefreshOutcome, RefreshStore,
};
use crate::application::daemon_link::LinkError;
use crate::application::ipc::BlocklistsDto;
use crate::application::ipc_commands::{
    BlocklistAdmin, BlocklistCommands, BlocklistQuery, CommandError,
};
use crate::domain::blocklist::SubscriptionName;

/// Upper bound for one subscription refresh, including the download.
pub const REFRESH_TIMEOUT: Duration = Duration::from_secs(180);

/// Result of a scheduled refresh of one subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueRefreshResult {
    /// Which subscription.
    pub name: SubscriptionName,
    /// What happened.
    pub result: Result<RefreshOutcome, RefreshError>,
}

/// Refreshes every subscription due at a given time; implemented by
/// [`BlocklistController`] for the agent's scheduler adapter.
pub trait DueRefresh: Sync {
    /// Refresh every subscription due at `now` (unix seconds).
    fn refresh_due(&self, now: i64) -> impl Future<Output = Vec<DueRefreshResult>> + Send;
}

/// Serves refresh, list and edit requests to the IPC dispatcher and the
/// scheduler.
///
/// Clones of the store, fetcher and rule sender are cheap handles, so the
/// controller owns one copy of each handler.
#[derive(Debug)]
pub struct BlocklistController<
    S: RefreshStore + BlocklistRepository + BlocklistCatalog,
    F: ListFetcher,
    A: RuleApplier,
    K: Clock,
> {
    refresh: RefreshBlocklist<S, F>,
    edit: EditBlocklist<S, A>,
    list: ListBlocklists<S>,
    clock: K,
    lock: Mutex<()>,
}

impl<S, F, A, K> BlocklistController<S, F, A, K>
where
    S: RefreshStore + BlocklistRepository + BlocklistCatalog + Clone,
    F: ListFetcher,
    A: RuleApplier,
    K: Clock,
{
    /// Build the controller from the shared store, the fetcher, the daemon
    /// rule sender and the clock.
    pub fn new(store: S, fetcher: F, rules: A, clock: K) -> Self {
        Self {
            refresh: RefreshBlocklist::new(store.clone(), fetcher),
            edit: EditBlocklist::new(store.clone(), rules),
            list: ListBlocklists::new(store),
            clock,
            lock: Mutex::new(()),
        }
    }

    /// Refresh every subscription due at `now`. A store read failure is
    /// reported as an empty list plus a warning: the next tick tries again.
    async fn refresh_due_once(&self, now: i64) -> Result<Vec<DueRefreshResult>, StoreError> {
        let due = self.refresh.due(now)?;
        let mut out = Vec::with_capacity(due.len());
        for name in due {
            let _guard = self.lock.lock().await;
            let result = tokio::time::timeout(REFRESH_TIMEOUT, self.refresh.refresh(&name, now))
                .await
                .unwrap_or(Err(RefreshError::Timeout));
            out.push(DueRefreshResult { name, result });
        }
        Ok(out)
    }
}

impl<S, F, A, K> DueRefresh for BlocklistController<S, F, A, K>
where
    S: RefreshStore + BlocklistRepository + BlocklistCatalog + Clone,
    F: ListFetcher,
    A: RuleApplier,
    K: Clock,
{
    async fn refresh_due(&self, now: i64) -> Vec<DueRefreshResult> {
        self.refresh_due_once(now).await.unwrap_or_else(|error| {
            tracing::warn!(%error, "could not list due blocklists");
            Vec::new()
        })
    }
}

fn refresh_error(name: &SubscriptionName, error: RefreshError) -> CommandError {
    match error {
        RefreshError::NotFound(_) => CommandError::NotFound(name.to_string()),
        other => CommandError::Failed(other.to_string()),
    }
}

fn manage_error(error: ManageError) -> CommandError {
    match error {
        ManageError::NotFound(found) => CommandError::NotFound(found.to_string()),
        ManageError::NameTaken(found) => CommandError::Failed(format!(
            "a blocklist named {found} already exists with a different URL or kind"
        )),
        ManageError::Link(LinkError::Offline) => CommandError::Unavailable("daemon offline".into()),
        other => CommandError::Failed(other.to_string()),
    }
}

impl<S, F, A, K> BlocklistCommands for BlocklistController<S, F, A, K>
where
    S: RefreshStore + BlocklistRepository + BlocklistCatalog + Clone,
    F: ListFetcher,
    A: RuleApplier,
    K: Clock,
{
    async fn refresh(&self, name: SubscriptionName) -> Result<(), CommandError> {
        let _guard = self.lock.lock().await;
        let now = self.clock.now_secs();
        match tokio::time::timeout(REFRESH_TIMEOUT, self.refresh.refresh(&name, now)).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error)) => Err(refresh_error(&name, error)),
            Err(_) => Err(CommandError::Failed(RefreshError::Timeout.to_string())),
        }
    }
}

impl<S, F, A, K> BlocklistQuery for BlocklistController<S, F, A, K>
where
    S: RefreshStore + BlocklistRepository + BlocklistCatalog + Clone,
    F: ListFetcher,
    A: RuleApplier,
    K: Clock,
{
    fn blocklists(&self) -> impl Future<Output = Result<BlocklistsDto, CommandError>> + Send {
        std::future::ready(
            self.list
                .list()
                .map(|listing| BlocklistsDto::from(&listing))
                .map_err(|error| CommandError::Failed(error.to_string())),
        )
    }
}

impl<S, F, A, K> BlocklistAdmin for BlocklistController<S, F, A, K>
where
    S: RefreshStore + BlocklistRepository + BlocklistCatalog + Clone,
    F: ListFetcher,
    A: RuleApplier,
    K: Clock,
{
    async fn set_blocklist_enabled(
        &self,
        name: SubscriptionName,
        enabled: bool,
    ) -> Result<(), CommandError> {
        let _guard = self.lock.lock().await;
        let now = self.clock.now_secs();
        self.edit
            .set_enabled(&name, enabled, now)
            .await
            .map_err(manage_error)
    }

    async fn add_blocklist(&self, entry: NewBlocklist) -> Result<(), CommandError> {
        let _guard = self.lock.lock().await;
        self.edit.add(entry).map_err(manage_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::blocklist_records::{BlocklistRecord, Validators};
    use crate::application::blocklist_refresh::{
        FetchError, FetchOutcome, RefreshRead, RefreshWrite,
    };
    use crate::domain::blocklist::{BlocklistKind, BlocklistUrl, Refresh};
    use crate::domain::rule::Rule;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::{Arc, Mutex as StdMutex};

    type R = Result<(), Box<dyn std::error::Error>>;

    #[derive(Default, Clone)]
    struct Store(Arc<StdMutex<Vec<BlocklistRecord>>>);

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
            Ok(PathBuf::from(format!("/data/blocklists/{}", name.as_str())))
        }
    }

    impl BlocklistCatalog for Store {
        fn all(&self) -> Result<Vec<BlocklistRecord>, StoreError> {
            RefreshRead::all(self)
        }
    }

    impl BlocklistRepository for Store {
        fn get(&self, name: &SubscriptionName) -> Result<Option<BlocklistRecord>, StoreError> {
            RefreshRead::get(self, name)
        }
        fn put(&self, record: &BlocklistRecord) -> Result<(), StoreError> {
            RefreshWrite::put(self, record)
        }
        fn list_dir(&self, name: &SubscriptionName) -> Result<PathBuf, StoreError> {
            RefreshWrite::list_dir(self, name)
        }
    }

    struct Fetcher {
        outcome: Result<FetchOutcome, FetchError>,
    }

    impl ListFetcher for Fetcher {
        fn fetch(
            &self,
            _url: &BlocklistUrl,
            _kind: BlocklistKind,
            _validators: &Validators,
            _dir: &Path,
        ) -> impl Future<Output = Result<FetchOutcome, FetchError>> + Send {
            let outcome = self.outcome.clone();
            async move { outcome }
        }
    }

    #[derive(Default, Clone)]
    struct Rules(Arc<StdMutex<Vec<Rule>>>);

    impl RuleApplier for Rules {
        fn apply(&self, rule: Rule) -> impl Future<Output = Result<(), LinkError>> + Send {
            if let Ok(mut sent) = self.0.lock() {
                sent.push(rule);
            }
            std::future::ready(Ok(()))
        }
    }

    struct Time(Arc<AtomicI64>);

    impl Clock for Time {
        fn now_secs(&self) -> i64 {
            self.0.load(Ordering::Relaxed)
        }
    }

    fn entry() -> Result<NewBlocklist, Box<dyn std::error::Error>> {
        Ok(NewBlocklist {
            name: SubscriptionName::new("My List"),
            url: "https://example.com/list.txt".parse()?,
            kind: BlocklistKind::Hosts,
            refresh: Some(Refresh::Daily),
        })
    }

    type Controller = BlocklistController<Store, Fetcher, Rules, Time>;
    type SentRules = Arc<StdMutex<Vec<Rule>>>;

    fn controller() -> (Controller, SentRules) {
        let store = Store::default();
        let rules = Rules::default();
        let now = Arc::new(AtomicI64::new(1_000));
        let controller = BlocklistController::new(
            store,
            Fetcher {
                outcome: Ok(FetchOutcome::Fetched {
                    entry_count: 3,
                    validators: Validators::default(),
                }),
            },
            rules.clone(),
            Time(now),
        );
        (controller, rules.0)
    }

    #[tokio::test]
    async fn ipc_ports_list_add_toggle_and_refresh() -> R {
        let (controller, rules) = controller();
        controller.add_blocklist(entry()?).await?;
        let dto = controller.blocklists().await?;
        assert_eq!(dto.subscriptions.len(), 1);
        assert!(!dto.subscriptions.first().ok_or("missing")?.enabled);
        assert_eq!(dto.suggestions.len(), 3);

        let name = SubscriptionName::new("My List");
        controller.set_blocklist_enabled(name.clone(), true).await?;
        let dto = controller.blocklists().await?;
        assert!(dto.subscriptions.first().ok_or("missing")?.enabled);
        assert_eq!(rules.lock().map_err(|e| e.to_string())?.len(), 1);

        controller.refresh(name.clone()).await?;
        let dto = controller.blocklists().await?;
        let sub = dto.subscriptions.first().ok_or("missing")?;
        assert_eq!(sub.entry_count, 3);
        assert_eq!(sub.last_fetched, Some(1_000));
        Ok(())
    }

    #[tokio::test]
    async fn add_without_cadence_stores_the_default() -> R {
        let (controller, _) = controller();
        let mut item = entry()?;
        item.refresh = None;
        controller.add_blocklist(item).await?;
        let dto = controller.blocklists().await?;
        assert_eq!(dto.subscriptions.first().ok_or("missing")?.refresh, "daily");
        Ok(())
    }

    #[tokio::test]
    async fn unknown_names_map_to_not_found() -> R {
        let (controller, _) = controller();
        let name = SubscriptionName::new("Ghost");
        assert!(matches!(
            controller.refresh(name.clone()).await,
            Err(CommandError::NotFound(_))
        ));
        assert!(matches!(
            controller.set_blocklist_enabled(name, true).await,
            Err(CommandError::NotFound(_))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn refresh_due_touches_only_due_and_enabled_lists() -> R {
        let store = Store::default();
        let rules = Rules::default();
        let now = Arc::new(AtomicI64::new(0));
        let controller = BlocklistController::new(
            store.clone(),
            Fetcher {
                outcome: Ok(FetchOutcome::NotModified),
            },
            rules,
            Time(now.clone()),
        );
        controller.add_blocklist(entry()?).await?;
        controller
            .set_blocklist_enabled(SubscriptionName::new("My List"), true)
            .await?;
        now.store(1, Ordering::Relaxed);
        let refreshed = controller.refresh_due(1).await;
        assert_eq!(refreshed.len(), 1);
        let first = refreshed.first().ok_or("missing due refresh")?;
        assert_eq!(first.result, Ok(RefreshOutcome::NotModified));
        assert_eq!(refreshed_store_last(&store)?, Some(1));
        // Within the daily interval the list is no longer due.
        assert_eq!(controller.refresh_due(2).await, Vec::new());
        Ok(())
    }

    fn refreshed_store_last(store: &Store) -> Result<Option<i64>, StoreError> {
        Ok(RefreshRead::all(store)?
            .first()
            .and_then(|r| r.subscription.last_fetched))
    }
}
