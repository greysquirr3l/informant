//! The monitor window's shell state: document, event window, tabs, the live
//! feed and every action wired to the pure HTML renderer.
//!
//! The document is re-rendered from a pure HTML string on discrete UI changes
//! (tab switch, search commit, selection, rule edits); live event batches only
//! touch the native list model and the header summary so typing is never
//! interrupted. All I/O runs on GPUI's background executor as blocking
//! `AgentClient` and SQLite calls; this process never starts tokio.

use std::cell::Cell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Instant;

use gpui::{
    App, AppContext as _, Context, Entity, Render, Subscription, Task, WeakEntity, Window, div,
    prelude::*,
};
use sparklemotion::adapters::primary::document::{DocumentEvent, DomEventKind, HtmlDocument};
use sparklemotion::domain::ids::NodeId;

use super::super::blocklists::BlocklistsView;
use super::super::profiles::ProfilesView;
use super::super::rules::{RulesEvent, RulesView};
use super::super::settings::{self, SettingsWindow, SnapshotOutcome};
use super::super::splash;
use super::super::theme::{Theme, ThemeMode};
use super::chart;
use super::client::{self, ActivityOutcome, HistoryOutcome};
use super::html::{self, DaemonState, ShellRender, Tab};
use super::list::ConnectionsList;
use super::live::{LiveBatch, LiveFeed, LiveSink};
use crate::adapters::secondary::sqlite::default_history_path;
use crate::application::activity_chart::{
    ActivityVm, LiveEvent, Range, changed_stats, live_events, query_has_span, stat_values,
    with_span, without_span,
};
use crate::application::connection_map::{GeoPoint, build_map, bundled_basemap};
use crate::application::connections_model::ConnectionsModel;
use crate::application::connections_sort::SortColumn;
use crate::application::connections_vm::FilterKey;
use crate::application::connections_vm::{rule_for_event, rule_to_dto};
use crate::application::country_lookup::{
    CountryAvailability, CountryLookup, DynCountryLookup, country_query_disabled,
};
use crate::application::ipc::{Request, SnapshotDto};
use crate::application::query_events::Cursor;
use crate::application::settings_view::settings_from_dto;
use crate::domain::rule::Rule;
use crate::domain::search::{GroupBy, Query};
use crate::domain::value::{RuleDuration, Verdict};

/// Most outstanding background command tasks kept at once.
const MAX_TASKS: usize = 16;
/// Shortest gap between two throttled live chart repaints, in nanoseconds.
const CHART_REPAINT_NANOS: i64 = 1_000_000_000;
/// Window after a drop during which a click is the drag's release, not a pick.
const CHART_CLICK_GUARD_NANOS: i64 = 250_000_000;

/// Whether the splash has a next-frame callback queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SplashFrame {
    /// No callback is queued for the next frame.
    Idle,
    /// A next-frame callback is queued to tick the splash clocks.
    Armed,
}

/// What a completed agent command should update on success.
#[derive(Debug, Clone)]
enum CommandEffect {
    /// A `SetMode` command; the payload is the new mode string.
    Mode(String),
    /// A rule mutation; reload the rule list afterwards.
    Rules,
}

/// The four independent results the initial background load produces.
struct InitialOutcome {
    snapshot: Result<SnapshotDto, String>,
    rules: Result<Vec<Rule>, String>,
    history: Option<HistoryOutcome>,
    activity: ActivityOutcome,
}

/// The monitor window view: owns the document, model, native list and I/O.
pub(super) struct ShellState {
    live: Option<LiveFeed>,
    page: Entity<HtmlDocument>,
    model: Entity<ConnectionsModel>,
    list: Entity<ConnectionsList>,
    blocklists: Option<Entity<BlocklistsView>>,
    profiles: Option<Entity<ProfilesView>>,
    rules: Option<Entity<RulesView>>,
    settings: Option<Entity<SettingsWindow>>,
    socket: PathBuf,
    mode: ThemeMode,
    reduce_motion: bool,
    tab: Tab,
    daemon: DaemonState,
    country: CountryAvailability,
    home: Option<GeoPoint>,
    dropped_events: u64,
    agent_mode: String,
    loading: bool,
    history_cursor: Option<Cursor>,
    history_more: bool,
    editing: Option<(String, String)>,
    note: Option<String>,
    tasks: VecDeque<Task<()>>,
    subscriptions: Vec<Subscription>,
    page_subscription: Option<Subscription>,
    splash: Option<splash::SplashState>,
    splash_keys: Option<Subscription>,
    splash_frame: SplashFrame,
    activity: ActivityVm,
    activity_range: Cell<Range>,
    activity_span: Cell<Option<(usize, usize)>>,
    activity_bumps: Cell<[bool; 4]>,
    activity_last_values: Option<[u64; 4]>,
    activity_generation: u64,
    activity_last_repaint_nanos: Cell<i64>,
    chart_drag: Option<(usize, usize)>,
    chart_click_guard_nanos: i64,
}

impl std::fmt::Debug for ShellState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellState")
            .field("tab", &self.tab)
            .field("daemon", &self.daemon)
            .field("loading", &self.loading)
            .field("note", &self.note)
            .finish_non_exhaustive()
    }
}

impl ShellState {
    /// Build the live monitor for `socket` and start its background I/O.
    #[expect(
        clippy::too_many_arguments,
        reason = "the window constructor sets the shell's launch flags directly"
    )]
    pub(super) fn new(
        page: Entity<HtmlDocument>,
        socket: PathBuf,
        mode: ThemeMode,
        reduce_motion: bool,
        show_splash: bool,
        theme: &Theme,
        initial_tab: Tab,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let (country, lookup) = load_country();
        let model = cx.new(|_| {
            let mut model = ConnectionsModel::new();
            if let Some(lookup) = lookup {
                model.set_country_lookup(lookup);
            }
            model
        });
        let weak = cx.weak_entity();
        let list = cx.new(|cx| ConnectionsList::new(model.clone(), weak, theme, cx));
        let mut state = Self {
            live: None,
            page,
            model,
            list,
            blocklists: None,
            profiles: None,
            rules: None,
            settings: None,
            socket,
            mode,
            reduce_motion,
            tab: Tab::Connections,
            daemon: DaemonState::Offline,
            country,
            home: None,
            dropped_events: 0,
            agent_mode: crate::application::ipc::mode::ALERT.to_owned(),
            loading: true,
            history_cursor: None,
            history_more: false,
            editing: None,
            note: None,
            tasks: VecDeque::new(),
            subscriptions: Vec::new(),
            page_subscription: None,
            splash: show_splash.then(splash::SplashState::new),
            splash_keys: None,
            splash_frame: SplashFrame::Idle,
            activity: ActivityVm::Loading,
            activity_range: Cell::new(Range::Hour),
            activity_span: Cell::new(None),
            activity_bumps: Cell::new([false; 4]),
            activity_last_values: None,
            activity_generation: 0,
            activity_last_repaint_nanos: Cell::new(0),
            chart_drag: None,
            chart_click_guard_nanos: 0,
        };
        state.wire_page(cx);
        state.start_live(cx);
        state.start_initial_load(cx);
        state.render_page(cx);
        state.start_splash(cx);
        if initial_tab != Tab::Connections {
            state.switch_tab(initial_tab, cx);
        }
        state
    }

    /// A shell with no I/O or feed, used by headless tests to mount the real
    /// list and document.
    #[cfg(test)]
    pub(super) fn new_detached(
        model: Entity<ConnectionsModel>,
        page: Entity<HtmlDocument>,
        mode: ThemeMode,
        reduce_motion: bool,
        show_splash: bool,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let weak = cx.weak_entity();
        let list = cx.new(|cx| ConnectionsList::new(model.clone(), weak, theme, cx));
        let mut state = Self {
            live: None,
            page,
            model,
            list,
            blocklists: None,
            profiles: None,
            rules: None,
            settings: None,
            socket: PathBuf::from("/nonexistent/informant-t20.sock"),
            mode,
            reduce_motion,
            tab: Tab::Connections,
            daemon: DaemonState::Live,
            country: CountryAvailability::Disabled(
                crate::application::country_lookup::CountryUnavailable::FeatureDisabled,
            ),
            home: None,
            dropped_events: 0,
            agent_mode: crate::application::ipc::mode::ALERT.to_owned(),
            loading: false,
            history_cursor: None,
            history_more: false,
            editing: None,
            note: None,
            tasks: VecDeque::new(),
            subscriptions: Vec::new(),
            page_subscription: None,
            splash: show_splash.then(splash::SplashState::new),
            splash_keys: None,
            splash_frame: SplashFrame::Idle,
            activity: ActivityVm::Loading,
            activity_range: Cell::new(Range::Hour),
            activity_span: Cell::new(None),
            activity_bumps: Cell::new([false; 4]),
            activity_last_values: None,
            activity_generation: 0,
            activity_last_repaint_nanos: Cell::new(0),
            chart_drag: None,
            chart_click_guard_nanos: 0,
        };
        state.wire_page(cx);
        state.render_page(cx);
        state.start_splash(cx);
        state
    }

    /// Mount the native list and wire the document's selector handlers once.
    /// Handlers and slots survive `set_html`, so this runs a single time.
    fn wire_page(&mut self, cx: &mut Context<'_, Self>) {
        let page = self.page.clone();
        let list = self.list.clone();
        if let Err(error) = page.update(cx, |page, cx| page.mount("conn-list", list, cx)) {
            self.note = Some(format!("could not mount the connection list: {error}"));
        }
        if let Err(error) = self.bind_handlers(cx) {
            self.note = Some(format!("could not wire the monitor page: {error}"));
        }
        let sub = cx.subscribe(
            &page,
            |state: &mut Self, _page, event: &DocumentEvent, cx| {
                let message = match event {
                    DocumentEvent::Failed(message) | DocumentEvent::Warning(message) => {
                        Some(message.clone())
                    }
                    DocumentEvent::ResourceFailed(error) => Some(error.to_string()),
                    _ => None,
                };
                if let Some(message) = message {
                    state.note = Some(message);
                    state.render_page(cx);
                }
            },
        );
        self.page_subscription = Some(sub);
    }

    /// Install the key interception for the splash. There is no
    /// construction-time timer: the hold and zoom clocks are driven from the
    /// per-frame callback that `Render::render` arms once the first frame is
    /// drawn.
    fn start_splash(&mut self, cx: &mut Context<'_, Self>) {
        if self.splash.is_none() {
            return;
        }
        let weak = cx.weak_entity();
        self.splash_keys = Some(cx.intercept_keystrokes(move |_event, _window, cx| {
            let _ = weak.update(cx, Self::dismiss_splash);
        }));
    }

    /// A click or key during the splash: end the hold and start the zoom, or
    /// jump straight to the end while zooming. Idempotent once the overlay is
    /// gone, so a click, a key and completion can race safely.
    fn dismiss_splash(&mut self, cx: &mut Context<'_, Self>) {
        let now = cx.background_executor().now();
        let Some(state) = self.splash.as_mut() else {
            return;
        };
        state.activate(now);
        self.advance_splash(now, cx);
    }

    /// The shell's first data load has settled (history page loaded or an
    /// error state reached); the hold may now end after its minimum floor.
    fn splash_ready(&mut self, cx: &mut Context<'_, Self>) {
        let now = cx.background_executor().now();
        let Some(state) = self.splash.as_mut() else {
            return;
        };
        state.mark_ready();
        self.advance_splash(now, cx);
    }

    /// Runs after the first rendered frame (and every frame while the splash
    /// is active): starts the hold clock on the first call, then advances both
    /// clocks from wall-clock elapsed time.
    fn splash_next_frame(&mut self, cx: &mut Context<'_, Self>) {
        self.splash_frame = SplashFrame::Idle;
        let now = cx.background_executor().now();
        let Some(state) = self.splash.as_mut() else {
            return;
        };
        state.mark_on_screen(now);
        self.advance_splash(now, cx);
    }

    /// Advance the splash clocks and remove the overlay and key interception
    /// only once the zoom completes. Always notifies so the overlay repaints
    /// for the current phase.
    fn advance_splash(&mut self, now: Instant, cx: &mut Context<'_, Self>) {
        let Some(state) = self.splash.as_mut() else {
            return;
        };
        state.tick(now);
        let done = matches!(state.phase(), splash::SplashPhase::Done);
        if done {
            self.splash = None;
            self.splash_keys = None;
        }
        cx.notify();
    }

    /// Build the monitor HTML for the current state.
    fn page_html(&self, cx: &App) -> String {
        let vm = self.model.read(cx).vm();
        let inspector = self.model.read(cx).inspector_vm();
        let map_vm = if self.tab == Tab::Map {
            let model = self.model.read(cx);
            Some(build_map(
                model.events(),
                bundled_basemap(),
                &self.country,
                self.home,
                self.loading,
            ))
        } else {
            None
        };
        let editing_rule = self.editing.as_ref().map(|(name, _)| name.as_str());
        let editing_description = self
            .editing
            .as_ref()
            .map_or("", |(_, description)| description.as_str());
        let bumps = self.activity_bumps.replace([false; 4]);
        let view = ShellRender {
            tab: self.tab,
            daemon: self.daemon,
            dropped_events: self.dropped_events,
            mode: &self.agent_mode,
            vm: &vm,
            inspector: inspector.as_ref(),
            editing_rule,
            editing_description,
            country: &self.country,
            history_more: self.history_more,
            loading: self.loading,
            note: self.note.as_deref(),
            activity: chart::ActivityRender {
                vm: &self.activity,
                range: self.activity_range.get(),
                bumps,
                span: self.activity_span.get(),
            },
            map: map_vm.as_ref(),
        };
        html::document(&view, self.mode, self.reduce_motion)
    }

    fn bind_handlers(&self, cx: &mut Context<'_, Self>) -> Result<(), String> {
        let weak = cx.weak_entity();
        let page_weak = self.page.downgrade();
        let page = self.page.clone();
        page.update(cx, |page, cx| -> Result<(), String> {
            bind_navigation_handlers(page, &weak, &page_weak, cx)?;
            bind_search_handlers(page, &weak, &page_weak, cx)?;
            bind_chart_handlers(page, &weak, &page_weak, cx)?;
            bind_list_control_handlers(page, &weak, cx)?;
            bind_rule_handlers(page, &weak, &page_weak, cx)?;
            Ok(())
        })
    }

    fn start_live(&mut self, cx: &Context<'_, Self>) {
        let feed = LiveFeed::start(self.socket.clone(), self.model.downgrade(), cx);
        self.live = Some(feed);
    }

    fn start_initial_load(&mut self, cx: &Context<'_, Self>) {
        self.activity_generation = self.activity_generation.wrapping_add(1);
        let generation = self.activity_generation;
        let socket = self.socket.clone();
        let history_path = default_history_path();
        let activity_path = history_path.clone();
        let now = client::now_nanos();
        let offset = client::utc_offset_secs();
        let task = cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let outcome = cx
                .background_spawn(async move {
                    let snapshot = client::fetch_snapshot(&socket);
                    let rules = client::fetch_rules(&socket);
                    let history = history_path
                        .map(|path| client::load_history(&path, None, client::HISTORY_PAGE_SIZE));
                    let activity = activity_path
                        .as_deref()
                        .map_or(ActivityOutcome::Empty, |path| {
                            client::load_activity(path, Range::Hour, now, offset)
                        });
                    InitialOutcome {
                        snapshot,
                        rules,
                        history,
                        activity,
                    }
                })
                .await;
            let _ = this.update(cx, |state, cx| state.apply_initial(generation, outcome, cx));
        });
        self.keep_task(task);
    }

    fn keep_task(&mut self, task: Task<()>) {
        while self.tasks.len() >= MAX_TASKS {
            drop(self.tasks.pop_front());
        }
        self.tasks.push_back(task);
    }

    fn apply_initial(
        &mut self,
        generation: u64,
        outcome: InitialOutcome,
        cx: &mut Context<'_, Self>,
    ) {
        let InitialOutcome {
            snapshot,
            rules,
            history,
            activity,
        } = outcome;
        match snapshot {
            Ok(dto) => {
                self.daemon = match (self.daemon, dto.daemon_online) {
                    (DaemonState::Live, _) => DaemonState::Live,
                    (_, true) => DaemonState::Connected,
                    (_, false) => DaemonState::Offline,
                };
                let settings = settings_from_dto(&dto.settings);
                self.home = home_location(settings.map_home_lat, settings.map_home_lon);
                self.agent_mode = dto.mode;
            }
            Err(error) => self.note = Some(format!("agent unavailable: {error}")),
        }
        self.apply_rules_state(rules, cx);
        match history {
            Some(HistoryOutcome::Page { rows, next }) => {
                self.model.update(cx, |model, cx| {
                    model.ingest_stored(rows);
                    cx.notify();
                });
                self.history_cursor = next;
                self.history_more = next.is_some();
            }
            Some(HistoryOutcome::Failed(error)) => {
                self.note = Some(format!("history unavailable: {error}"));
                self.history_more = false;
            }
            Some(HistoryOutcome::Empty) | None => self.history_more = false,
        }
        if generation == self.activity_generation {
            self.store_activity(activity);
        }
        self.loading = false;
        self.sync_model(cx);
        self.splash_ready(cx);
    }

    fn store_activity(&mut self, outcome: ActivityOutcome) {
        let previous = self.activity_last_values;
        match outcome {
            ActivityOutcome::Ready(data) => {
                let values = stat_values(&data.stats);
                let bumps = previous.map_or([false; 4], |before| changed_stats(&before, &values));
                self.activity_bumps.set(bumps);
                self.activity_last_values = Some(values);
                self.activity = ActivityVm::Ready(data);
                self.clamp_span();
            }
            ActivityOutcome::Empty => {
                self.activity =
                    ActivityVm::Unavailable("No history has been recorded yet.".to_owned());
                self.activity_span.set(None);
            }
            ActivityOutcome::Failed(reason) => {
                self.activity = ActivityVm::Unavailable(reason);
                self.activity_span.set(None);
            }
        }
    }

    fn clamp_span(&self) {
        let Some((first, last)) = self.activity_span.get() else {
            return;
        };
        let ActivityVm::Ready(data) = &self.activity else {
            return;
        };
        if data.buckets.is_empty() {
            self.activity_span.set(None);
            return;
        }
        let max = data.buckets.len().saturating_sub(1);
        self.activity_span
            .set(Some((first.min(max), last.min(max))));
    }

    fn load_activity(&mut self, range: Range, cx: &mut Context<'_, Self>) {
        self.activity_generation = self.activity_generation.wrapping_add(1);
        let generation = self.activity_generation;
        let Some(path) = default_history_path() else {
            self.activity =
                ActivityVm::Unavailable("No history location is configured.".to_owned());
            self.activity_span.set(None);
            self.sync_model(cx);
            return;
        };
        let now = client::now_nanos();
        let offset = client::utc_offset_secs();
        let task = cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let outcome = cx
                .background_spawn(async move { client::load_activity(&path, range, now, offset) })
                .await;
            let _ = this.update(cx, |state, cx| {
                state.apply_activity(generation, outcome, cx);
            });
        });
        self.keep_task(task);
    }

    fn apply_activity(
        &mut self,
        generation: u64,
        outcome: ActivityOutcome,
        cx: &mut Context<'_, Self>,
    ) {
        if generation != self.activity_generation {
            return;
        }
        self.store_activity(outcome);
        self.sync_model(cx);
    }

    fn set_activity_range(&mut self, range: Range, cx: &mut Context<'_, Self>) {
        if self.activity_range.get() == range {
            return;
        }
        self.activity_range.set(range);
        self.activity_span.set(None);
        self.chart_drag = None;
        let query = without_span(self.model.read(cx).query());
        self.model.update(cx, |model, _| model.set_query(query));
        self.activity = ActivityVm::Loading;
        self.sync_model(cx);
        self.load_activity(range, cx);
    }

    fn select_bucket(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        self.apply_span(index, index, cx);
    }

    fn apply_span(&mut self, first: usize, last: usize, cx: &mut Context<'_, Self>) {
        let selection = match &self.activity {
            ActivityVm::Ready(data) => data.selection_vm(first, last),
            _ => None,
        };
        let Some(selection) = selection else {
            self.chart_drag = None;
            return;
        };
        self.activity_span
            .set(Some((selection.first, selection.last)));
        let base = self.model.read(cx).query().clone();
        let query = with_span(&base, Some(&selection));
        self.model.update(cx, |model, _| model.set_query(query));
        self.chart_drag = None;
        self.sync_model(cx);
    }

    fn apply_rules_state(&self, outcome: Result<Vec<Rule>, String>, cx: &mut Context<'_, Self>) {
        match outcome {
            Ok(rules) => {
                self.model.update(cx, |model, cx| {
                    model.set_rules_loaded(rules);
                    cx.notify();
                });
            }
            Err(reason) => {
                self.model.update(cx, |model, cx| {
                    model.set_rules_unavailable(reason);
                    cx.notify();
                });
            }
        }
    }

    fn load_more_history(&mut self, cx: &mut Context<'_, Self>) {
        let Some(path) = default_history_path() else {
            self.history_more = false;
            self.render_page(cx);
            return;
        };
        let cursor = self.history_cursor.take();
        let task = cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let outcome = cx
                .background_spawn(async move {
                    client::load_history(&path, cursor, client::HISTORY_PAGE_SIZE)
                })
                .await;
            let _ = this.update(cx, |state, cx| state.apply_history_page(outcome, cx));
        });
        self.keep_task(task);
    }

    fn apply_history_page(&mut self, outcome: HistoryOutcome, cx: &mut Context<'_, Self>) {
        match outcome {
            HistoryOutcome::Page { rows, next } => {
                self.model.update(cx, |model, cx| {
                    model.ingest_stored(rows);
                    cx.notify();
                });
                self.history_cursor = next;
                self.history_more = next.is_some();
            }
            HistoryOutcome::Empty => self.history_more = false,
            HistoryOutcome::Failed(error) => {
                self.note = Some(format!("history unavailable: {error}"));
                self.history_more = false;
            }
        }
        self.sync_model(cx);
    }

    /// Refresh the clock-driven view model and repaint the document.
    fn sync_model(&self, cx: &mut Context<'_, Self>) {
        let now = client::now_nanos();
        let offset = client::utc_offset_secs();
        self.model.update(cx, |model, cx| {
            model.refresh(now, offset);
            cx.notify();
        });
        self.reconcile_span(cx);
        self.render_page(cx);
    }

    /// Drop the chart's span highlight when the query no longer carries its
    /// since/until tokens (chip removed, search cleared, or a manual token).
    fn reconcile_span(&self, cx: &App) {
        let Some((first, last)) = self.activity_span.get() else {
            return;
        };
        let ActivityVm::Ready(data) = &self.activity else {
            self.activity_span.set(None);
            return;
        };
        let Some(selection) = data.selection_vm(first, last) else {
            self.activity_span.set(None);
            return;
        };
        if !query_has_span(self.model.read(cx).query(), &selection) {
            self.activity_span.set(None);
        }
    }

    fn render_page(&self, cx: &mut Context<'_, Self>) {
        let html = self.page_html(cx);
        let page = self.page.clone();
        if let Err(error) = page.update(cx, |doc, cx| doc.set_html(&html, cx)) {
            tracing::warn!(%error, "monitor page update failed");
        }
        cx.notify();
    }

    /// Keep the header summary in step with live events without replacing the
    /// document (which would drop the search field's focus).
    fn update_summary(&self, cx: &mut Context<'_, Self>) {
        let summary = self.model.read(cx).vm().summary.clone();
        let page = self.page.clone();
        let handle = page.read(cx).handle();
        let result = handle.update(cx, |doc| {
            let Some(node) = doc.query_selector("#mon-summary")? else {
                return Ok(());
            };
            doc.set_text(node, &summary)
        });
        if let Err(error) = result {
            tracing::debug!(%error, "could not update the monitor summary");
        }
        cx.notify();
    }

    /// Fold a live batch into the chart buckets in memory and patch the stat
    /// tiles in place. A 50 ms batch never re-reads history; the document is
    /// only replaced at most once a second and never while a field is focused.
    fn ingest_live_activity(
        &mut self,
        live: &[LiveEvent],
        now_nanos: i64,
        cx: &mut Context<'_, Self>,
    ) {
        let bumps = {
            let ActivityVm::Ready(data) = &mut self.activity else {
                return;
            };
            if !data.ingest_live(live, now_nanos) {
                return;
            }
            let values = stat_values(&data.stats);
            let previous = self.activity_last_values.unwrap_or(values);
            self.activity_last_values = Some(values);
            changed_stats(&previous, &values)
        };
        let elapsed = now_nanos.saturating_sub(self.activity_last_repaint_nanos.get());
        if elapsed >= CHART_REPAINT_NANOS && !self.typing_in_page(cx) {
            self.activity_last_repaint_nanos.set(now_nanos);
            self.activity_bumps.set(bumps);
            // Only the Connections tab shows the chart; other tabs (the Map
            // tab especially) skip the full document re-parse until opened.
            if self.tab == Tab::Connections {
                self.render_page(cx);
            }
        } else {
            self.update_stat_tiles(cx, bumps);
        }
        self.activity_bumps.set([false; 4]);
        let range = self.activity_range.get();
        let reanchor = match &self.activity {
            ActivityVm::Ready(data) => {
                now_nanos.saturating_sub(data.now_nanos) >= range.reanchor_nanos()
            }
            _ => false,
        };
        if reanchor {
            self.load_activity(range, cx);
        }
    }

    /// Patch the stat tile text in place and bump the changed values.
    fn update_stat_tiles(&self, cx: &mut Context<'_, Self>, bumps: [bool; 4]) {
        let ActivityVm::Ready(data) = &self.activity else {
            return;
        };
        let tiles = data.stats.clone();
        let page = self.page.clone();
        let handle = page.read(cx).handle();
        for (index, tile) in tiles.iter().enumerate() {
            let selector = format!("#stat-{}", tile.key);
            let node = match handle.query_selector(cx, &selector) {
                Ok(Some(node)) => node,
                Ok(None) => continue,
                Err(error) => {
                    tracing::debug!(%error, "stat tile lookup failed");
                    continue;
                }
            };
            if let Err(error) = handle.update(cx, |doc| doc.set_text(node, &tile.value_label)) {
                tracing::debug!(%error, "could not update the stat tile");
                continue;
            }
            if bumps.get(index).copied().unwrap_or(false)
                && let Err(error) = handle.restart_class(node, "bump", cx)
            {
                tracing::debug!(%error, "could not restart the stat bump");
            }
        }
        cx.notify();
    }

    /// Whether a text field in the page has focus (full repaints would blur it).
    fn typing_in_page(&self, cx: &App) -> bool {
        let Some(node) = self.page.read(cx).focused(cx) else {
            return false;
        };
        let handle = self.page.read(cx).handle();
        handle.read(cx, |doc| {
            doc.matches(node, "input").unwrap_or(false)
                || doc.matches(node, "textarea").unwrap_or(false)
        })
    }

    fn switch_tab(&mut self, tab: Tab, cx: &mut Context<'_, Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.list.update(cx, ConnectionsList::close_menu);
        if tab == Tab::Blocklists {
            self.ensure_blocklists(cx);
        }
        if tab == Tab::Profiles {
            self.ensure_profiles(cx);
        }
        if tab == Tab::Rules {
            self.ensure_rules(cx);
        }
        if tab == Tab::Settings {
            self.ensure_settings(cx);
        }
        self.render_page(cx);
    }

    fn ensure_blocklists(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(view) = self.blocklists.clone() {
            view.update(cx, BlocklistsView::reload);
            return;
        }
        let socket = self.socket.clone();
        let (mode, reduce_motion) = (self.mode, self.reduce_motion);
        let view = cx.new(|cx| {
            let mut view = BlocklistsView::new(socket, cx);
            view.set_mode(mode, cx);
            view.set_reduce_motion(reduce_motion, cx);
            view
        });
        let page = self.page.clone();
        let slot_view = view.clone();
        if let Err(error) = page.update(cx, |page, cx| page.mount("blocklists", slot_view, cx)) {
            self.note = Some(format!("could not mount the blocklists view: {error}"));
        }
        self.blocklists = Some(view);
    }

    fn ensure_profiles(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(view) = self.profiles.clone() {
            view.update(cx, ProfilesView::reload);
            return;
        }
        let socket = self.socket.clone();
        let (mode, reduce_motion) = (self.mode, self.reduce_motion);
        let view = cx.new(|cx| {
            let mut view = ProfilesView::new(socket, cx);
            view.set_mode(mode, cx);
            view.set_reduce_motion(reduce_motion, cx);
            view
        });
        let page = self.page.clone();
        let slot_view = view.clone();
        if let Err(error) = page.update(cx, |page, cx| page.mount("profiles", slot_view, cx)) {
            self.note = Some(format!("could not mount the profiles view: {error}"));
        }
        self.profiles = Some(view);
    }

    fn ensure_rules(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(view) = self.rules.clone() {
            view.update(cx, RulesView::reload);
            return;
        }
        let socket = self.socket.clone();
        let (mode, reduce_motion) = (self.mode, self.reduce_motion);
        let view = cx.new(|cx| {
            let mut view = RulesView::new(socket, cx);
            view.set_mode(mode, cx);
            view.set_reduce_motion(reduce_motion, cx);
            view
        });
        let page = self.page.clone();
        let slot_view = view.clone();
        if let Err(error) = page.update(cx, |page, cx| page.mount("rules", slot_view, cx)) {
            self.note = Some(format!("could not mount the rules view: {error}"));
        }
        let subscription = cx.subscribe(
            &view,
            |state: &mut Self, _view, event: &RulesEvent, cx| match event {
                RulesEvent::OpenBlocklists => state.switch_tab(Tab::Blocklists, cx),
            },
        );
        self.subscriptions.push(subscription);
        self.rules = Some(view);
    }

    /// Fetches the agent snapshot off the foreground thread, then builds and
    /// mounts the settings view. A second visit refetches nothing: the view
    /// keeps its own state and updates through the agent.
    fn ensure_settings(&mut self, cx: &Context<'_, Self>) {
        if self.settings.is_some() {
            return;
        }
        let socket = self.socket.clone();
        let task = cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let fetch_socket = socket.clone();
            let outcome = cx
                .background_spawn(async move { settings::fetch_snapshot(&fetch_socket) })
                .await;
            let _ = this.update(cx, |state, cx| state.mount_settings(&socket, outcome, cx));
        });
        self.keep_task(task);
    }

    fn mount_settings(
        &mut self,
        socket: &Path,
        outcome: SnapshotOutcome,
        cx: &mut Context<'_, Self>,
    ) {
        if self.settings.is_some() {
            return;
        }
        let snapshot = match outcome {
            SnapshotOutcome::Loaded(snapshot) => snapshot,
            SnapshotOutcome::Failed(message) => {
                self.note = Some(format!("could not load settings: {message}"));
                self.render_page(cx);
                return;
            }
        };
        let view = match settings::embed(&snapshot, socket, cx) {
            Ok(view) => view,
            Err(error) => {
                self.note = Some(format!("could not build the settings view: {error}"));
                self.render_page(cx);
                return;
            }
        };
        let slot_view = view.clone();
        if let Err(error) = self
            .page
            .update(cx, |page, cx| page.mount("settings", slot_view, cx))
        {
            self.note = Some(format!("could not mount the settings view: {error}"));
        }
        self.settings = Some(view);
        self.render_page(cx);
    }

    fn apply_search(&mut self, text: &str, cx: &mut Context<'_, Self>) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let extra = Query::parse(trimmed);
        if let Some(explanation) = country_query_disabled(&extra, &self.country) {
            self.note = Some(explanation);
            self.render_page(cx);
            return;
        }
        let mut query = self.model.read(cx).query().clone();
        query.tokens.extend(extra.tokens);
        self.model.update(cx, |model, _| model.set_query(query));
        self.sync_model(cx);
    }

    fn clear_search(&mut self, cx: &mut Context<'_, Self>) {
        self.model
            .update(cx, |model, _| model.set_query(Query::default()));
        self.sync_model(cx);
    }

    fn remove_chip(&self, index: usize, cx: &mut Context<'_, Self>) {
        self.model.update(cx, |model, _| model.remove_chip(index));
        self.sync_model(cx);
    }

    fn toggle_filter(&self, key: FilterKey, cx: &mut Context<'_, Self>) {
        self.model.update(cx, |model, _| model.toggle_filter(key));
        self.sync_model(cx);
    }

    /// A click on a list column header: sort by it or flip its direction.
    pub(super) fn click_sort(&self, column: SortColumn, cx: &mut Context<'_, Self>) {
        self.model.update(cx, |model, _| model.click_sort(column));
        self.sync_model(cx);
    }

    fn set_group_by(&mut self, by: GroupBy, cx: &mut Context<'_, Self>) {
        if by == GroupBy::Country && !self.country.is_available() {
            self.note = self.country.explanation();
            self.render_page(cx);
            return;
        }
        self.model.update(cx, |model, _| model.set_group_by(by));
        self.sync_model(cx);
    }

    fn clear_focus(&mut self, cx: &mut Context<'_, Self>) {
        self.model.update(cx, |model, _| model.clear_focus());
        self.sync_model(cx);
    }

    fn clear_filters(&mut self, cx: &mut Context<'_, Self>) {
        self.model.update(cx, |model, _| model.clear_filters());
        self.sync_model(cx);
    }

    fn request_mode(&mut self, mode: &str, cx: &Context<'_, Self>) {
        if self.agent_mode == mode {
            return;
        }
        self.send(
            cx,
            Request::SetMode {
                mode: mode.to_owned(),
            },
            CommandEffect::Mode(mode.to_owned()),
        );
    }

    fn reload_rules(&mut self, cx: &mut Context<'_, Self>) {
        self.model.update(cx, |model, cx| {
            model.set_rules_loading();
            cx.notify();
        });
        self.sync_model(cx);
        let socket = self.socket.clone();
        let task = cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let outcome = cx
                .background_spawn(async move { client::fetch_rules(&socket) })
                .await;
            let _ = this.update(cx, |state, cx| {
                state.apply_rules_state(outcome, cx);
                state.sync_model(cx);
            });
        });
        self.keep_task(task);
    }

    fn toggle_rule(&mut self, name: &str, enabled: bool, cx: &Context<'_, Self>) {
        self.send(
            cx,
            Request::ToggleRule {
                name: name.to_owned(),
                enabled,
            },
            CommandEffect::Rules,
        );
    }

    fn delete_rule(&mut self, name: &str, cx: &Context<'_, Self>) {
        if self
            .editing
            .as_ref()
            .is_some_and(|(editing, _)| editing == name)
        {
            self.editing = None;
        }
        self.send(
            cx,
            Request::DeleteRule {
                name: name.to_owned(),
            },
            CommandEffect::Rules,
        );
    }

    fn begin_rule_edit(&mut self, name: &str, cx: &mut Context<'_, Self>) {
        let description = self
            .model
            .read(cx)
            .rule_dto_by_name(name)
            .map_or_else(String::new, |dto| dto.description);
        self.editing = Some((name.to_owned(), description));
        self.render_page(cx);
    }

    fn cancel_rule_edit(&mut self, cx: &mut Context<'_, Self>) {
        if self.editing.take().is_some() {
            self.render_page(cx);
        }
    }

    fn save_rule_edit(&mut self, description: &str, cx: &mut Context<'_, Self>) {
        let Some((name, _)) = self.editing.take() else {
            return;
        };
        let Some(mut dto) = self.model.read(cx).rule_dto_by_name(&name) else {
            self.note = Some(format!("rule {name} is no longer loaded"));
            self.render_page(cx);
            return;
        };
        description.clone_into(&mut dto.description);
        self.send(cx, Request::SaveRule { rule: dto }, CommandEffect::Rules);
        self.render_page(cx);
    }

    fn send(&mut self, cx: &Context<'_, Self>, request: Request, effect: CommandEffect) {
        let socket = self.socket.clone();
        let task = cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let (sent, effect, rules) = cx
                .background_spawn(async move {
                    let sent = client::send_command(&socket, &request);
                    let rules = match (&sent, &effect) {
                        (Ok(()), CommandEffect::Rules) => Some(client::fetch_rules(&socket)),
                        _ => None,
                    };
                    (sent, effect, rules)
                })
                .await;
            let _ = this.update(cx, |state, cx| state.apply_command(sent, effect, rules, cx));
        });
        self.keep_task(task);
    }

    fn apply_command(
        &mut self,
        sent: Result<(), String>,
        effect: CommandEffect,
        rules: Option<Result<Vec<Rule>, String>>,
        cx: &mut Context<'_, Self>,
    ) {
        match sent {
            Ok(()) => {
                self.note = None;
                match effect {
                    CommandEffect::Mode(mode) => self.agent_mode = mode,
                    CommandEffect::Rules => {
                        if let Some(outcome) = rules {
                            self.apply_rules_state(outcome, cx);
                        }
                    }
                }
            }
            Err(error) => self.note = Some(error),
        }
        self.sync_model(cx);
    }

    /// Close button on the details pane: drop the selection.
    pub(super) fn close_inspector(&mut self, cx: &mut Context<'_, Self>) {
        self.model.update(cx, |model, _| model.select(None));
        self.sync_model(cx);
    }

    /// Connection row clicked: select it for the inspector.
    pub(super) fn select_event(&self, seq: u64, cx: &mut Context<'_, Self>) {
        self.model.update(cx, |model, _| model.select(Some(seq)));
        self.sync_model(cx);
    }

    /// Focus button on a row: narrow the list to that process/domain/host/IP.
    pub(super) fn focus_token_now(&self, token: &str, cx: &mut Context<'_, Self>) {
        self.model.update(cx, |model, _| model.focus_token(token));
        self.sync_model(cx);
    }

    /// Context-menu Allow/Deny: build the narrowest rule for the event and
    /// send it through the agent.
    pub(super) fn create_rule(
        &mut self,
        seq: u64,
        verdict: Verdict,
        duration: RuleDuration,
        cx: &mut Context<'_, Self>,
    ) {
        let event = self.model.read(cx).event(seq).cloned();
        let Some(event) = event else {
            self.note = Some("that connection is no longer available".to_owned());
            self.render_page(cx);
            return;
        };
        let now_secs = client::now_nanos().div_euclid(1_000_000_000);
        match rule_for_event(&event, verdict, duration, now_secs) {
            Ok(rule) => {
                self.note = None;
                self.send(
                    cx,
                    Request::SaveRule {
                        rule: rule_to_dto(&rule),
                    },
                    CommandEffect::Rules,
                );
            }
            Err(error) => {
                self.note = Some(format!("could not build the rule: {error}"));
                self.render_page(cx);
            }
        }
    }
}

/// The manual home pin from Settings, when both coordinates are valid.
fn home_location(lat: Option<f64>, lon: Option<f64>) -> Option<GeoPoint> {
    lat.zip(lon).and_then(|(lat, lon)| GeoPoint::new(lat, lon))
}

/// Open the configured country database; any failure becomes the explanation
/// the Country controls and the `country:` search show instead.
fn load_country() -> (CountryAvailability, Option<DynCountryLookup>) {
    match crate::adapters::secondary::geoip::open_configured(|key| std::env::var(key).ok()) {
        Ok(database) => (
            CountryAvailability::Available,
            Some(CountryLookup::new(database)),
        ),
        Err(reason) => {
            tracing::debug!(%reason, "country lookup disabled");
            (CountryAvailability::Disabled(reason), None)
        }
    }
}

impl LiveSink for ShellState {
    fn apply_live(&mut self, batch: LiveBatch, cx: &mut Context<'_, Self>) {
        let next_daemon = match (self.daemon, batch.live) {
            (DaemonState::Live, false) => DaemonState::Connected,
            (_, true) => DaemonState::Live,
            (state, false) => state,
        };
        let redraw = self.daemon != next_daemon || self.dropped_events != batch.dropped;
        self.daemon = next_daemon;
        self.dropped_events = batch.dropped;
        if !batch.events.is_empty() {
            let now = client::now_nanos();
            let offset = client::utc_offset_secs();
            let live = live_events(&batch.events);
            self.model.update(cx, |model, cx| {
                model.ingest_live(batch.events);
                model.refresh(now, offset);
                cx.notify();
            });
            self.update_summary(cx);
            self.ingest_live_activity(&live, now, cx);
        }
        if redraw {
            self.render_page(cx);
        } else {
            cx.notify();
        }
    }
}

fn bind_navigation_handlers(
    page: &mut HtmlDocument,
    weak: &WeakEntity<ShellState>,
    page_weak: &WeakEntity<HtmlDocument>,
    cx: &mut Context<'_, HtmlDocument>,
) -> Result<(), String> {
    {
        let (weak, page_weak) = (weak.clone(), page_weak.clone());
        page.on_click(
            ".nav-item",
            move |event, _window, cx| {
                let tab = dom_attr(cx, &page_weak, event.current_target, "data-tab")
                    .and_then(|text| Tab::from_attr(&text));
                if let Some(tab) = tab {
                    let _ = weak.update(cx, |state, cx| state.switch_tab(tab, cx));
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let (weak, page_weak) = (weak.clone(), page_weak.clone());
        page.on_click(
            "label.mode-opt",
            move |event, _window, cx| {
                if let Some(mode) = dom_attr(cx, &page_weak, event.current_target, "data-mode") {
                    let _ = weak.update(cx, |state, cx| state.request_mode(&mode, cx));
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn bind_search_handlers(
    page: &mut HtmlDocument,
    weak: &WeakEntity<ShellState>,
    page_weak: &WeakEntity<HtmlDocument>,
    cx: &mut Context<'_, HtmlDocument>,
) -> Result<(), String> {
    {
        let weak = weak.clone();
        page.on_submit(
            "form#search-form",
            move |event, _window, cx| {
                if let Some(value) = submit_value(&event.kind, "q") {
                    let _ = weak.update(cx, |state, cx| state.apply_search(&value, cx));
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let weak = weak.clone();
        page.on_click(
            "#search-clear",
            move |_event, _window, cx| {
                let _ = weak.update(cx, ShellState::clear_search);
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let (weak, page_weak) = (weak.clone(), page_weak.clone());
        page.on_click(
            ".chip-x",
            move |event, _window, cx| {
                let index = dom_attr(cx, &page_weak, event.current_target, "data-index")
                    .and_then(|text| text.parse::<usize>().ok());
                if let Some(index) = index {
                    let _ = weak.update(cx, |state, cx| state.remove_chip(index, cx));
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let (weak, page_weak) = (weak.clone(), page_weak.clone());
        page.on_click(
            "button.fc",
            move |event, _window, cx| {
                let key = dom_attr(cx, &page_weak, event.current_target, "data-key")
                    .and_then(|text| FilterKey::from_key(&text));
                if let Some(key) = key {
                    let _ = weak.update(cx, |state, cx| state.toggle_filter(key, cx));
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let (weak, page_weak) = (weak.clone(), page_weak.clone());
        page.on_click(
            "label.group-opt",
            move |event, _window, cx| {
                let disabled = dom_attr(cx, &page_weak, event.current_target, "data-disabled")
                    .is_some_and(|text| text == "true");
                if disabled {
                    return;
                }
                let by = dom_attr(cx, &page_weak, event.current_target, "data-group")
                    .and_then(|text| super::html::group_from_attr(&text));
                if let Some(by) = by {
                    let _ = weak.update(cx, |state, cx| state.set_group_by(by, cx));
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn bind_chart_handlers(
    page: &mut HtmlDocument,
    weak: &WeakEntity<ShellState>,
    page_weak: &WeakEntity<HtmlDocument>,
    cx: &mut Context<'_, HtmlDocument>,
) -> Result<(), String> {
    {
        let (weak, page_weak) = (weak.clone(), page_weak.clone());
        page.on_click(
            "label.range-opt",
            move |event, _window, cx| {
                let range = dom_attr(cx, &page_weak, event.current_target, "data-range")
                    .and_then(|text| Range::from_attr(&text));
                if let Some(range) = range {
                    let _ = weak.update(cx, |state, cx| state.set_activity_range(range, cx));
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let (weak, page_weak) = (weak.clone(), page_weak.clone());
        page.on_click(
            ".chart-hit",
            move |event, _window, cx| {
                let index = dom_attr(cx, &page_weak, event.current_target, "data-index")
                    .and_then(|text| text.parse::<usize>().ok());
                if let Some(index) = index {
                    let _ = weak.update(cx, |state, cx| {
                        let now = client::now_nanos();
                        if now <= state.chart_click_guard_nanos {
                            state.chart_click_guard_nanos = 0;
                            return;
                        }
                        state.select_bucket(index, cx);
                    });
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let (weak, page_weak) = (weak.clone(), page_weak.clone());
        page.on_drag_start(
            ".chart-hit",
            move |event, _window, cx| {
                let index = dom_attr(cx, &page_weak, event.current_target, "data-index")
                    .and_then(|text| text.parse::<usize>().ok());
                if let Some(index) = index {
                    let _ = weak.update(cx, |state, _| {
                        state.chart_click_guard_nanos = 0;
                        state.chart_drag = Some((index, index));
                    });
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let (weak, page_weak) = (weak.clone(), page_weak.clone());
        page.on_drag_over(
            ".chart-hit",
            move |event, _window, cx| {
                let index = dom_attr(cx, &page_weak, event.current_target, "data-index")
                    .and_then(|text| text.parse::<usize>().ok());
                if let Some(index) = index {
                    let _ = weak.update(cx, |state, _| {
                        if let Some((start, _)) = state.chart_drag {
                            state.chart_drag = Some((start, index));
                        }
                    });
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let (weak, page_weak) = (weak.clone(), page_weak.clone());
        page.on_drop(
            ".chart-hit",
            move |event, _window, cx| {
                let index = dom_attr(cx, &page_weak, event.current_target, "data-index")
                    .and_then(|text| text.parse::<usize>().ok());
                let _ = weak.update(cx, |state, cx| {
                    let span = state.chart_drag.take().map_or_else(
                        || index.map(|target| (target, target)),
                        |(start, over)| Some((start, index.unwrap_or(over))),
                    );
                    if let Some((first, last)) = span {
                        state.chart_click_guard_nanos =
                            client::now_nanos().saturating_add(CHART_CLICK_GUARD_NANOS);
                        state.apply_span(first, last, cx);
                    }
                });
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn bind_list_control_handlers(
    page: &mut HtmlDocument,
    weak: &WeakEntity<ShellState>,
    cx: &mut Context<'_, HtmlDocument>,
) -> Result<(), String> {
    {
        let weak = weak.clone();
        page.on_click(
            "#crumb-clear",
            move |_event, _window, cx| {
                let _ = weak.update(cx, ShellState::clear_focus);
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let weak = weak.clone();
        page.on_click(
            "#insp-close",
            move |_event, _window, cx| {
                let _ = weak.update(cx, ShellState::close_inspector);
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let weak = weak.clone();
        page.on_click(
            "#clear-all",
            move |_event, _window, cx| {
                let _ = weak.update(cx, ShellState::clear_filters);
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let weak = weak.clone();
        page.on_click(
            "#history-more",
            move |_event, _window, cx| {
                let _ = weak.update(cx, ShellState::load_more_history);
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let weak = weak.clone();
        page.on_click(
            "#rules-retry",
            move |_event, _window, cx| {
                let _ = weak.update(cx, ShellState::reload_rules);
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn bind_rule_handlers(
    page: &mut HtmlDocument,
    weak: &WeakEntity<ShellState>,
    page_weak: &WeakEntity<HtmlDocument>,
    cx: &mut Context<'_, HtmlDocument>,
) -> Result<(), String> {
    {
        let (weak, page_weak) = (weak.clone(), page_weak.clone());
        page.on_click(
            ".rule-toggle",
            move |event, _window, cx| {
                let name = dom_attr(cx, &page_weak, event.current_target, "data-rule");
                let enabled = dom_attr(cx, &page_weak, event.current_target, "data-enabled")
                    .is_some_and(|text| text == "true");
                if let Some(name) = name {
                    let _ = weak.update(cx, |state, cx| {
                        state.toggle_rule(&name, !enabled, cx);
                    });
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let (weak, page_weak) = (weak.clone(), page_weak.clone());
        page.on_click(
            ".rule-edit",
            move |event, _window, cx| {
                if let Some(name) = dom_attr(cx, &page_weak, event.current_target, "data-rule") {
                    let _ = weak.update(cx, |state, cx| state.begin_rule_edit(&name, cx));
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let (weak, page_weak) = (weak.clone(), page_weak.clone());
        page.on_click(
            ".rule-delete",
            move |event, _window, cx| {
                if let Some(name) = dom_attr(cx, &page_weak, event.current_target, "data-rule") {
                    let _ = weak.update(cx, |state, cx| state.delete_rule(&name, cx));
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let weak = weak.clone();
        page.on_click(
            ".rule-cancel",
            move |_event, _window, cx| {
                let _ = weak.update(cx, ShellState::cancel_rule_edit);
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let weak = weak.clone();
        page.on_submit(
            "form#rule-edit-form",
            move |event, _window, cx| {
                if let Some(description) = submit_value(&event.kind, "description") {
                    let _ = weak.update(cx, |state, cx| {
                        state.save_rule_edit(&description, cx);
                    });
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Read a `data-*` attribute off the event target.
fn dom_attr(cx: &App, page: &WeakEntity<HtmlDocument>, node: NodeId, name: &str) -> Option<String> {
    let page = page.upgrade()?;
    let handle = page.read(cx).handle();
    handle.read(cx, |doc| doc.attribute(node, name).ok().flatten())
}

/// Extract one named control value from a form submission.
fn submit_value(kind: &DomEventKind, name: &str) -> Option<String> {
    let DomEventKind::Submit { values } = kind else {
        return None;
    };
    values
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
}

impl Render for ShellState {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let root = div()
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(self.page.clone());
        let now = cx.background_executor().now();
        let progress = self.splash.as_ref().and_then(|state| {
            if matches!(state.phase(), splash::SplashPhase::Done) {
                None
            } else {
                Some(state.progress(now))
            }
        });
        let Some(progress) = progress else {
            return root;
        };
        if self.splash_frame == SplashFrame::Idle {
            self.splash_frame = SplashFrame::Armed;
            cx.on_next_frame(window, |state, _window, cx| state.splash_next_frame(cx));
        }
        let dismiss = cx.listener(
            |state: &mut Self,
             _event: &gpui::MouseDownEvent,
             _window: &mut Window,
             cx: &mut Context<'_, Self>| state.dismiss_splash(cx),
        );
        let overlay = div()
            .absolute()
            .inset_0()
            .size_full()
            .occlude()
            .on_mouse_down(gpui::MouseButton::Left, dismiss)
            .child(splash::overlay(progress));
        root.child(overlay)
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use std::time::Duration;

    use gpui::{Modifiers, TestAppContext, VisualTestContext, point, px};

    use super::super::probe;
    use super::*;
    use crate::domain::connection::EventRow;
    use crate::domain::search::{DecidedBy, RowFacts};
    use crate::domain::value::{Host, Port, ProcessPath, Protocol};

    type R = Result<(), Box<dyn std::error::Error>>;

    struct Harness {
        state: Entity<ShellState>,
    }

    impl Render for Harness {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut Context<'_, Self>,
        ) -> impl IntoElement {
            div().w(px(1100.0)).h(px(900.0)).child(self.state.clone())
        }
    }

    fn fifty_thousand_model() -> Result<ConnectionsModel, Box<dyn std::error::Error>> {
        let path: ProcessPath = "/usr/bin/curl".parse()?;
        let host: Host = "example.com".parse()?;
        let ip: IpAddr = "93.184.216.34".parse()?;
        let base = 1_000_000_i64 * 1_000_000_000;
        let mut parts = Vec::with_capacity(50_000);
        for i in 0_i64..50_000 {
            let verdict = if i & 1 == 0 {
                Verdict::Allow
            } else {
                Verdict::Deny
            };
            parts.push((
                EventRow {
                    process: Some(path.clone()),
                    host: Some(host.clone()),
                    ip,
                    port: Port(443),
                    protocol: Protocol::Tcp,
                    verdict,
                    timestamp_nanos: base - i * 1_000_000,
                },
                RowFacts {
                    decided_by: DecidedBy::Rule,
                    incoming: false,
                    country: None,
                },
                None,
            ));
        }
        let mut model = ConnectionsModel::new();
        model.ingest_parts(parts);
        model.refresh(base, 0);
        Ok(model)
    }

    fn open_list(
        cx: &mut TestAppContext,
    ) -> Result<(Entity<Harness>, &mut VisualTestContext), Box<dyn std::error::Error>> {
        let model_inner = fifty_thousand_model()?;
        let model = cx.update(|cx| cx.new(|_| model_inner));
        let theme = Theme::load(ThemeMode::Dark)?;
        let page = cx.update(
            |cx| -> Result<Entity<HtmlDocument>, Box<dyn std::error::Error>> {
                let doc = HtmlDocument::new("<!doctype html><html><body></body></html>", "", cx)?;
                Ok(cx.new(|_| doc))
            },
        )?;
        let (harness, vcx) = cx.add_window_view(move |_, cx| Harness {
            state: cx.new(|cx| {
                ShellState::new_detached(model, page, ThemeMode::Dark, false, false, &theme, cx)
            }),
        });
        Ok((harness, vcx))
    }

    fn draw(vcx: &mut VisualTestContext) {
        vcx.run_until_parked();
        probe::reset();
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    }

    #[test]
    fn fifty_thousand_events_build_only_a_screenful_of_rows() -> R {
        let mut cx = TestAppContext::single();
        let (harness, vcx) = open_list(&mut cx)?;
        draw(vcx);
        let painted = probe::painted();
        let built = probe::rows_built();
        assert!(built > 0, "the list painted no rows");
        assert!(built < 200, "expected a screenful of rows, built {built}");
        let mut indices: Vec<usize> = painted.iter().map(|(index, _)| *index).collect();
        indices.sort_unstable();
        indices.dedup();
        assert!(!indices.is_empty(), "no row indices recorded");
        assert!(
            indices.iter().all(|&index| index < 64),
            "only the top screen should be built, got {:?}",
            indices.get(..indices.len().min(8))
        );
        vcx.read(|cx| -> Result<(), Box<dyn std::error::Error>> {
            let state = harness.read(cx).state.clone();
            let model = state.read(cx).model.clone();
            assert_eq!(model.read(cx).event_count(), 50_000);
            let vm = model.read(cx).vm();
            assert!(vm.rows.len() > 50_000, "group heading plus every event");
            for (index, texts) in &painted {
                let row = model
                    .read(cx)
                    .row_vm(*index)
                    .ok_or("row view model for a painted index")?;
                let expected: Vec<String> =
                    [row.primary, row.secondary, row.detail, row.meta, row.badge]
                        .into_iter()
                        .filter(|text| !text.is_empty())
                        .collect();
                assert_eq!(
                    texts, &expected,
                    "row {index} painted the view model's text"
                );
            }
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn scrolling_moves_the_window_without_building_every_row() -> R {
        let mut cx = TestAppContext::single();
        let (harness, vcx) = open_list(&mut cx)?;
        draw(vcx);
        let list = vcx.read(|cx| harness.read(cx).state.read(cx).list.clone());
        vcx.update(|_window, cx| {
            list.update(cx, |list, cx| {
                list.scroll_to_item(40_000);
                cx.notify();
            });
        });
        draw(vcx);
        let painted = probe::painted();
        let built = probe::rows_built();
        assert!(built > 0, "the scrolled list painted no rows");
        assert!(built < 200, "scrolling built {built} rows");
        let mut indices: Vec<usize> = painted.iter().map(|(index, _)| *index).collect();
        indices.sort_unstable();
        indices.dedup();
        assert!(
            indices.len() < 64,
            "scrolling built {} distinct rows",
            indices.len()
        );
        let max_index = indices.last().copied().unwrap_or(0);
        assert!(
            max_index >= 40_000,
            "expected the window near row 40,000, got max {max_index}"
        );
        Ok(())
    }

    #[derive(Debug)]
    struct ChartHistory {
        samples: Vec<crate::application::activity_chart::ChartEvent>,
        totals: crate::application::activity_chart::WindowTotals,
    }

    impl crate::application::activity_chart::ActivityHistory for ChartHistory {
        fn samples(
            &self,
            _since_nanos: i64,
            _until_nanos: i64,
            _step_nanos: i64,
        ) -> Result<
            Vec<crate::application::activity_chart::ChartEvent>,
            crate::application::record_event::StoreError,
        > {
            Ok(self.samples.clone())
        }

        fn totals(
            &self,
            _since_nanos: i64,
            _until_nanos: i64,
        ) -> Result<
            crate::application::activity_chart::WindowTotals,
            crate::application::record_event::StoreError,
        > {
            Ok(self.totals)
        }
    }

    const CHART_NOON: i64 = 1_772_971_200;
    const CHART_SEC: i64 = 1_000_000_000;

    fn ready_activity()
    -> Result<crate::application::activity_chart::ActivityData, Box<dyn std::error::Error>> {
        use crate::application::activity_chart::{
            ActivityChart, ChartEvent, ChartNow, Range, WindowTotals,
        };
        let now = CHART_NOON * CHART_SEC;
        let history = ChartHistory {
            samples: vec![
                ChartEvent {
                    at_nanos: now - 30 * 60 * CHART_SEC,
                    allowed: 4,
                    denied: 1,
                    silent: 0,
                },
                ChartEvent {
                    at_nanos: now - 5 * 60 * CHART_SEC,
                    allowed: 1,
                    denied: 0,
                    silent: 0,
                },
            ],
            totals: WindowTotals {
                connections: 6,
                denied: 1,
                dns: 0,
                rule_hits: 0,
            },
        };
        let chart_now = ChartNow::fixed(now, 0);
        Ok(ActivityChart::new(history).load(Range::Hour, &chart_now)?)
    }

    fn open_empty_shell_with_splash(
        cx: &mut TestAppContext,
        show_splash: bool,
    ) -> Result<(Entity<Harness>, &mut VisualTestContext), Box<dyn std::error::Error>> {
        let model = cx.update(|cx| cx.new(|_| ConnectionsModel::new()));
        let theme = Theme::load(ThemeMode::Dark)?;
        let page = cx.update(
            |cx| -> Result<Entity<HtmlDocument>, Box<dyn std::error::Error>> {
                let doc = HtmlDocument::new("<!doctype html><html><body></body></html>", "", cx)?;
                Ok(cx.new(|_| doc))
            },
        )?;
        let (harness, vcx) = cx.add_window_view(move |_, cx| Harness {
            state: cx.new(|cx| {
                ShellState::new_detached(
                    model,
                    page,
                    ThemeMode::Dark,
                    false,
                    show_splash,
                    &theme,
                    cx,
                )
            }),
        });
        Ok((harness, vcx))
    }

    fn open_empty_shell(
        cx: &mut TestAppContext,
    ) -> Result<(Entity<Harness>, &mut VisualTestContext), Box<dyn std::error::Error>> {
        open_empty_shell_with_splash(cx, false)
    }

    fn splash_active(vcx: &VisualTestContext, harness: &Entity<Harness>) -> bool {
        vcx.read(|cx| harness.read(cx).state.read(cx).splash.is_some())
    }

    fn splash_phase(
        vcx: &VisualTestContext,
        harness: &Entity<Harness>,
    ) -> Option<splash::SplashPhase> {
        vcx.read(|cx| {
            harness
                .read(cx)
                .state
                .read(cx)
                .splash
                .as_ref()
                .map(splash::SplashState::phase)
        })
    }

    fn splash_progress(vcx: &VisualTestContext, harness: &Entity<Harness>) -> Option<f32> {
        let now = vcx.executor().now();
        vcx.read(|cx| {
            harness
                .read(cx)
                .state
                .read(cx)
                .splash
                .as_ref()
                .map(|state| state.progress(now))
        })
    }

    fn shell_state(vcx: &VisualTestContext, harness: &Entity<Harness>) -> Entity<ShellState> {
        vcx.read(|cx| harness.read(cx).state.clone())
    }

    fn redraw(vcx: &mut VisualTestContext) {
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    }

    fn draw_frame(vcx: &mut VisualTestContext) {
        vcx.update(|window, cx| {
            window.simulate_next_frame(cx);
        });
        vcx.run_until_parked();
    }

    /// Draw a frame and deliver its next-frame callback, which starts the hold
    /// clock.
    fn show_first_frame(vcx: &mut VisualTestContext) {
        redraw(vcx);
        draw_frame(vcx);
    }

    /// Advance the simulated wall clock and deliver one frame callback.
    fn tick_after(vcx: &mut VisualTestContext, millis: u64) {
        vcx.executor().advance_clock(Duration::from_millis(millis));
        draw_frame(vcx);
    }

    fn signal_ready(vcx: &mut VisualTestContext, harness: &Entity<Harness>) {
        let state = shell_state(vcx, harness);
        vcx.update(|_window, cx| {
            state.update(cx, ShellState::splash_ready);
        });
    }

    fn click_curtain(vcx: &mut VisualTestContext) {
        redraw(vcx);
        vcx.simulate_click(point(px(10.0), px(10.0)), Modifiers::none());
    }

    #[test]
    fn splash_overlay_is_active_at_start_and_removed_after_the_zoom() -> R {
        let mut cx = TestAppContext::single();
        let (harness, vcx) = open_empty_shell_with_splash(&mut cx, true)?;
        assert!(splash_active(vcx, &harness), "curtain at start");
        let page = vcx.read(|cx| harness.read(cx).state.read(cx).page.clone());
        assert!(
            vcx.update(|_window, cx| page
                .read(cx)
                .handle()
                .query_selector(cx, ".conn-list")
                .map(|node| node.is_some())
                .map_err(|error| error.to_string()))?,
            "the live UI is present beneath the curtain"
        );
        show_first_frame(vcx);
        assert_eq!(
            splash_phase(vcx, &harness),
            Some(splash::SplashPhase::Hold),
            "the curtain is held at scale 1"
        );
        assert_eq!(splash_progress(vcx, &harness), Some(0.0));
        signal_ready(vcx, &harness);
        tick_after(vcx, 300);
        assert!(matches!(
            splash_phase(vcx, &harness),
            Some(splash::SplashPhase::Zoom { .. })
        ));
        tick_after(vcx, 1_099);
        assert!(splash_active(vcx, &harness), "the zoom is still running");
        tick_after(vcx, 1);
        assert!(
            !splash_active(vcx, &harness),
            "curtain leaves only after the zoom"
        );
        Ok(())
    }

    #[test]
    fn hold_ends_on_the_ready_signal() -> R {
        let mut cx = TestAppContext::single();
        let (harness, vcx) = open_empty_shell_with_splash(&mut cx, true)?;
        show_first_frame(vcx);
        tick_after(vcx, 400);
        assert_eq!(
            splash_phase(vcx, &harness),
            Some(splash::SplashPhase::Hold),
            "without the ready signal the curtain keeps holding"
        );
        signal_ready(vcx, &harness);
        assert!(matches!(
            splash_phase(vcx, &harness),
            Some(splash::SplashPhase::Zoom { .. })
        ));
        assert_eq!(splash_progress(vcx, &harness), Some(0.0));
        Ok(())
    }

    #[test]
    fn first_data_load_signals_the_splash_ready() -> R {
        let mut cx = TestAppContext::single();
        let (harness, vcx) = open_empty_shell_with_splash(&mut cx, true)?;
        show_first_frame(vcx);
        let state = shell_state(vcx, &harness);
        vcx.update(|_window, cx| {
            state.update(cx, |state, cx| {
                state.apply_initial(
                    0,
                    InitialOutcome {
                        snapshot: Err("offline".into()),
                        rules: Err("offline".into()),
                        history: Some(HistoryOutcome::Failed("no history".into())),
                        activity: ActivityOutcome::Failed("no history".into()),
                    },
                    cx,
                );
            });
        });
        tick_after(vcx, 300);
        assert!(
            matches!(
                splash_phase(vcx, &harness),
                Some(splash::SplashPhase::Zoom { .. })
            ),
            "the completed first load ends the hold after the floor"
        );
        Ok(())
    }

    #[test]
    fn minimum_hold_floor_keeps_the_curtain_at_scale_one() -> R {
        let mut cx = TestAppContext::single();
        let (harness, vcx) = open_empty_shell_with_splash(&mut cx, true)?;
        show_first_frame(vcx);
        signal_ready(vcx, &harness);
        tick_after(vcx, 299);
        assert_eq!(splash_phase(vcx, &harness), Some(splash::SplashPhase::Hold));
        let progress = splash_progress(vcx, &harness).unwrap_or(f32::NAN);
        assert_eq!(progress, 0.0);
        let end = splash::required_scale(1100.0, 900.0);
        assert_eq!(
            splash::zoom_scale(progress, end),
            1.0,
            "the curtain stays at exactly scale 1 while holding"
        );
        tick_after(vcx, 1);
        assert!(matches!(
            splash_phase(vcx, &harness),
            Some(splash::SplashPhase::Zoom { .. })
        ));
        Ok(())
    }

    #[test]
    fn maximum_hold_cap_ends_the_hold_without_ready() -> R {
        let mut cx = TestAppContext::single();
        let (harness, vcx) = open_empty_shell_with_splash(&mut cx, true)?;
        show_first_frame(vcx);
        tick_after(vcx, 2_499);
        assert_eq!(splash_phase(vcx, &harness), Some(splash::SplashPhase::Hold));
        tick_after(vcx, 1);
        assert!(matches!(
            splash_phase(vcx, &harness),
            Some(splash::SplashPhase::Zoom { .. })
        ));
        tick_after(vcx, 1_100);
        assert!(
            !splash_active(vcx, &harness),
            "the capped hold still finishes its zoom"
        );
        Ok(())
    }

    #[test]
    fn zoom_starts_only_after_the_hold_ends() -> R {
        let mut cx = TestAppContext::single();
        let (harness, vcx) = open_empty_shell_with_splash(&mut cx, true)?;
        show_first_frame(vcx);
        signal_ready(vcx, &harness);
        tick_after(vcx, 299);
        assert_eq!(splash_phase(vcx, &harness), Some(splash::SplashPhase::Hold));
        assert_eq!(splash_progress(vcx, &harness), Some(0.0));

        tick_after(vcx, 1);
        assert!(matches!(
            splash_phase(vcx, &harness),
            Some(splash::SplashPhase::Zoom { .. })
        ));
        assert_eq!(
            splash_progress(vcx, &harness),
            Some(0.0),
            "the zoom starts at scale 1"
        );

        tick_after(vcx, 550);
        let mid = splash_progress(vcx, &harness).unwrap_or(f32::NAN);
        assert!(mid > 0.0 && mid < 1.0, "mid-zoom progress {mid}");
        let end = splash::required_scale(1100.0, 900.0);
        let scale = splash::zoom_scale(mid, end);
        assert!(scale > 1.0 && scale < end, "mid-zoom scale {scale}");
        assert!(splash_active(vcx, &harness));
        Ok(())
    }

    #[test]
    fn overlay_is_removed_only_when_the_zoom_completes() -> R {
        let mut cx = TestAppContext::single();
        let (harness, vcx) = open_empty_shell_with_splash(&mut cx, true)?;
        show_first_frame(vcx);
        signal_ready(vcx, &harness);
        tick_after(vcx, 300);
        assert!(matches!(
            splash_phase(vcx, &harness),
            Some(splash::SplashPhase::Zoom { .. })
        ));
        tick_after(vcx, 1_099);
        assert!(splash_active(vcx, &harness), "not removed early");
        let progress = splash_progress(vcx, &harness).unwrap_or(1.0);
        assert!(progress < 1.0, "progress {progress} before completion");
        tick_after(vcx, 1);
        assert!(!splash_active(vcx, &harness), "removed at completion");
        Ok(())
    }

    #[test]
    fn hold_ends_on_a_key_and_starts_the_zoom() -> R {
        let mut cx = TestAppContext::single();
        let (harness, vcx) = open_empty_shell_with_splash(&mut cx, true)?;
        show_first_frame(vcx);
        tick_after(vcx, 100);
        assert_eq!(splash_phase(vcx, &harness), Some(splash::SplashPhase::Hold));
        vcx.simulate_keystrokes("a");
        assert!(splash_active(vcx, &harness), "a key keeps the curtain");
        assert!(matches!(
            splash_phase(vcx, &harness),
            Some(splash::SplashPhase::Zoom { .. })
        ));
        assert_eq!(splash_progress(vcx, &harness), Some(0.0));
        tick_after(vcx, 1_100);
        assert!(!splash_active(vcx, &harness));
        Ok(())
    }

    #[test]
    fn hold_ends_on_a_click_and_starts_the_zoom() -> R {
        let mut cx = TestAppContext::single();
        let (harness, vcx) = open_empty_shell_with_splash(&mut cx, true)?;
        show_first_frame(vcx);
        tick_after(vcx, 100);
        assert_eq!(splash_phase(vcx, &harness), Some(splash::SplashPhase::Hold));
        click_curtain(vcx);
        assert!(splash_active(vcx, &harness), "a click keeps the curtain");
        assert!(matches!(
            splash_phase(vcx, &harness),
            Some(splash::SplashPhase::Zoom { .. })
        ));
        assert_eq!(splash_progress(vcx, &harness), Some(0.0));
        tick_after(vcx, 1_100);
        assert!(!splash_active(vcx, &harness));
        Ok(())
    }

    #[test]
    fn a_click_during_the_zoom_dismisses_immediately() -> R {
        let mut cx = TestAppContext::single();
        let (harness, vcx) = open_empty_shell_with_splash(&mut cx, true)?;
        show_first_frame(vcx);
        signal_ready(vcx, &harness);
        tick_after(vcx, 300);
        tick_after(vcx, 200);
        assert!(matches!(
            splash_phase(vcx, &harness),
            Some(splash::SplashPhase::Zoom { .. })
        ));
        assert!(splash_active(vcx, &harness));
        click_curtain(vcx);
        assert!(
            !splash_active(vcx, &harness),
            "a click during the zoom jumps to the end"
        );
        Ok(())
    }

    #[test]
    fn dismissing_twice_is_idempotent() -> R {
        let mut cx = TestAppContext::single();
        let (harness, vcx) = open_empty_shell_with_splash(&mut cx, true)?;
        show_first_frame(vcx);
        signal_ready(vcx, &harness);
        tick_after(vcx, 300);
        let state = shell_state(vcx, &harness);
        vcx.update(|_window, cx| {
            state.update(cx, |state, cx| {
                state.dismiss_splash(cx);
                state.dismiss_splash(cx);
            });
        });
        assert!(!splash_active(vcx, &harness));
        assert_eq!(splash_phase(vcx, &harness), None);
        redraw(vcx);
        vcx.simulate_click(point(px(10.0), px(10.0)), Modifiers::none());
        vcx.simulate_click(point(px(10.0), px(10.0)), Modifiers::none());
        assert!(!splash_active(vcx, &harness));
        Ok(())
    }

    #[test]
    fn no_splash_overlay_when_the_launch_skips_it() -> R {
        let mut cx = TestAppContext::single();
        let (harness, vcx) = open_empty_shell_with_splash(&mut cx, false)?;
        assert!(!splash_active(vcx, &harness));
        redraw(vcx);
        draw_frame(vcx);
        assert_eq!(splash_phase(vcx, &harness), None);
        Ok(())
    }

    fn tile_text(
        vcx: &mut VisualTestContext,
        page: &Entity<HtmlDocument>,
        selector: &str,
    ) -> Option<String> {
        let page = page.clone();
        let selector = selector.to_owned();
        vcx.update(|_window, cx| {
            let handle = page.read(cx).handle();
            let node = handle.query_selector(cx, &selector).ok().flatten()?;
            handle.read(cx, |doc| doc.text_content(node).ok())
        })
    }

    #[test]
    fn chart_span_replaces_tokens_and_never_duplicates() -> R {
        let mut cx = TestAppContext::single();
        let (harness, vcx) = open_empty_shell(&mut cx)?;
        let state = vcx.read(|cx| harness.read(cx).state.clone());
        let model = vcx.read(|cx| state.read(cx).model.clone());
        let data = ready_activity()?;
        vcx.update(|_window, cx| {
            state.update(cx, |state, cx| {
                state.store_activity(ActivityOutcome::Ready(Box::new(data)));
                state.apply_span(5, 10, cx);
            });
        });
        let first = vcx.read(|cx| model.read(cx).query().to_string());
        assert_eq!(first.matches("since:").count(), 1, "{first}");
        assert_eq!(first.matches("until:").count(), 1, "{first}");
        assert_eq!(
            vcx.read(|cx| state.read(cx).activity_span.get()),
            Some((5, 10))
        );
        vcx.update(|_window, cx| {
            state.update(cx, |state, cx| state.apply_span(10, 5, cx));
        });
        let second = vcx.read(|cx| model.read(cx).query().to_string());
        assert_eq!(
            first, second,
            "selecting the same span twice changes nothing"
        );
        vcx.update(|_window, cx| {
            state.update(cx, |state, cx| state.apply_span(20, 25, cx));
        });
        let third = vcx.read(|cx| model.read(cx).query().to_string());
        assert_ne!(first, third);
        assert_eq!(third.matches("since:").count(), 1, "{third}");
        assert_eq!(third.matches("until:").count(), 1, "{third}");
        assert_eq!(
            vcx.read(|cx| state.read(cx).activity_span.get()),
            Some((20, 25))
        );
        vcx.update(|_window, cx| {
            state.update(cx, ShellState::clear_search);
        });
        assert_eq!(vcx.read(|cx| model.read(cx).query().to_string()), "");
        assert_eq!(vcx.read(|cx| state.read(cx).activity_span.get()), None);
        Ok(())
    }

    #[test]
    fn live_batch_patches_stat_tiles_in_place() -> R {
        let mut cx = TestAppContext::single();
        let (harness, vcx) = open_empty_shell(&mut cx)?;
        let state = vcx.read(|cx| harness.read(cx).state.clone());
        let page = vcx.read(|cx| state.read(cx).page.clone());
        let data = ready_activity()?;
        vcx.update(|_window, cx| {
            state.update(cx, |state, cx| {
                state.store_activity(ActivityOutcome::Ready(Box::new(data)));
                state.sync_model(cx);
            });
        });
        assert_eq!(
            tile_text(vcx, &page, "#stat-connections").as_deref(),
            Some("6")
        );
        let now = CHART_NOON * CHART_SEC;
        let later = now + 30 * CHART_SEC;
        let live = [LiveEvent {
            at_nanos: later,
            verdict: Verdict::Allow,
            decided_by: DecidedBy::Rule,
            port: 443,
            has_rule: true,
        }];
        vcx.update(|_window, cx| {
            state.update(cx, |state, cx| {
                state
                    .activity_last_repaint_nanos
                    .set(later.saturating_sub(1_000_000));
                state.ingest_live_activity(&live, later, cx);
            });
        });
        assert_eq!(
            tile_text(vcx, &page, "#stat-connections").as_deref(),
            Some("7"),
            "the tile text was patched in place"
        );
        assert_eq!(
            tile_text(vcx, &page, "#stat-rule-hits").as_deref(),
            Some("1")
        );
        assert_eq!(
            vcx.read(|cx| state.read(cx).activity_bumps.get()),
            [false; 4]
        );
        Ok(())
    }

    #[test]
    fn home_location_requires_a_valid_pair() {
        assert_eq!(
            home_location(Some(52.5), Some(13.5)),
            Some(GeoPoint {
                lat: 52.5,
                lon: 13.5
            })
        );
        assert_eq!(
            home_location(Some(52.5), None),
            None,
            "a lone latitude is ignored"
        );
        assert_eq!(
            home_location(None, Some(13.5)),
            None,
            "a lone longitude is ignored"
        );
        assert_eq!(
            home_location(Some(91.0), Some(13.5)),
            None,
            "latitude out of range"
        );
        assert_eq!(
            home_location(Some(52.5), Some(181.0)),
            None,
            "longitude out of range"
        );
        assert_eq!(
            home_location(Some(f64::NAN), Some(13.5)),
            None,
            "NaN is rejected"
        );
    }
}
