//! The prompt window entity: GPUI shell around the prompt document, keyboard
//! handling, and the background IPC tasks that answer or follow the prompt.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    App, AppContext as _, Bounds, Context, Entity, FocusHandle, Hsla, KeyDownEvent, Render,
    Subscription, Task, WeakEntity, Window, WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use sparklemotion::adapters::primary::document::{DocumentEvent, DomEvent, HtmlDocument};
use sparklemotion::domain::ids::NodeId;

use super::client::{self, AnswerOutcome, FetchOutcome};
use super::view::{self, PromptUiState};
use super::{APP_ID, PromptError, WINDOW_HEIGHT, WINDOW_WIDTH, window_title};
use crate::adapters::primary::gui::theme::{Theme, ThemeMode};
use crate::application::ipc::PendingDto;
use crate::application::prompt_wire::{answer_request, scope_from_wire};
use crate::domain::prompt::{PromptId, PromptView};
use crate::domain::rule::RuleScope;
use crate::domain::value::{RuleDuration, Verdict};

/// How often the window asks the agent whether the prompt is still open.
const POLL_INTERVAL: Duration = Duration::from_millis(700);
/// Most outstanding answer/switch tasks retained at once.
const MAX_TASKS: usize = 8;

/// The prompt card window.
pub(super) struct PromptWindow {
    page: Entity<HtmlDocument>,
    view: Box<PromptView>,
    ui: PromptUiState,
    pending: Vec<PendingDto>,
    socket: PathBuf,
    mode: ThemeMode,
    reduce_motion: bool,
    theme: Theme,
    focus: FocusHandle,
    subscriptions: Vec<Subscription>,
    tasks: Vec<Task<()>>,
    poll_task: Option<Task<()>>,
    switch_target: Option<PromptId>,
    sending: bool,
}

impl std::fmt::Debug for PromptWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromptWindow")
            .field("view", &self.view)
            .finish_non_exhaustive()
    }
}

fn scope_handler(
    weak: WeakEntity<PromptWindow>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event, _window, cx| {
        let node = event.current_target;
        let _ = weak.update(cx, |state, cx| state.on_scope_node(node, cx));
    }
}

fn duration_handler(
    weak: WeakEntity<PromptWindow>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event, _window, cx| {
        let node = event.current_target;
        let _ = weak.update(cx, |state, cx| state.on_duration_node(node, cx));
    }
}

fn pending_handler(
    weak: WeakEntity<PromptWindow>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event, window, cx| {
        let node = event.current_target;
        let _ = weak.update(cx, |state, cx| state.on_pending_node(node, window, cx));
    }
}

fn info_handler(
    weak: WeakEntity<PromptWindow>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |_event, _window, cx| {
        let _ = weak.update(cx, PromptWindow::toggle_details);
    }
}

fn answer_handler(
    weak: WeakEntity<PromptWindow>,
    verdict: Verdict,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |_event, window, cx| {
        let _ = weak.update(cx, |state, cx| state.answer(verdict, window, cx));
    }
}

impl PromptWindow {
    pub(super) fn new(
        page: Entity<HtmlDocument>,
        view: Box<PromptView>,
        socket: PathBuf,
        mode: ThemeMode,
        reduce_motion: bool,
        theme: &Theme,
        cx: &Context<'_, Self>,
    ) -> Self {
        let ui = PromptUiState::initial(&view);
        Self {
            page,
            view,
            ui,
            pending: Vec::new(),
            socket,
            mode,
            reduce_motion,
            theme: *theme,
            focus: cx.focus_handle(),
            subscriptions: Vec::new(),
            tasks: Vec::new(),
            poll_task: None,
            switch_target: None,
            sending: false,
        }
    }

    fn bind_handlers(&mut self, cx: &mut Context<'_, Self>) -> Result<(), String> {
        let weak = cx.weak_entity();
        self.page
            .update(cx, |page, cx| {
                page.on_click(".p-scope", scope_handler(weak.clone()), cx)?;
                page.on_click(".p-scope-item", scope_handler(weak.clone()), cx)?;
                page.on_click(".p-duration-item", duration_handler(weak.clone()), cx)?;
                page.on_click(".p-pending-item", pending_handler(weak.clone()), cx)?;
                page.on_click("#p-info", info_handler(weak.clone()), cx)?;
                page.on_click("#deny-btn", answer_handler(weak.clone(), Verdict::Deny), cx)?;
                page.on_click("#allow-btn", answer_handler(weak, Verdict::Allow), cx)?;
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

    pub(super) fn start_polling(&mut self, window: &Window, cx: &Context<'_, Self>) {
        if self.poll_task.is_some() {
            return;
        }
        let socket = self.socket.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let Ok(id) = this.update(cx, |state, _| state.view.id) else {
                    return;
                };
                let socket_for_fetch = socket.clone();
                let outcome = cx
                    .background_spawn(async move { client::fetch_prompt(&socket_for_fetch, id) })
                    .await;
                let alive = this.update_in(cx, |state, window, cx| {
                    state.on_poll(id, outcome, window, cx);
                });
                if alive.is_err() {
                    return;
                }
            }
        });
        self.poll_task = Some(task);
    }

    fn node_attr(&self, cx: &App, node: NodeId, name: &str) -> Option<String> {
        let handle = self.page.read(cx).handle();
        handle.read(cx, |doc| doc.attribute(node, name).ok().flatten())
    }

    fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        let doc = view::document(
            &self.view,
            &self.ui,
            &self.pending,
            self.mode,
            self.reduce_motion,
        );
        let result = self.page.update(cx, |page, cx| page.set_html(&doc, cx));
        if let Err(error) = result {
            self.ui.notice = Some(error.to_string());
        }
        cx.notify();
    }

    fn on_scope_node(&mut self, node: NodeId, cx: &mut Context<'_, Self>) {
        let Some(wire) = self.node_attr(cx, node, "data-scope") else {
            return;
        };
        let Some(scope) = scope_from_wire(&wire) else {
            return;
        };
        if self.ui.selected_scope != scope {
            self.ui.selected_scope = scope;
            self.refresh(cx);
        }
    }

    fn on_duration_node(&mut self, node: NodeId, cx: &mut Context<'_, Self>) {
        let Some(wire) = self.node_attr(cx, node, "data-duration") else {
            return;
        };
        let Ok(duration) = wire.parse::<RuleDuration>() else {
            return;
        };
        if self.ui.selected_duration != duration {
            self.ui.selected_duration = duration;
            self.refresh(cx);
        }
    }

    fn on_pending_node(&mut self, node: NodeId, window: &Window, cx: &Context<'_, Self>) {
        let Some(wire) = self.node_attr(cx, node, "data-prompt-id") else {
            return;
        };
        let Ok(raw) = wire.parse::<u64>() else {
            return;
        };
        let id = PromptId(raw);
        self.switch_prompt(id, window, cx);
    }

    /// Flips the Details panel and re-renders the card.
    pub(super) fn toggle_details(&mut self, cx: &mut Context<'_, Self>) {
        self.ui.details_open = !self.ui.details_open;
        self.refresh(cx);
    }

    /// Starts one switch to `id`. Returns `false` when `id` is already shown
    /// or a request for it is still in flight, so a repeated click is a no-op.
    pub(super) fn begin_switch(&mut self, id: PromptId) -> bool {
        if id == self.view.id || self.switch_target == Some(id) {
            return false;
        }
        self.switch_target = Some(id);
        true
    }

    fn switch_prompt(&mut self, id: PromptId, window: &Window, cx: &Context<'_, Self>) {
        if !self.begin_switch(id) {
            return;
        }
        let socket = self.socket.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let socket_for_fetch = socket.clone();
            let outcome = cx
                .background_spawn(async move { client::fetch_prompt(&socket_for_fetch, id) })
                .await;
            let _ = this.update_in(cx, |state, window, cx| {
                state.on_switched(id, outcome, window, cx);
            });
        });
        self.push_task(task);
    }

    /// Applies the outcome of a switch fetch. A response for a target that is
    /// no longer the in-flight one, or carrying another prompt's view, is
    /// discarded.
    pub(super) fn on_switched(
        &mut self,
        id: PromptId,
        outcome: FetchOutcome,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.switch_target != Some(id) {
            return;
        }
        self.switch_target = None;
        match outcome {
            FetchOutcome::Found { view, pending } => {
                if view.id != id {
                    return;
                }
                *self.view = view;
                self.ui = PromptUiState::initial(&self.view);
                if let Some(pending) = pending {
                    self.pending = pending;
                }
                window.set_window_title(&window_title(&self.view));
                self.refresh(cx);
            }
            FetchOutcome::Missing => {
                self.ui.notice = Some("prompt is no longer open".to_owned());
                self.refresh(cx);
            }
            FetchOutcome::Failed(message) => {
                self.ui.notice = Some(message);
                self.refresh(cx);
            }
        }
    }

    fn on_poll(
        &mut self,
        id: PromptId,
        outcome: FetchOutcome,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if id != self.view.id {
            return;
        }
        match outcome {
            FetchOutcome::Missing => window.remove_window(),
            FetchOutcome::Failed(_) => {}
            FetchOutcome::Found { view, pending } => {
                if view.status_line.is_some() {
                    window.remove_window();
                    return;
                }
                let pending_changed = pending
                    .as_ref()
                    .is_some_and(|pending| pending != &self.pending);
                if let Some(pending) = pending {
                    self.pending = pending;
                }
                self.ui.notice = None;
                if view != *self.view {
                    let app_changed = view.app_name != self.view.app_name;
                    *self.view = view;
                    self.ui.reconcile(&self.view);
                    if app_changed {
                        window.set_window_title(&window_title(&self.view));
                    }
                    self.refresh(cx);
                } else if pending_changed {
                    self.refresh(cx);
                }
            }
        }
    }

    fn answer(&mut self, verdict: Verdict, window: &Window, cx: &Context<'_, Self>) {
        if self.sending {
            return;
        }
        self.sending = true;
        let request = answer_request(
            self.view.id,
            self.ui.selected_scope,
            verdict,
            self.ui.selected_duration,
        );
        let socket = self.socket.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { client::send_answer(&socket, &request) })
                .await;
            let _ = this.update_in(cx, |state, window, cx| {
                state.on_answer(outcome, window, cx);
            });
        });
        self.push_task(task);
    }

    fn on_answer(
        &mut self,
        outcome: AnswerOutcome,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.sending = false;
        match outcome {
            AnswerOutcome::Accepted | AnswerOutcome::ResolvedElsewhere => {
                window.remove_window();
            }
            AnswerOutcome::Failed(message) => {
                self.ui.notice = Some(message);
                self.refresh(cx);
            }
        }
    }

    fn select_scope(&mut self, scope: RuleScope, cx: &mut Context<'_, Self>) {
        if self.ui.selected_scope != scope {
            self.ui.selected_scope = scope;
            self.refresh(cx);
        }
    }

    fn on_key_event(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match view::key_action(&event.keystroke.key) {
            Some(view::KeyAction::Allow) => self.answer(Verdict::Allow, window, cx),
            Some(view::KeyAction::Deny) => self.answer(Verdict::Deny, window, cx),
            Some(view::KeyAction::Close) => window.remove_window(),
            Some(view::KeyAction::Scope(digit)) => {
                if let Some(scope) = view::scope_for_digit(&self.view, digit) {
                    self.select_scope(scope, cx);
                }
            }
            None => {}
        }
    }

    #[cfg(test)]
    pub(super) fn view(&self) -> &PromptView {
        &self.view
    }

    fn push_task(&mut self, task: Task<()>) {
        self.tasks.retain(|existing| !existing.is_ready());
        if self.tasks.len() >= MAX_TASKS {
            drop(self.tasks.remove(0));
        }
        self.tasks.push(task);
    }
}

impl Render for PromptWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = self.theme;
        div()
            .id("prompt-root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.on_key_event(event, window, cx);
            }))
            .flex()
            .flex_col()
            .size_full()
            .bg(Hsla::from(theme.surface))
            .child(div().flex_1().min_h_0().min_w_0().child(self.page.clone()))
    }
}

/// Open the window for an already fetched prompt view.
///
/// # Errors
///
/// Returns `PromptError` when the HTML document is refused or the window cannot
/// be opened.
pub(super) fn open(
    view: Box<PromptView>,
    socket: &Path,
    mode: ThemeMode,
    reduce_motion: bool,
    theme: &Theme,
    cx: &mut App,
) -> Result<(), PromptError> {
    let ui = PromptUiState::initial(&view);
    let html = view::document(&view, &ui, &[], mode, reduce_motion);
    let page =
        HtmlDocument::new(&html, "", cx).map_err(|error| PromptError::Page(error.to_string()))?;
    let page = cx.new(|_| page);
    let root = cx.new(|cx| {
        PromptWindow::new(
            page,
            view,
            socket.to_path_buf(),
            mode,
            reduce_motion,
            theme,
            cx,
        )
    });
    root.update(cx, PromptWindow::bind_handlers)
        .map_err(PromptError::Page)?;
    let title = window_title(&root.read(cx).view);
    let bounds = Bounds::centered(None, size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)), cx);
    let root_for_window = root.clone();
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some(APP_ID.to_owned()),
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title(&title);
            root_for_window.update(cx, |state, cx| {
                state.start_polling(window, cx);
                state.focus.focus(window, cx);
            });
            root_for_window
        },
    )
    .map(drop)
    .map_err(|error| PromptError::Window(error.to_string()))
}
