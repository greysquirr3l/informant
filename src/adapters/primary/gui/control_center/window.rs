//! The Control Center window entity: GPUI shell around the popover document,
//! keyboard and focus-loss closing, chart drag handlers and blocking IPC work
//! on the background executor.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use gpui::{
    App, AppContext as _, Bounds, Context, Entity, FocusHandle, Hsla, KeyDownEvent, Render,
    Subscription, Task, WeakEntity, Window, WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use sparklemotion::adapters::primary::document::{DocumentEvent, DomEvent, HtmlDocument};
use sparklemotion::domain::ids::NodeId;

use super::client::{self, InitialLoad};
use super::view::{self, UiState};
use super::{APP_ID, ControlCenterError, VERSION, WINDOW_HEIGHT, WINDOW_TITLE, WINDOW_WIDTH};
use crate::adapters::primary::gui::theme::{Theme, ThemeMode};
use crate::application::activity_chart::ActivityVm;
use crate::application::control_center::{
    AppRowVm, blocklist_toggle, clamp_span, deactivation_closes, filter_toggle, key_closes,
    sound_toggle, span_bounds,
};
use crate::application::ipc::{Request, SettingsUpdateDto};

/// Most outstanding background command tasks retained at once.
const MAX_TASKS: usize = 8;
/// Window after a drop during which a click is the drag's release, not a pick.
const CHART_CLICK_GUARD_NANOS: i64 = 250_000_000;

/// The Control Center popover window.
pub(super) struct ControlCenterWindow {
    page: Entity<HtmlDocument>,
    socket: PathBuf,
    ui: UiState,
    mode: ThemeMode,
    reduce_motion: bool,
    theme: Theme,
    focus: FocusHandle,
    subscriptions: Vec<Subscription>,
    tasks: Vec<Task<()>>,
    was_active: bool,
    chart_drag: Option<(usize, usize)>,
    chart_click_guard_nanos: i64,
    span_generation: u64,
    dismissed: BTreeSet<u64>,
}

impl std::fmt::Debug for ControlCenterWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlCenterWindow")
            .field("ui", &self.ui)
            .finish_non_exhaustive()
    }
}

fn dom_attr(cx: &App, page: &WeakEntity<HtmlDocument>, node: NodeId, name: &str) -> Option<String> {
    let page = page.upgrade()?;
    let handle = page.read(cx).handle();
    handle.read(cx, |doc| doc.attribute(node, name).ok().flatten())
}

fn on_click_state(
    weak: WeakEntity<ControlCenterWindow>,
    handler: impl Fn(&mut ControlCenterWindow, &Context<'_, ControlCenterWindow>) + 'static,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |_event: &DomEvent, _window, cx| {
        let _ = weak.update(cx, |state, cx| handler(state, cx));
    }
}

fn on_click_attr(
    weak: WeakEntity<ControlCenterWindow>,
    page: WeakEntity<HtmlDocument>,
    attr: &'static str,
    handler: impl Fn(&mut ControlCenterWindow, String, &Context<'_, ControlCenterWindow>) + 'static,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event: &DomEvent, _window, cx| {
        let Some(value) = dom_attr(cx, &page, event.current_target, attr) else {
            return;
        };
        let _ = weak.update(cx, |state, cx| handler(state, value, cx));
    }
}

fn chart_index(event: &DomEvent, cx: &App, page: &WeakEntity<HtmlDocument>) -> Option<usize> {
    dom_attr(cx, page, event.current_target, "data-index")?
        .parse::<usize>()
        .ok()
}

fn on_click_chart(
    weak: WeakEntity<ControlCenterWindow>,
    page: WeakEntity<HtmlDocument>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event: &DomEvent, _window, cx| {
        let Some(index) = chart_index(event, cx, &page) else {
            return;
        };
        let _ = weak.update(cx, |state, cx| {
            if client::now_nanos() <= state.chart_click_guard_nanos {
                state.chart_click_guard_nanos = 0;
                return;
            }
            state.select_bucket(index, cx);
        });
    }
}

fn on_drag_start_chart(
    weak: WeakEntity<ControlCenterWindow>,
    page: WeakEntity<HtmlDocument>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event: &DomEvent, _window, cx| {
        let Some(index) = chart_index(event, cx, &page) else {
            return;
        };
        let _ = weak.update(cx, |state, _cx| {
            state.chart_click_guard_nanos = 0;
            state.chart_drag = Some((index, index));
        });
    }
}

fn on_drag_over_chart(
    weak: WeakEntity<ControlCenterWindow>,
    page: WeakEntity<HtmlDocument>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event: &DomEvent, _window, cx| {
        let Some(index) = chart_index(event, cx, &page) else {
            return;
        };
        let _ = weak.update(cx, |state, _cx| {
            if let Some((start, _)) = state.chart_drag {
                state.chart_drag = Some((start, index));
            }
        });
    }
}

fn on_drop_chart(
    weak: WeakEntity<ControlCenterWindow>,
    page: WeakEntity<HtmlDocument>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event: &DomEvent, _window, cx| {
        let index = chart_index(event, cx, &page);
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
    }
}

fn bind_chart_handlers(
    page: &mut HtmlDocument,
    weak: &WeakEntity<ControlCenterWindow>,
    page_weak: &WeakEntity<HtmlDocument>,
    cx: &mut Context<'_, HtmlDocument>,
) -> Result<(), sparklemotion::adapters::secondary::engine::EngineError> {
    page.on_click(
        ".chart-hit",
        on_click_chart(weak.clone(), page_weak.clone()),
        cx,
    )?;
    page.on_drag_start(
        ".chart-hit",
        on_drag_start_chart(weak.clone(), page_weak.clone()),
        cx,
    )?;
    page.on_drag_over(
        ".chart-hit",
        on_drag_over_chart(weak.clone(), page_weak.clone()),
        cx,
    )?;
    page.on_drop(
        ".chart-hit",
        on_drop_chart(weak.clone(), page_weak.clone()),
        cx,
    )?;
    Ok(())
}

impl ControlCenterWindow {
    pub(super) fn new(
        page: Entity<HtmlDocument>,
        socket: PathBuf,
        mode: ThemeMode,
        reduce_motion: bool,
        theme: &Theme,
        cx: &Context<'_, Self>,
    ) -> Self {
        Self {
            page,
            socket,
            ui: UiState::initial(),
            mode,
            reduce_motion,
            theme: *theme,
            focus: cx.focus_handle(),
            subscriptions: Vec::new(),
            tasks: Vec::new(),
            was_active: false,
            chart_drag: None,
            chart_click_guard_nanos: 0,
            span_generation: 0,
            dismissed: BTreeSet::new(),
        }
    }

    fn bind_handlers(&mut self, cx: &mut Context<'_, Self>) -> Result<(), String> {
        let weak = cx.weak_entity();
        let page_weak = self.page.downgrade();
        self.page
            .update(cx, |page, cx| {
                page.on_click(
                    "#cc-filter",
                    on_click_state(weak.clone(), Self::toggle_filter),
                    cx,
                )?;
                page.on_click(
                    "#cc-sound",
                    on_click_state(weak.clone(), Self::toggle_sound),
                    cx,
                )?;
                page.on_click(
                    "#cc-blocklists",
                    on_click_state(weak.clone(), Self::toggle_blocklists),
                    cx,
                )?;
                page.on_click(
                    "#cc-denied-row",
                    {
                        let weak = weak.clone();
                        move |_event: &DomEvent, _window, cx| {
                            let _ = weak.update(cx, Self::toggle_denied);
                        }
                    },
                    cx,
                )?;
                page.on_click(
                    ".cc-profile-item",
                    on_click_attr(
                        weak.clone(),
                        page_weak.clone(),
                        "data-profile",
                        Self::switch_profile,
                    ),
                    cx,
                )?;
                page.on_click(
                    ".cc-allow-once",
                    on_click_attr(
                        weak.clone(),
                        page_weak.clone(),
                        "data-id",
                        |state, raw, cx| {
                            if let Ok(id) = raw.parse::<u64>() {
                                state.allow_denied(id, "once", cx);
                            }
                        },
                    ),
                    cx,
                )?;
                page.on_click(
                    ".cc-allow-always",
                    on_click_attr(
                        weak.clone(),
                        page_weak.clone(),
                        "data-id",
                        |state, raw, cx| {
                            if let Ok(id) = raw.parse::<u64>() {
                                state.allow_denied(id, "always", cx);
                            }
                        },
                    ),
                    cx,
                )?;
                Self::bind_footer_handlers(page, &weak, &page_weak, cx)?;
                bind_chart_handlers(page, &weak, &page_weak, cx)?;
                Ok::<(), sparklemotion::adapters::secondary::engine::EngineError>(())
            })
            .map_err(|error| error.to_string())?;
        let subscription = cx.subscribe(
            &self.page,
            |state: &mut Self, _, event: &DocumentEvent, cx| match event {
                DocumentEvent::Failed(message) | DocumentEvent::Warning(message) => {
                    state.ui.notice = Some(message.clone());
                    cx.notify();
                }
                DocumentEvent::ResourceFailed(error) => {
                    state.ui.notice = Some(error.to_string());
                    cx.notify();
                }
                _ => {}
            },
        );
        self.subscriptions.push(subscription);
        Ok(())
    }

    fn bind_footer_handlers(
        page: &mut HtmlDocument,
        weak: &WeakEntity<Self>,
        page_weak: &WeakEntity<HtmlDocument>,
        cx: &mut Context<'_, HtmlDocument>,
    ) -> Result<(), sparklemotion::adapters::secondary::engine::EngineError> {
        page.on_click(
            "#cc-retry",
            {
                let weak = weak.clone();
                move |_event: &DomEvent, _window, cx| {
                    let _ = weak.update(cx, Self::retry);
                }
            },
            cx,
        )?;
        page.on_click(
            ".cc-link",
            on_click_attr(
                weak.clone(),
                page_weak.clone(),
                "data-target",
                Self::open_window,
            ),
            cx,
        )?;
        Ok(())
    }

    fn retry(&mut self, cx: &mut Context<'_, Self>) {
        self.ui.notice = Some("Refreshing\u{2026}".into());
        self.render_page(cx);
        self.start_initial_load(cx);
    }

    fn start_initial_load(&mut self, cx: &Context<'_, Self>) {
        let socket = self.socket.clone();
        let task = cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let load = cx
                .background_spawn(async move { client::load_all(&socket) })
                .await;
            let _ = this.update(cx, |state, cx| state.apply_load(load, cx));
        });
        self.keep_task(task);
    }

    pub(super) fn apply_load(&mut self, load: InitialLoad, cx: &mut Context<'_, Self>) {
        let InitialLoad { agent, history } = load;
        let mut notice = history.note;
        match agent.snapshot {
            Ok(snapshot) => self.ui.snapshot = Some(snapshot),
            Err(error) => {
                self.ui.snapshot = None;
                if notice.is_none() {
                    notice = Some(error);
                }
            }
        }
        match agent.profiles {
            Ok(profiles) => self.ui.profiles = profiles.profiles,
            Err(error) => {
                if notice.is_none() {
                    notice = Some(error);
                }
            }
        }
        match agent.blocklists {
            Ok(blocklists) => self.ui.blocklists = blocklists.subscriptions,
            Err(error) => {
                if notice.is_none() {
                    notice = Some(error);
                }
            }
        }
        match agent.denied {
            Ok(list) => {
                let mut items = list.items;
                items.retain(|entry| !self.dismissed.contains(&entry.id));
                self.ui.denied = items;
            }
            Err(error) => {
                if notice.is_none() {
                    notice = Some(error);
                }
            }
        }
        self.ui.activity = history.activity;
        self.ui.apps = history.apps;
        self.ui.apps_note = None;
        self.ui.day = history.day;
        self.ui.span = history.span;
        self.span_generation = self.span_generation.wrapping_add(1);
        self.chart_drag = None;
        self.ui.notice = notice;
        self.render_page(cx);
    }

    fn render_page(&self, cx: &mut Context<'_, Self>) {
        let html = view::document(&self.ui, VERSION, self.mode, self.reduce_motion);
        let page = self.page.clone();
        if let Err(error) = page.update(cx, |doc, cx| doc.set_html(&html, cx)) {
            tracing::warn!(%error, "control center page update failed");
        }
        cx.notify();
    }

    pub(super) fn toggle_filter(&mut self, cx: &Context<'_, Self>) {
        let Some(snapshot) = self.ui.snapshot.as_ref() else {
            return;
        };
        let next_mode = filter_toggle(&snapshot.mode).next_mode;
        self.run_requests(
            vec![Request::SetMode {
                mode: next_mode.to_owned(),
            }],
            None,
            cx,
        );
    }

    pub(super) fn toggle_sound(&mut self, cx: &Context<'_, Self>) {
        let Some(snapshot) = self.ui.snapshot.as_ref() else {
            return;
        };
        let next = sound_toggle(snapshot.settings.sound_alerts).next;
        let settings = SettingsUpdateDto {
            sound_alerts: Some(next),
            ..SettingsUpdateDto::default()
        };
        let socket = self.socket.clone();
        let task = cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { client::send_settings(&socket, settings) })
                .await;
            let _ = this.update(cx, |state, cx| state.on_command(outcome, None, cx));
        });
        self.keep_task(task);
    }

    pub(super) fn toggle_blocklists(&mut self, cx: &Context<'_, Self>) {
        if self.ui.snapshot.is_none() {
            return;
        }
        let toggle = blocklist_toggle(&self.ui.blocklists);
        if toggle.disabled || toggle.plan.is_empty() {
            return;
        }
        let requests = toggle
            .plan
            .into_iter()
            .map(|change| Request::SetBlocklistEnabled {
                name: change.name,
                enabled: change.enabled,
            })
            .collect();
        self.run_requests(requests, None, cx);
    }

    fn switch_profile(&mut self, name: String, cx: &Context<'_, Self>) {
        if self.ui.snapshot.is_none() || name.is_empty() {
            return;
        }
        self.run_requests(vec![Request::SwitchProfile { name }], None, cx);
    }

    fn allow_denied(&mut self, id: u64, duration: &'static str, cx: &Context<'_, Self>) {
        if self.ui.snapshot.is_none() {
            return;
        }
        self.run_requests(
            vec![Request::AllowDenied {
                id,
                duration: duration.to_owned(),
            }],
            Some(id),
            cx,
        );
    }

    fn open_window(&mut self, target: String, cx: &Context<'_, Self>) {
        if self.ui.snapshot.is_none()
            || !matches!(target.as_str(), "monitor" | "rules" | "settings")
        {
            return;
        }
        let socket = self.socket.clone();
        let task = cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move {
                    client::send_requests(&socket, &[Request::OpenWindow { target }])
                })
                .await;
            let _ = this.update(cx, |state, cx| state.on_open_window(outcome, cx));
        });
        self.keep_task(task);
    }

    pub(super) fn toggle_denied(&mut self, cx: &mut Context<'_, Self>) {
        self.ui.denied_open = !self.ui.denied_open;
        self.render_page(cx);
    }

    fn run_requests(
        &mut self,
        requests: Vec<Request>,
        allowed_id: Option<u64>,
        cx: &Context<'_, Self>,
    ) {
        let socket = self.socket.clone();
        let task = cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { client::send_requests(&socket, &requests) })
                .await;
            let _ = this.update(cx, |state, cx| state.on_command(outcome, allowed_id, cx));
        });
        self.keep_task(task);
    }

    fn on_command(
        &mut self,
        outcome: Result<(), String>,
        allowed_id: Option<u64>,
        cx: &mut Context<'_, Self>,
    ) {
        match outcome {
            Ok(()) => {
                if let Some(id) = allowed_id {
                    self.dismissed.insert(id);
                    self.ui.denied.retain(|entry| entry.id != id);
                }
                self.ui.notice = None;
                self.render_page(cx);
                self.start_initial_load(cx);
            }
            Err(error) => {
                self.ui.notice = Some(error);
                self.render_page(cx);
            }
        }
    }

    fn on_open_window(&mut self, outcome: Result<(), String>, cx: &mut Context<'_, Self>) {
        match outcome {
            Ok(()) => self.ui.notice = None,
            Err(error) => self.ui.notice = Some(error),
        }
        self.render_page(cx);
    }

    fn span_and_bounds(&self, first: usize, last: usize) -> Option<((usize, usize), (i64, i64))> {
        let ActivityVm::Ready(data) = &self.ui.activity else {
            return None;
        };
        let span = clamp_span(data, first, last)?;
        let bounds = span_bounds(data, span.0, span.1)?;
        Some((span, bounds))
    }

    fn select_bucket(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        self.apply_span(index, index, cx);
    }

    fn apply_span(&mut self, first: usize, last: usize, cx: &mut Context<'_, Self>) {
        let Some((span, (since, until))) = self.span_and_bounds(first, last) else {
            return;
        };
        self.chart_drag = None;
        if self.ui.span == Some(span) && self.ui.apps_note.is_none() {
            return;
        }
        self.ui.span = Some(span);
        self.ui.apps.clear();
        self.ui.apps_note = None;
        self.span_generation = self.span_generation.wrapping_add(1);
        let generation = self.span_generation;
        self.render_page(cx);
        let task = cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { client::load_app_usage(since, until) })
                .await;
            let _ = this.update(cx, |state, cx| {
                state.apply_app_usage(generation, outcome, cx);
            });
        });
        self.keep_task(task);
    }

    fn apply_app_usage(
        &mut self,
        generation: u64,
        outcome: Result<Vec<AppRowVm>, String>,
        cx: &mut Context<'_, Self>,
    ) {
        if generation != self.span_generation {
            return;
        }
        match outcome {
            Ok(rows) => {
                self.ui.apps = rows;
                self.ui.apps_note = None;
            }
            Err(error) => {
                self.ui.apps.clear();
                self.ui.apps_note = Some(format!("app usage unavailable: {error}"));
            }
        }
        self.render_page(cx);
    }

    fn on_activation_change(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let active = window.is_window_active();
        if deactivation_closes(self.was_active, active) {
            window.remove_window();
            return;
        }
        self.was_active = active;
        cx.notify();
    }

    fn keep_task(&mut self, task: Task<()>) {
        self.tasks.retain(|existing| !existing.is_ready());
        if self.tasks.len() >= MAX_TASKS {
            drop(self.tasks.remove(0));
        }
        self.tasks.push(task);
    }
}

fn on_key_event(event: &KeyDownEvent, window: &mut Window) {
    if key_closes(&event.keystroke.key) {
        window.remove_window();
    }
}

impl Render for ControlCenterWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = self.theme;
        div()
            .id("control-center-root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_this, event: &KeyDownEvent, window, _cx| {
                on_key_event(event, window);
            }))
            .flex()
            .flex_col()
            .size_full()
            .bg(Hsla::from(theme.surface))
            .child(div().flex_1().min_h_0().min_w_0().child(self.page.clone()))
    }
}

/// Open the Control Center popover and start its background load.
///
/// # Errors
///
/// Returns `ControlCenterError` when the HTML document is refused or the window
/// cannot be opened.
pub(super) fn open(
    socket: &Path,
    mode: ThemeMode,
    reduce_motion: bool,
    theme: &Theme,
    cx: &mut App,
) -> Result<(), ControlCenterError> {
    let html = view::document(&UiState::initial(), VERSION, mode, reduce_motion);
    let page = HtmlDocument::new(&html, "", cx)
        .map_err(|error| ControlCenterError::Page(error.to_string()))?;
    let page = cx.new(|_| page);
    let root = cx.new(|cx| {
        ControlCenterWindow::new(page, socket.to_path_buf(), mode, reduce_motion, theme, cx)
    });
    root.update(cx, ControlCenterWindow::bind_handlers)
        .map_err(ControlCenterError::Page)?;
    let bounds = Bounds::centered(None, size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)), cx);
    let root_for_window = root.clone();
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some(APP_ID.to_owned()),
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title(WINDOW_TITLE);
            root_for_window.update(cx, |state, cx| {
                state.focus.focus(window, cx);
                state.was_active = window.is_window_active();
                let subscription = cx.observe_window_activation(window, |state, window, cx| {
                    state.on_activation_change(window, cx);
                });
                state.subscriptions.push(subscription);
                state.start_initial_load(cx);
            });
            root_for_window
        },
    )
    .map(drop)
    .map_err(|error| ControlCenterError::Window(error.to_string()))
}
