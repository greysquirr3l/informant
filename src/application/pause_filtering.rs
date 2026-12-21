//! Use case: stop filtering for a while, and always turn it back on.
//!
//! The handler spawns nothing. `pause` sends `DISABLE_INTERCEPTION` and
//! persists the resume time before returning; the agent owns one timer task
//! that calls [`PauseFiltering::resume_if_due`] at that time (and
//! [`PauseFiltering::on_startup`] when it boots). The persisted time is only
//! cleared after the daemon confirmed `ENABLE_INTERCEPTION`, so a failed
//! enable is retried by the next call.

use std::num::NonZeroU32;

use thiserror::Error;
use tokio::sync::Mutex;

use crate::application::ask_rule::Clock;
use crate::application::daemon_link::{ConfigAction, DaemonLink, LinkError};
use crate::application::ipc_commands::{CommandError, ModeCommands};
use crate::application::set_mode::{ConfigError, ModeSetting, ModeStore, SetMode};
use crate::domain::prompt::Mode;

/// Longest allowed pause: one day.
pub const MAX_PAUSE_MINUTES: u32 = 1440;

/// When a pause ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resume {
    /// Unix seconds at which filtering comes back.
    pub resume_at: i64,
    /// The requested length.
    pub minutes: u32,
}

/// What `on_startup` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Startup {
    /// No pause is recorded.
    NotPaused,
    /// A pause had run out; filtering was re-enabled.
    Resumed,
    /// A pause is still running; the agent should schedule a resume.
    Waiting {
        /// Unix seconds at which to resume.
        resume_at: i64,
        /// Seconds left from now.
        remaining_secs: i64,
    },
}

/// Why a pause or resume failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PauseError {
    /// The length is outside 1..=1440 minutes.
    #[error("pause must be 1 to {MAX_PAUSE_MINUTES} minutes, got {0}")]
    InvalidMinutes(u32),
    /// The daemon did not take the action.
    #[error(transparent)]
    Link(#[from] LinkError),
    /// The resume time could not be stored.
    #[error(transparent)]
    Config(#[from] ConfigError),
}

/// Handler for pause and resume.
#[derive(Debug)]
pub struct PauseFiltering<L: DaemonLink, S: ModeStore, K: Clock> {
    link: L,
    store: S,
    clock: K,
}

impl<L: DaemonLink, S: ModeStore, K: Clock> PauseFiltering<L, S, K> {
    /// Build the handler.
    pub const fn new(link: L, store: S, clock: K) -> Self {
        Self { link, store, clock }
    }

    /// Pause filtering for `minutes`. Pausing again replaces the end time.
    ///
    /// # Errors
    /// `InvalidMinutes` outside 1..=1440; `Link` when the daemon is offline or
    /// refuses (nothing is persisted then); `Config` when the end time cannot
    /// be stored, in which case filtering is re-enabled on a best-effort basis
    /// so a pause is never left without an end.
    pub async fn pause(&self, minutes: u32) -> Result<Resume, PauseError> {
        if !(1..=MAX_PAUSE_MINUTES).contains(&minutes) {
            return Err(PauseError::InvalidMinutes(minutes));
        }
        self.link.send(ConfigAction::DisableInterception).await?;
        let resume_at = self
            .clock
            .now_secs()
            .saturating_add(i64::from(minutes).saturating_mul(60));
        let persisted = self.store.load().and_then(|mut config| {
            config.resume_filtering_at = Some(resume_at);
            self.store.save(&config)
        });
        if let Err(e) = persisted {
            let _ = self.link.send(ConfigAction::EnableInterception).await;
            return Err(e.into());
        }
        Ok(Resume { resume_at, minutes })
    }

    /// The persisted resume time, if a pause is recorded.
    ///
    /// # Errors
    /// Fails when the settings cannot be read.
    pub fn pending(&self) -> Result<Option<i64>, PauseError> {
        Ok(self.store.load()?.resume_filtering_at)
    }

    /// Whether a recorded pause has run out.
    ///
    /// # Errors
    /// Fails when the settings cannot be read.
    pub fn resume_due(&self) -> Result<bool, PauseError> {
        Ok(self
            .pending()?
            .is_some_and(|at| self.clock.now_secs() >= at))
    }

    /// Re-enable filtering if the recorded pause has run out. Returns whether
    /// it did. A failed enable keeps the recorded time, so the next call retries.
    ///
    /// # Errors
    /// Fails with the daemon's or the store's error.
    pub async fn resume_if_due(&self) -> Result<bool, PauseError> {
        if !self.resume_due()? {
            return Ok(false);
        }
        self.resume_now().await?;
        Ok(true)
    }

    /// Re-enable filtering now and clear the recorded time. Safe when nothing
    /// is paused.
    ///
    /// # Errors
    /// Fails with the daemon's or the store's error; the recorded time stays
    /// when the daemon did not confirm.
    pub async fn resume_now(&self) -> Result<(), PauseError> {
        self.link.send(ConfigAction::EnableInterception).await?;
        let mut config = self.store.load()?;
        if config.resume_filtering_at.is_some() {
            config.resume_filtering_at = None;
            self.store.save(&config)?;
        }
        Ok(())
    }

    /// Settle a pause left over from a previous run.
    ///
    /// # Errors
    /// Fails when an overdue pause cannot be ended; the time stays recorded.
    pub async fn on_startup(&self) -> Result<Startup, PauseError> {
        let Some(resume_at) = self.pending()? else {
            return Ok(Startup::NotPaused);
        };
        let now = self.clock.now_secs();
        if now >= resume_at {
            self.resume_now().await?;
            return Ok(Startup::Resumed);
        }
        Ok(Startup::Waiting {
            resume_at,
            remaining_secs: resume_at.saturating_sub(now),
        })
    }
}

/// Implements the IPC [`ModeCommands`] port: mode switches and pauses, with
/// settings changes serialised so the two never overwrite each other.
#[derive(Debug)]
pub struct ModeController<L: DaemonLink, S: ModeStore, K: Clock> {
    set_mode: SetMode<S>,
    pause: PauseFiltering<L, S, K>,
    settings_lock: Mutex<()>,
}

impl<L: DaemonLink, S: ModeStore, K: Clock> ModeController<L, S, K> {
    /// Combine the two handlers; both must share the same store file.
    pub const fn new(set_mode: SetMode<S>, pause: PauseFiltering<L, S, K>) -> Self {
        Self {
            set_mode,
            pause,
            settings_lock: Mutex::const_new(()),
        }
    }

    /// The pause handler, for the agent's resume timer.
    pub const fn pause_handler(&self) -> &PauseFiltering<L, S, K> {
        &self.pause
    }

    /// The lock that serialises writes to the settings file, shared with the
    /// settings update handler.
    pub const fn settings_lock(&self) -> &Mutex<()> {
        &self.settings_lock
    }
}

fn failed(e: impl std::fmt::Display) -> CommandError {
    CommandError::Failed(e.to_string())
}

impl<L: DaemonLink, S: ModeStore, K: Clock> ModeCommands for ModeController<L, S, K> {
    async fn set_mode(&self, mode: Mode) -> Result<(), CommandError> {
        let _guard = self.settings_lock.lock().await;
        self.set_mode
            .handle(ModeSetting::from(mode))
            .map(|_| ())
            .map_err(failed)
    }

    async fn pause_filtering(&self, minutes: NonZeroU32) -> Result<(), CommandError> {
        let _guard = self.settings_lock.lock().await;
        self.pause
            .pause(minutes.get())
            .await
            .map(|_| ())
            .map_err(|e| match e {
                PauseError::Link(LinkError::Offline) => {
                    CommandError::Unavailable("daemon offline".into())
                }
                other => failed(other),
            })
    }

    async fn resume_filtering(&self) -> Result<(), CommandError> {
        let _guard = self.settings_lock.lock().await;
        self.pause.resume_now().await.map_err(|e| match e {
            PauseError::Link(LinkError::Offline) => {
                CommandError::Unavailable("daemon offline".into())
            }
            other => failed(other),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::daemon_link::Reply;
    use crate::application::set_mode::{AppConfig, ModeCell};
    use std::collections::VecDeque;
    use std::future::Future;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::{Arc, Mutex as StdMutex};

    type R = Result<(), Box<dyn std::error::Error>>;

    #[derive(Default)]
    struct Link {
        sent: StdMutex<Vec<ConfigAction>>,
        replies: StdMutex<VecDeque<Result<Reply, LinkError>>>,
    }

    impl Link {
        fn script(&self, r: Result<Reply, LinkError>) -> R {
            self.replies.lock().map_err(|e| e.to_string())?.push_back(r);
            Ok(())
        }
        fn sent(&self) -> Result<Vec<ConfigAction>, Box<dyn std::error::Error>> {
            Ok(self.sent.lock().map_err(|e| e.to_string())?.clone())
        }
    }

    impl DaemonLink for Arc<Link> {
        fn send(
            &self,
            action: ConfigAction,
        ) -> impl Future<Output = Result<Reply, LinkError>> + Send {
            if let Ok(mut sent) = self.sent.lock() {
                sent.push(action);
            }
            let reply = self
                .replies
                .lock()
                .ok()
                .and_then(|mut q| q.pop_front())
                .unwrap_or_else(|| Ok(Reply::default()));
            std::future::ready(reply)
        }
    }

    #[derive(Default)]
    struct Store(StdMutex<AppConfig>);
    impl ModeStore for Arc<Store> {
        fn load(&self) -> Result<AppConfig, ConfigError> {
            self.0
                .lock()
                .map(|c| *c)
                .map_err(|e| ConfigError::Io(e.to_string()))
        }
        fn save(&self, config: &AppConfig) -> Result<(), ConfigError> {
            *self.0.lock().map_err(|e| ConfigError::Io(e.to_string()))? = *config;
            Ok(())
        }
    }

    #[derive(Default)]
    struct Time(Arc<AtomicI64>);
    impl Clock for Time {
        fn now_secs(&self) -> i64 {
            self.0.load(Ordering::Relaxed)
        }
    }

    struct Fixture {
        link: Arc<Link>,
        store: Arc<Store>,
        now: Arc<AtomicI64>,
        handler: PauseFiltering<Arc<Link>, Arc<Store>, Time>,
    }

    fn fixture(start: i64) -> Fixture {
        let link = Arc::new(Link::default());
        let store = Arc::new(Store::default());
        let now = Arc::new(AtomicI64::new(start));
        let handler = PauseFiltering::new(link.clone(), store.clone(), Time(now.clone()));
        Fixture {
            link,
            store,
            now,
            handler,
        }
    }

    fn persisted(f: &Fixture) -> Result<Option<i64>, ConfigError> {
        Ok(f.store.load()?.resume_filtering_at)
    }

    #[tokio::test]
    async fn pause_sends_disable_once_and_persists_the_resume_time() -> R {
        let f = fixture(1000);
        let r = f.handler.pause(5).await?;
        assert_eq!(
            r,
            Resume {
                resume_at: 1300,
                minutes: 5
            }
        );
        assert_eq!(f.link.sent()?, vec![ConfigAction::DisableInterception]);
        assert_eq!(persisted(&f)?, Some(1300));
        Ok(())
    }

    #[tokio::test]
    async fn pause_while_offline_persists_nothing() -> R {
        let f = fixture(1000);
        f.link.script(Err(LinkError::Offline))?;
        assert_eq!(
            f.handler.pause(5).await,
            Err(PauseError::Link(LinkError::Offline))
        );
        assert_eq!(persisted(&f)?, None);
        Ok(())
    }

    #[tokio::test]
    async fn minutes_out_of_range_are_rejected_without_contacting_the_daemon() -> R {
        let f = fixture(0);
        for m in [0, 1441] {
            assert_eq!(f.handler.pause(m).await, Err(PauseError::InvalidMinutes(m)));
        }
        assert_eq!(f.link.sent()?.len(), 0);
        assert!(f.handler.pause(1440).await.is_ok());
        assert!(f.handler.pause(1).await.is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn resume_if_due_waits_then_enables_and_clears() -> R {
        let f = fixture(1000);
        f.handler.pause(1).await?;
        f.now.store(1059, Ordering::Relaxed);
        assert!(!f.handler.resume_if_due().await?);
        assert_eq!(f.link.sent()?.len(), 1);
        f.now.store(1060, Ordering::Relaxed);
        assert!(f.handler.resume_if_due().await?);
        assert_eq!(
            f.link.sent()?,
            vec![
                ConfigAction::DisableInterception,
                ConfigAction::EnableInterception
            ]
        );
        assert_eq!(persisted(&f)?, None);
        assert!(!f.handler.resume_if_due().await?);
        Ok(())
    }

    #[tokio::test]
    async fn failed_enable_keeps_the_time_and_is_retried() -> R {
        let f = fixture(1000);
        f.handler.pause(1).await?;
        f.now.store(2000, Ordering::Relaxed);
        f.link.script(Err(LinkError::Timeout))?;
        assert_eq!(
            f.handler.resume_if_due().await,
            Err(PauseError::Link(LinkError::Timeout))
        );
        assert_eq!(persisted(&f)?, Some(1060));
        assert!(f.handler.resume_if_due().await?);
        assert_eq!(persisted(&f)?, None);
        Ok(())
    }

    #[tokio::test]
    async fn startup_resumes_an_overdue_pause_immediately() -> R {
        let f = fixture(1000);
        f.handler.pause(1).await?;
        f.now.store(5000, Ordering::Relaxed);
        assert_eq!(f.handler.on_startup().await?, Startup::Resumed);
        assert_eq!(persisted(&f)?, None);
        assert_eq!(
            f.link.sent()?.last(),
            Some(&ConfigAction::EnableInterception)
        );
        Ok(())
    }

    #[tokio::test]
    async fn startup_reports_the_remaining_time_of_a_running_pause() -> R {
        let f = fixture(1000);
        assert_eq!(f.handler.on_startup().await?, Startup::NotPaused);
        f.handler.pause(2).await?;
        f.now.store(1100, Ordering::Relaxed);
        assert_eq!(
            f.handler.on_startup().await?,
            Startup::Waiting {
                resume_at: 1120,
                remaining_secs: 20
            }
        );
        assert_eq!(f.link.sent()?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn pausing_twice_replaces_the_end_time() -> R {
        let f = fixture(1000);
        f.handler.pause(1).await?;
        f.now.store(1030, Ordering::Relaxed);
        f.handler.pause(10).await?;
        assert_eq!(persisted(&f)?, Some(1630));
        Ok(())
    }

    #[tokio::test]
    async fn controller_serves_the_ipc_port() -> R {
        let f = fixture(1000);
        let cell = ModeCell::default();
        let controller = ModeController::new(
            SetMode::new(f.store.clone(), cell.clone()),
            PauseFiltering::new(f.link.clone(), f.store.clone(), Time(f.now.clone())),
        );
        controller
            .set_mode(Mode::Silent(crate::domain::value::Verdict::Allow))
            .await?;
        controller
            .pause_filtering(NonZeroU32::new(3).ok_or("nz")?)
            .await?;
        let config = f.store.load()?;
        assert_eq!(config.mode, ModeSetting::SilentAllow);
        assert_eq!(config.resume_filtering_at, Some(1180));
        assert_eq!(cell.get(), ModeSetting::SilentAllow);
        f.link.script(Err(LinkError::Offline))?;
        assert!(matches!(
            controller
                .pause_filtering(NonZeroU32::new(3).ok_or("nz")?)
                .await,
            Err(CommandError::Unavailable(_))
        ));
        Ok(())
    }
}
