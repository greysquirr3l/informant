//! The Blocklists screen: a sparklemotion document view over the agent's
//! subscriptions.
//!
//! Mounting (T20): create the view from the monitor shell with
//! `cx.new(|cx| BlocklistsView::new(socket, cx))`, place the entity in a
//! `.min_w_0().min_h_0()` flex child, and forward the shell's palette and
//! motion preference with [`BlocklistsView::set_mode`] and
//! [`BlocklistsView::set_reduce_motion`]. Call [`BlocklistsView::reload`] when
//! the tab becomes visible.
//!
//! No I/O runs on the foreground thread: every request runs on
//! `cx.background_spawn` through the blocking [`AgentClient`], and only the
//! resulting view-model update touches the entity.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{
    App, Bounds, Context, Entity, Render, SharedString, Task, WeakEntity, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, size,
};
use sparklemotion::adapters::primary::document::{DocumentHandle, HtmlDocument};
use sparklemotion::domain::ids::NodeId;

use crate::adapters::secondary::agent_client::AgentClient;
use crate::application::blocklist_view::{BlocklistsVm, build};
use crate::application::ipc::{BlocklistsDto, NoArgs, Request, Response};

use super::assets::document;
use super::blocklists_html::body as page_body;
use super::error_text::describe_error;
use super::gallery::APP_ID;
use super::theme::{ThemeMode, detect_reduced_motion, detect_system};

/// Window title when run standalone.
pub const WINDOW_TITLE: &str = "Informant \u{2014} Blocklists";
/// Timeout for list and admin requests.
const UI_TIMEOUT: Duration = Duration::from_secs(10);
/// Refreshing downloads a remote list, so the reply can take minutes.
const CLIENT_REFRESH_TIMEOUT: Duration = Duration::from_secs(240);

/// Why the standalone Blocklists window could not open.
#[derive(Debug, thiserror::Error)]
pub enum BlocklistsError {
    /// No window could be opened (for example without a display).
    #[error("could not open the blocklists window: {0}")]
    Window(String),
}

/// A user action read from the document's data attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum UiAction {
    Toggle {
        name: String,
        enabled: bool,
    },
    Refresh {
        name: String,
    },
    Add {
        name: String,
        url: String,
        kind: String,
        refresh: String,
    },
}

impl UiAction {
    fn request(&self) -> Request {
        match self {
            Self::Toggle { name, enabled } => Request::SetBlocklistEnabled {
                name: name.clone(),
                enabled: *enabled,
            },
            Self::Refresh { name } => Request::RefreshBlocklist { name: name.clone() },
            Self::Add {
                name,
                url,
                kind,
                refresh,
            } => Request::AddBlocklist {
                name: name.clone(),
                url: url.clone(),
                kind: kind.clone(),
                refresh: refresh.clone(),
            },
        }
    }

    const fn timeout(&self) -> Duration {
        match self {
            Self::Refresh { .. } => CLIENT_REFRESH_TIMEOUT,
            _ => UI_TIMEOUT,
        }
    }

    fn pending_label(&self) -> String {
        match self {
            Self::Toggle { name, enabled } => {
                let verb = if *enabled { "Enabling" } else { "Disabling" };
                format!("{verb} {name}\u{2026}")
            }
            Self::Refresh { name } => format!("Refreshing {name}\u{2026}"),
            Self::Add { name, .. } => format!("Adding {name}\u{2026}"),
        }
    }

    fn done_label(&self) -> String {
        match self {
            Self::Toggle { name, enabled } => {
                let state = if *enabled { "enabled" } else { "disabled" };
                format!("{name} {state}")
            }
            Self::Refresh { name } => format!("Refreshed {name}"),
            Self::Add { name, .. } => format!("Added {name}"),
        }
    }
}

/// The `data-*` values of the clicked element.
#[derive(Debug, Default)]
struct ActionAttrs {
    action: Option<String>,
    name: Option<String>,
    enabled: Option<String>,
    url: Option<String>,
    kind: Option<String>,
    refresh: Option<String>,
}

impl ActionAttrs {
    fn into_action(self) -> Option<UiAction> {
        match self.action.as_deref()? {
            "toggle" => {
                let name = self.name?;
                let enabled = match self.enabled.as_deref()? {
                    "true" => true,
                    "false" => false,
                    _ => return None,
                };
                Some(UiAction::Toggle { name, enabled })
            }
            "refresh" => Some(UiAction::Refresh { name: self.name? }),
            "add" => Some(UiAction::Add {
                name: self.name?,
                url: self.url?,
                kind: self.kind?,
                refresh: self.refresh?,
            }),
            _ => None,
        }
    }
}

/// What one background round trip produced.
enum LoadOutcome {
    Loaded { dto: BlocklistsDto, status: String },
    Failed(String),
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

fn request_once(socket: &Path, request: &Request, timeout: Duration) -> Result<Response, String> {
    let mut client =
        AgentClient::connect_with_timeout(socket, timeout).map_err(|error| error.to_string())?;
    client.request(request).map_err(|error| error.to_string())
}

/// Status text for a `ListBlocklists` error reply, with the code shown once.
fn load_error_status(code: &str, message: &str) -> String {
    format!(
        "could not load blocklists: {}",
        describe_error(code, message)
    )
}

fn load(socket: &Path) -> LoadOutcome {
    match request_once(socket, &Request::ListBlocklists(NoArgs {}), UI_TIMEOUT) {
        Ok(Response::Blocklists(dto)) => LoadOutcome::Loaded {
            dto,
            status: String::new(),
        },
        Ok(Response::Error { code, message }) => {
            LoadOutcome::Failed(load_error_status(&code, &message))
        }
        Ok(other) => LoadOutcome::Failed(format!("unexpected reply: {other:?}")),
        Err(error) => LoadOutcome::Failed(format!("could not reach the agent: {error}")),
    }
}

fn act(socket: &Path, action: &UiAction) -> LoadOutcome {
    let done = match request_once(socket, &action.request(), action.timeout()) {
        Ok(Response::Ok) => action.done_label(),
        Ok(Response::Error { code, message }) => {
            return LoadOutcome::Failed(describe_error(&code, &message));
        }
        Ok(other) => return LoadOutcome::Failed(format!("unexpected reply: {other:?}")),
        Err(error) => return LoadOutcome::Failed(format!("could not reach the agent: {error}")),
    };
    match request_once(socket, &Request::ListBlocklists(NoArgs {}), UI_TIMEOUT) {
        Ok(Response::Blocklists(dto)) => LoadOutcome::Loaded { dto, status: done },
        Ok(other) => LoadOutcome::Failed(format!("{done}, but reloading failed: {other:?}")),
        Err(error) => LoadOutcome::Failed(format!("{done}, but reloading failed: {error}")),
    }
}

fn read_attr(cx: &App, handle: &DocumentHandle, node: NodeId, name: &str) -> Option<String> {
    handle.read(cx, |engine| engine.attribute(node, name).ok().flatten())
}

/// Reads the clicked element's data attributes and turns them into an action.
fn action_from_event(cx: &App, handle: &DocumentHandle, node: NodeId) -> Option<UiAction> {
    let read = |name: &str| read_attr(cx, handle, node, name);
    ActionAttrs {
        action: read("data-action"),
        name: read("data-name"),
        enabled: read("data-enabled"),
        url: read("data-url"),
        kind: read("data-kind"),
        refresh: read("data-refresh"),
    }
    .into_action()
}

fn build_page(
    weak: WeakEntity<BlocklistsView>,
    vm: &BlocklistsVm,
    status: &str,
    mode: ThemeMode,
    reduce_motion: bool,
    cx: &mut Context<'_, BlocklistsView>,
) -> Result<Entity<HtmlDocument>, String> {
    let html = document(&page_body(vm, status), mode, reduce_motion);
    let doc = HtmlDocument::new(&html, "", cx).map_err(|error| error.to_string())?;
    let handle = doc.handle();
    let page = cx.new(|_| doc);
    page.update(cx, |doc, cx| {
        doc.on_click(
            "[data-action]",
            move |event, _window, cx| {
                if let Some(action) = action_from_event(cx, &handle, event.current_target) {
                    let _ = weak.update(cx, |view, cx| view.perform(action, cx));
                }
            },
            cx,
        )
    })
    .map_err(|error| error.to_string())?;
    Ok(page)
}

/// The Blocklists screen as a mountable GPUI entity.
pub struct BlocklistsView {
    socket: PathBuf,
    page: Option<Entity<HtmlDocument>>,
    mode: ThemeMode,
    reduce_motion: bool,
    vm: BlocklistsVm,
    status: SharedString,
    busy: bool,
    task: Option<Task<()>>,
}

impl BlocklistsView {
    /// Build the view for the agent socket at `socket` and start loading the
    /// subscriptions. The palette starts from the environment
    /// (`INFORMANT_THEME`, `GTK_THEME`); call [`Self::set_mode`] and
    /// [`Self::set_reduce_motion`] when a host shell owns those choices.
    pub fn new(socket: PathBuf, cx: &mut Context<'_, Self>) -> Self {
        let mode = detect_system(|key| std::env::var(key).ok());
        let reduce_motion = detect_reduced_motion(|key| std::env::var(key).ok());
        let vm = BlocklistsVm::default();
        let mut status = SharedString::from("Loading blocklists\u{2026}");
        let weak = cx.weak_entity();
        let page = match build_page(weak, &vm, &status, mode, reduce_motion, cx) {
            Ok(page) => Some(page),
            Err(error) => {
                status = format!("could not load the blocklists page: {error}").into();
                None
            }
        };
        let mut view = Self {
            socket,
            page,
            mode,
            reduce_motion,
            vm,
            status,
            busy: false,
            task: None,
        };
        view.reload(cx);
        view
    }

    /// Switch between the dark and light palettes and repaint.
    pub fn set_mode(&mut self, mode: ThemeMode, cx: &mut Context<'_, Self>) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.rerender(cx);
        cx.notify();
    }

    /// Mirror the shell's reduced-motion preference into the document.
    pub fn set_reduce_motion(&mut self, on: bool, cx: &mut Context<'_, Self>) {
        if self.reduce_motion == on {
            return;
        }
        self.reduce_motion = on;
        self.rerender(cx);
        cx.notify();
    }

    /// Fetch the subscriptions and suggestions again. Ignored while another
    /// request is in flight.
    pub fn reload(&mut self, cx: &mut Context<'_, Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = "Loading blocklists\u{2026}".into();
        self.rerender(cx);
        cx.notify();
        let socket = self.socket.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx.background_spawn(async move { load(&socket) }).await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                view.apply(outcome, cx);
                cx.notify();
            });
        }));
    }

    fn perform(&mut self, action: UiAction, cx: &mut Context<'_, Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = action.pending_label().into();
        self.rerender(cx);
        cx.notify();
        let socket = self.socket.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { act(&socket, &action) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                view.apply(outcome, cx);
                cx.notify();
            });
        }));
    }

    fn apply(&mut self, outcome: LoadOutcome, cx: &mut Context<'_, Self>) {
        match outcome {
            LoadOutcome::Loaded { dto, status } => {
                self.vm = build(&dto, now_secs());
                self.status = status.into();
            }
            LoadOutcome::Failed(error) => {
                self.status = error.into();
            }
        }
        self.rerender(cx);
    }

    /// Replaces the document HTML. Handlers are registered by selector and
    /// survive `set_html`, so they are registered once in `build_page`.
    fn rerender(&mut self, cx: &mut Context<'_, Self>) {
        let Some(page) = self.page.clone() else {
            return;
        };
        let html = document(
            &page_body(&self.vm, &self.status),
            self.mode,
            self.reduce_motion,
        );
        if let Err(error) = page.update(cx, |doc, cx| doc.set_html(&html, cx)) {
            self.status = format!("could not update the blocklists page: {error}").into();
        }
    }
}

impl std::fmt::Debug for BlocklistsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlocklistsView")
            .field("socket", &self.socket)
            .field("mode", &self.mode)
            .field("reduce_motion", &self.reduce_motion)
            .field("busy", &self.busy)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl Render for BlocklistsView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<'_, Self>) -> impl IntoElement {
        match self.page.clone() {
            Some(page) => div().size_full().child(page),
            None => div().size_full().p_6().child(self.status.clone()),
        }
    }
}

/// Opens the Blocklists screen in its own window and blocks until it closes.
///
/// Used for development and visual checks; the shipped monitor mounts
/// [`BlocklistsView`] inside its shell (T20).
///
/// # Errors
///
/// Returns [`BlocklistsError::Window`] when no window can be opened (for
/// example without a display).
pub fn run_blocklists_window(socket: PathBuf) -> Result<(), BlocklistsError> {
    let failure: Rc<RefCell<Option<BlocklistsError>>> = Rc::new(RefCell::new(None));
    gpui_platform::application().run({
        let failure = Rc::clone(&failure);
        move |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(1000.0), px(760.0)), cx);
            let opened = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    app_id: Some(APP_ID.to_owned()),
                    ..Default::default()
                },
                |window, cx| {
                    window.set_window_title(WINDOW_TITLE);
                    let socket = socket.clone();
                    cx.new(|cx| BlocklistsView::new(socket, cx))
                },
            );
            if let Err(error) = opened {
                *failure.borrow_mut() = Some(BlocklistsError::Window(error.to_string()));
                return;
            }
            cx.activate(true);
        }
    });
    failure.borrow_mut().take().map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attrs(
        action: &str,
        name: Option<&str>,
        enabled: Option<&str>,
        url: Option<&str>,
        kind: Option<&str>,
        refresh: Option<&str>,
    ) -> ActionAttrs {
        ActionAttrs {
            action: Some(action.to_owned()),
            name: name.map(ToOwned::to_owned),
            enabled: enabled.map(ToOwned::to_owned),
            url: url.map(ToOwned::to_owned),
            kind: kind.map(ToOwned::to_owned),
            refresh: refresh.map(ToOwned::to_owned),
        }
    }

    #[test]
    fn window_identity_matches_the_desktop_file_convention() {
        assert_eq!(APP_ID, "io.github.greysquirr3l.informant.monitor");
        assert!(WINDOW_TITLE.starts_with("Informant"));
        let entry: fn(PathBuf) -> Result<(), BlocklistsError> = run_blocklists_window;
        let _ = entry;
    }

    #[test]
    fn view_api_is_reachable() {
        let _ = BlocklistsView::new;
        let _ = BlocklistsView::reload;
        let _ = BlocklistsView::set_mode;
        let _ = BlocklistsView::set_reduce_motion;
    }

    #[test]
    fn actions_parse_from_document_attributes() {
        assert_eq!(
            attrs("toggle", Some("My-List"), Some("true"), None, None, None).into_action(),
            Some(UiAction::Toggle {
                name: "My-List".into(),
                enabled: true,
            })
        );
        assert_eq!(
            attrs("toggle", Some("My-List"), Some("false"), None, None, None).into_action(),
            Some(UiAction::Toggle {
                name: "My-List".into(),
                enabled: false,
            })
        );
        assert_eq!(
            attrs("toggle", Some("My-List"), Some("maybe"), None, None, None).into_action(),
            None
        );
        assert_eq!(
            attrs("toggle", None, Some("true"), None, None, None).into_action(),
            None
        );
        assert_eq!(
            attrs("refresh", Some("My-List"), None, None, None, None).into_action(),
            Some(UiAction::Refresh {
                name: "My-List".into(),
            })
        );
        let add = attrs(
            "add",
            Some("Suggested"),
            None,
            Some("https://example.com/s.txt"),
            Some("hosts"),
            Some("daily"),
        )
        .into_action();
        assert_eq!(
            add,
            Some(UiAction::Add {
                name: "Suggested".into(),
                url: "https://example.com/s.txt".into(),
                kind: "hosts".into(),
                refresh: "daily".into(),
            })
        );
        assert_eq!(
            attrs(
                "add",
                Some("Suggested"),
                None,
                None,
                Some("hosts"),
                Some("daily")
            )
            .into_action(),
            None
        );
        assert_eq!(
            attrs("delete", Some("My-List"), None, None, None, None).into_action(),
            None
        );
    }

    #[test]
    fn actions_map_to_wire_requests_and_labels() {
        let toggle = UiAction::Toggle {
            name: "My-List".into(),
            enabled: true,
        };
        assert_eq!(
            toggle.request(),
            Request::SetBlocklistEnabled {
                name: "My-List".into(),
                enabled: true,
            }
        );
        assert_eq!(toggle.timeout(), UI_TIMEOUT);
        assert_eq!(toggle.pending_label(), "Enabling My-List\u{2026}");
        assert_eq!(toggle.done_label(), "My-List enabled");

        let refresh = UiAction::Refresh {
            name: "My-List".into(),
        };
        assert_eq!(
            refresh.request(),
            Request::RefreshBlocklist {
                name: "My-List".into(),
            }
        );
        assert_eq!(refresh.timeout(), CLIENT_REFRESH_TIMEOUT);
        assert_eq!(refresh.pending_label(), "Refreshing My-List\u{2026}");
        assert_eq!(refresh.done_label(), "Refreshed My-List");

        let add = UiAction::Add {
            name: "Suggested".into(),
            url: "https://example.com/s.txt".into(),
            kind: "hosts".into(),
            refresh: "daily".into(),
        };
        assert_eq!(
            add.request(),
            Request::AddBlocklist {
                name: "Suggested".into(),
                url: "https://example.com/s.txt".into(),
                kind: "hosts".into(),
                refresh: "daily".into(),
            }
        );
        assert_eq!(add.timeout(), UI_TIMEOUT);
        assert_eq!(add.pending_label(), "Adding Suggested\u{2026}");
        assert_eq!(add.done_label(), "Added Suggested");
    }

    #[test]
    fn error_status_does_not_double_the_code_prefix() {
        let vm = BlocklistsVm {
            rows: Vec::new(),
            suggestions: Vec::new(),
            summary: "0 of 0 lists, 0 total entries".into(),
        };
        let load_status = load_error_status("unavailable", "unavailable: daemon offline");
        assert_eq!(
            load_status,
            "could not load blocklists: unavailable: daemon offline"
        );
        let html = page_body(&vm, &load_status);
        assert!(html.contains("could not load blocklists: unavailable: daemon offline"));
        assert!(!html.contains("unavailable: unavailable:"));
        assert_eq!(html.matches("unavailable:").count(), 1);

        let act_status = describe_error("unavailable", "unavailable: daemon offline");
        assert_eq!(act_status, "unavailable: daemon offline");
        let html = page_body(&vm, &act_status);
        assert!(html.contains("unavailable: daemon offline"));
        assert!(!html.contains("unavailable: unavailable:"));
        assert_eq!(html.matches("unavailable:").count(), 1);
    }
}
