//! `StatusNotifierItem` tray (the "Control Center").
//!
//! The menu content comes from [`crate::application::tray_menu`]; this module
//! only renders it with ksni and forwards clicks. Clicks go through a bounded
//! channel to one consumer task, which calls [`TrayCommands::act`] under a
//! timeout, so a slow command never blocks the D-Bus side.
//!
//! The tray starts even when no `StatusNotifierWatcher` exists yet: ksni keeps
//! the item on the bus and registers it as soon as a watcher appears, so an
//! agent started before the desktop shell still gets its tray.
//!
//! [`TrayService::spawn_or_skip`] logs once at warning level and returns
//! `Ok(None)` when a watcher is present but cannot register the item, so the
//! agent keeps running without a tray. [`TrayService::spawn`] returns
//! [`TrayError::NoHost`] instead for callers that want to handle that themselves.
//!
//! `adapters/primary/agent/tray.rs` calls [`TrayService::spawn_or_skip`] from
//! the assembled agent runtime.

mod icons;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use ksni::menu::{RadioGroup, RadioItem, StandardItem, SubMenu};
use ksni::{Category, MenuItem, ToolTip, TrayMethods};
use thiserror::Error;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tracing::{info, warn};

use crate::application::tray_menu::{
    ActionId, Item, MenuModel, TrayCommands, TrayState, build_menu, icon_for, tooltip,
};

/// Queue depth between the D-Bus callbacks and the command consumer.
const ACTION_QUEUE: usize = 16;
/// How long one command may run.
const ACT_TIMEOUT: Duration = Duration::from_secs(5);
/// Stable tray id.
const TRAY_ID: &str = "io.github.greysquirr3l.informant";
/// Guards the "no tray host" warning so it is emitted once per process.
static NO_HOST_LOGGED: AtomicBool = AtomicBool::new(false);

/// Why the tray could not start.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TrayError {
    /// A `StatusNotifierWatcher` could not register the item.
    ///
    /// A watcher that does not exist yet is not an error: the tray waits for
    /// one and registers when it appears.
    #[error("no StatusNotifier host available")]
    NoHost,
    /// The session bus could not be reached.
    #[error("session bus error: {0}")]
    Bus(String),
}

impl From<ksni::Error> for TrayError {
    fn from(err: ksni::Error) -> Self {
        match err {
            ksni::Error::Watcher(_) | ksni::Error::WontShow => Self::NoHost,
            other => Self::Bus(other.to_string()),
        }
    }
}

/// Whether a tray start failure means "continue without a tray".
///
/// Only a watcher that cannot register the item is tolerated; a session-bus
/// failure means something else is wrong and is surfaced to the caller.
#[must_use]
pub const fn should_skip(err: &TrayError) -> bool {
    matches!(err, TrayError::NoHost)
}

/// Turn a start result into the agent's optional tray.
///
/// Kept separate from [`TrayService::spawn_or_skip`] so the no-host rule can
/// be tested without a D-Bus session.
fn resolve_start(result: Result<TrayService, TrayError>) -> Result<Option<TrayService>, TrayError> {
    match result {
        Ok(service) => Ok(Some(service)),
        Err(err) if should_skip(&err) => {
            if claim_no_host_log(&NO_HOST_LOGGED) {
                warn!("no StatusNotifier host; continuing without a tray");
            }
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

/// Claim the right to log a missing host: true for exactly one caller.
fn claim_no_host_log(guard: &AtomicBool) -> bool {
    !guard.swap(true, Ordering::Relaxed)
}

/// Hands clicked actions to the consumer without ever blocking.
#[derive(Debug, Clone)]
pub struct ActionSink {
    tx: mpsc::Sender<ActionId>,
    drops: Arc<AtomicU64>,
}

impl ActionSink {
    fn send(&self, id: ActionId) {
        if self.tx.try_send(id).is_err() {
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The ksni tray: current state plus the sink clicks go to.
#[derive(Debug)]
pub struct Tray {
    state: TrayState,
    now: i64,
    sink: ActionSink,
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        TRAY_ID.to_owned()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.sink.send(ActionId::OpenControlCenter);
    }

    fn title(&self) -> String {
        "Informant".to_owned()
    }

    fn category(&self) -> Category {
        Category::SystemServices
    }

    fn icon_name(&self) -> String {
        icons::icon_name(icon_for(&self.state, self.now)).to_owned()
    }

    fn tool_tip(&self) -> ToolTip {
        let (title, description) = tooltip(&self.state, self.now);
        ToolTip {
            icon_name: self.icon_name(),
            icon_pixmap: Vec::new(),
            title,
            description,
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        to_ksni(&build_menu(&self.state, self.now), &self.sink)
    }

    fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
        warn!(
            ?reason,
            "no tray host yet; the tray registers when one appears"
        );
        true
    }

    fn watcher_online(&self) {
        info!("tray host available");
    }
}

/// Menu labels treat `_` as an access-key marker; `__` shows a literal one.
fn escape_label(text: &str) -> String {
    text.replace('_', "__")
}

/// Convert the model into ksni entries. Pure: no bus involved.
fn to_ksni(model: &MenuModel, sink: &ActionSink) -> Vec<MenuItem<Tray>> {
    model.items.iter().map(|item| convert(item, sink)).collect()
}

fn convert(item: &Item, sink: &ActionSink) -> MenuItem<Tray> {
    match item {
        Item::Label { text } => StandardItem {
            label: escape_label(text),
            enabled: false,
            ..StandardItem::default()
        }
        .into(),
        Item::Action { id, text, enabled } => {
            let (sink, id) = (sink.clone(), id.clone());
            StandardItem {
                label: escape_label(text),
                enabled: *enabled,
                activate: Box::new(move |_| sink.send(id.clone())),
                ..StandardItem::default()
            }
            .into()
        }
        Item::Radio { options } => {
            let ids: Vec<ActionId> = options.iter().map(|o| o.id.clone()).collect();
            let sink = sink.clone();
            RadioGroup {
                selected: options.iter().position(|o| o.selected).unwrap_or(0),
                select: Box::new(move |_, index| {
                    if let Some(id) = ids.get(index) {
                        sink.send(id.clone());
                    }
                }),
                options: options
                    .iter()
                    .map(|o| RadioItem {
                        label: escape_label(&o.text),
                        enabled: o.enabled,
                        ..RadioItem::default()
                    })
                    .collect(),
            }
            .into()
        }
        Item::Separator => MenuItem::Separator,
        Item::Submenu {
            text,
            items,
            enabled,
        } => SubMenu {
            label: escape_label(text),
            enabled: *enabled,
            submenu: items.iter().map(|i| convert(i, sink)).collect(),
            ..SubMenu::default()
        }
        .into(),
    }
}

/// Owns the tray's command consumer task so a cancelled tray task cannot
/// leave it running unattended.
#[derive(Debug)]
struct ConsumerGuard(Option<JoinHandle<()>>);

impl ConsumerGuard {
    const fn new(handle: JoinHandle<()>) -> Self {
        Self(Some(handle))
    }

    async fn shutdown(mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
            let _ = handle.await;
        }
    }
}

impl Drop for ConsumerGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// A running tray and its command consumer.
pub struct TrayService {
    handle: ksni::Handle<Tray>,
    consumer: ConsumerGuard,
    drops: Arc<AtomicU64>,
}

impl std::fmt::Debug for TrayService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrayService")
            .field("closed", &self.handle.is_closed())
            .field("dropped_actions", &self.dropped_actions())
            .finish_non_exhaustive()
    }
}

impl TrayService {
    /// Register the tray on the session bus and start the command consumer.
    ///
    /// The tray starts before any `StatusNotifierWatcher` exists: ksni keeps
    /// the item on the bus and registers it when a watcher appears.
    ///
    /// # Errors
    ///
    /// [`TrayError::NoHost`] when a watcher is present but cannot register the
    /// item, [`TrayError::Bus`] when the session bus is unreachable.
    pub async fn spawn<C>(commands: Arc<C>, state: TrayState, now: i64) -> Result<Self, TrayError>
    where
        C: TrayCommands + Send + 'static,
    {
        let (tx, mut rx) = mpsc::channel::<ActionId>(ACTION_QUEUE);
        let drops = Arc::new(AtomicU64::new(0));
        let sink = ActionSink {
            tx,
            drops: Arc::clone(&drops),
        };
        let handle = Tray { state, now, sink }
            .assume_sni_available(true)
            .spawn()
            .await?;
        let consumer = ConsumerGuard::new(tokio::spawn(async move {
            while let Some(id) = rx.recv().await {
                // A timed-out command is abandoned; the tray has no way to
                // report it and the next click starts fresh.
                let _ = timeout(ACT_TIMEOUT, commands.act(id)).await;
            }
        }));
        Ok(Self {
            handle,
            consumer,
            drops,
        })
    }

    /// Register the tray, or report `Ok(None)` when a
    /// `StatusNotifierWatcher` cannot register the item.
    ///
    /// A watcher that does not exist yet is not a failure: the tray waits and
    /// registers when one appears. A watcher that refuses registration is
    /// logged once at warning level so the agent can keep running without a
    /// tray. Any other failure is returned to the caller.
    ///
    /// # Errors
    ///
    /// [`TrayError::Bus`] when the session bus is unreachable for a reason
    /// other than a missing host.
    pub async fn spawn_or_skip<C>(
        commands: Arc<C>,
        state: TrayState,
        now: i64,
    ) -> Result<Option<Self>, TrayError>
    where
        C: TrayCommands + Send + 'static,
    {
        resolve_start(Self::spawn(commands, state, now).await)
    }

    /// Replace the shown state. `now` also refreshes relative texts such as
    /// "N min left", so callers should refresh about once a minute while
    /// paused.
    pub async fn update(&self, state: TrayState, now: i64) {
        self.handle
            .update(move |tray| {
                tray.state = state;
                tray.now = now;
            })
            .await;
    }

    /// Clicks dropped because the queue was full.
    #[must_use]
    pub fn dropped_actions(&self) -> u64 {
        self.drops.load(Ordering::Relaxed)
    }

    /// Remove the tray from the bus and stop the consumer.
    pub async fn shutdown(self) {
        self.handle.shutdown().await;
        self.consumer.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::set_mode::ModeSetting;
    use crate::application::tray_menu::DeniedItem;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn tray(state: TrayState) -> (Tray, mpsc::Receiver<ActionId>) {
        let (tx, rx) = mpsc::channel(ACTION_QUEUE);
        let sink = ActionSink {
            tx,
            drops: Arc::new(AtomicU64::new(0)),
        };
        (
            Tray {
                state,
                now: 0,
                sink,
            },
            rx,
        )
    }

    fn shape<T>(items: &[MenuItem<T>]) -> Vec<String> {
        items
            .iter()
            .map(|i| match i {
                MenuItem::Standard(s) => format!("std:{}:{}", s.label, s.enabled),
                MenuItem::Separator => "sep".to_owned(),
                MenuItem::Checkmark(c) => format!("check:{}", c.label),
                MenuItem::SubMenu(s) => format!("sub:{}[{}]", s.label, shape(&s.submenu).join(",")),
                MenuItem::RadioGroup(r) => format!("radio:{}:{}", r.options.len(), r.selected),
            })
            .collect()
    }

    fn model_shape(items: &[Item]) -> Vec<String> {
        items
            .iter()
            .map(|i| match i {
                Item::Label { text } => format!("std:{}:false", escape_label(text)),
                Item::Action { text, enabled, .. } => {
                    format!("std:{}:{enabled}", escape_label(text))
                }
                Item::Separator => "sep".to_owned(),
                Item::Radio { options } => format!(
                    "radio:{}:{}",
                    options.len(),
                    options.iter().position(|o| o.selected).unwrap_or(0)
                ),
                Item::Submenu { text, items, .. } => {
                    format!(
                        "sub:{}[{}]",
                        escape_label(text),
                        model_shape(items).join(",")
                    )
                }
            })
            .collect()
    }

    #[test]
    fn menu_matches_the_model_in_count_and_order() {
        let state = TrayState {
            mode: ModeSetting::SilentDeny,
            pending: 2,
            recently_denied: vec![DeniedItem {
                id: 7,
                label: "my_app -> host:1".to_owned(),
            }],
            ..TrayState::default()
        };
        let (tray, _rx) = tray(state.clone());
        let model = build_menu(&state, 0);
        let converted = ksni::Tray::menu(&tray);
        assert_eq!(converted.len(), model.items.len());
        assert_eq!(shape(&converted), model_shape(&model.items));
        assert!(shape(&converted).iter().any(|s| s.contains("my__app")));
    }

    #[test]
    fn clicks_reach_the_queue_and_overflow_is_counted() -> R {
        let (tray, mut rx) = tray(TrayState::default());
        let menu = ksni::Tray::menu(&tray);
        let mut tray = tray;
        let Some(MenuItem::RadioGroup(group)) = menu.first() else {
            return Err("radio group first".into());
        };
        (group.select)(&mut tray, 3);
        assert_eq!(rx.try_recv()?, ActionId::SetMode(ModeSetting::DenyAll));
        for _ in 0..=ACTION_QUEUE {
            tray.sink.send(ActionId::Quit);
        }
        assert_eq!(tray.sink.drops.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[test]
    fn activate_opens_the_control_center() -> R {
        let (mut tray, mut rx) = tray(TrayState::default());
        ksni::Tray::activate(&mut tray, 0, 0);
        assert_eq!(rx.try_recv()?, ActionId::OpenControlCenter);
        Ok(())
    }

    struct Noop;

    impl TrayCommands for Noop {
        fn act(&self, _id: ActionId) -> impl Future<Output = ()> + Send {
            std::future::ready(())
        }
    }

    fn assert_send<T: Send>(_: &T) {}

    /// Needs no bus: the futures are built and checked for `Send`, never polled.
    #[test]
    fn service_futures_are_send() {
        let spawn = TrayService::spawn(Arc::new(Noop), TrayState::default(), 0);
        assert_send(&spawn);
        drop(spawn);
        let spawn_or_skip = TrayService::spawn_or_skip(Arc::new(Noop), TrayState::default(), 0);
        assert_send(&spawn_or_skip);
        drop(spawn_or_skip);
        let run = async {
            let service = TrayService::spawn(Arc::new(Noop), TrayState::default(), 0).await?;
            service.update(TrayState::default(), 1).await;
            let _ = service.dropped_actions();
            service.shutdown().await;
            let _ = TrayService::spawn_or_skip(Arc::new(Noop), TrayState::default(), 0).await?;
            Ok::<(), TrayError>(())
        };
        assert_send(&run);
    }

    #[test]
    fn missing_host_maps_to_no_host() {
        assert_eq!(TrayError::from(ksni::Error::WontShow), TrayError::NoHost);
    }

    #[test]
    fn watcher_offline_keeps_the_tray_waiting() {
        let (tray, _rx) = tray(TrayState::default());
        assert!(ksni::Tray::watcher_offline(&tray, ksni::OfflineReason::No));
        assert!(ksni::Tray::watcher_offline(
            &tray,
            ksni::OfflineReason::Error(ksni::Error::WontShow)
        ));
    }

    #[test]
    fn only_a_missing_host_is_skipped() {
        assert!(should_skip(&TrayError::NoHost));
        assert!(!should_skip(&TrayError::Bus("address in use".to_owned())));
    }

    #[test]
    fn skip_path_returns_no_tray_not_an_error() {
        let outcome = resolve_start(Err(TrayError::NoHost));
        assert!(matches!(outcome, Ok(None)));
    }

    #[test]
    fn the_missing_host_warning_is_claimed_once() {
        let guard = std::sync::atomic::AtomicBool::new(false);
        assert!(claim_no_host_log(&guard));
        assert!(!claim_no_host_log(&guard));
        assert!(!claim_no_host_log(&guard));
    }

    #[test]
    fn bus_failure_is_still_an_error() {
        let outcome = resolve_start(Err(TrayError::Bus("address in use".to_owned())));
        assert!(matches!(outcome, Err(TrayError::Bus(_))));
    }
}
