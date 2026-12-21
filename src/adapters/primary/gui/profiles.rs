//! The Profiles screen: a sparklemotion document view over the agent's
//! profiles, network bindings and the opt-in auto-switch setting.
//!
//! Profiles live in the agent (`profiles.toml`); this view only lists them,
//! switches, edits rule membership, manages network bindings and toggles
//! auto-switch over the local IPC client. Every reply reloads the profile
//! DTO from the agent, so the agent's copy stays the source of truth.
//!
//! No I/O runs on the foreground thread: every request runs on
//! `cx.background_spawn` through the blocking [`AgentClient`], and only the
//! resulting view-model update touches the entity.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{App, Context, Entity, Render, SharedString, Task, WeakEntity, Window, div, prelude::*};
use sparklemotion::adapters::primary::document::{DocumentHandle, DomEventKind, HtmlDocument};
use sparklemotion::domain::ids::NodeId;

use crate::adapters::secondary::agent_client::AgentClient;
use crate::application::ipc::{NoArgs, ProfilesDto, Request, Response, RuleDto};
use crate::application::profile_view::{
    self, ProfileEditorVm, ProfilesVm, editor_vm, selected_rules,
};
use crate::domain::profile::ProfileName;

use super::assets::document;
use super::profiles_html::body as page_body;
use super::theme::{ThemeMode, detect_reduced_motion, detect_system};

/// Timeout for one profile request round trip.
const UI_TIMEOUT: Duration = Duration::from_secs(10);

/// A user action read from the document's data attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum UiAction {
    NewProfile,
    EditProfile { name: String },
    SwitchProfile { name: String },
    DeleteProfile { name: String },
    ToggleAuto { enabled: bool },
    RemoveBinding { connection_id: String },
    ToggleRule { index: usize },
    EditorCancel,
}

impl UiAction {
    fn request(&self) -> Option<Request> {
        match self {
            Self::SwitchProfile { name } => Some(Request::SwitchProfile { name: name.clone() }),
            Self::DeleteProfile { name } => Some(Request::DeleteProfile { name: name.clone() }),
            Self::ToggleAuto { enabled } => Some(Request::SetAutoSwitch { enabled: *enabled }),
            Self::RemoveBinding { connection_id } => Some(Request::RemoveNetworkBinding {
                connection_id: connection_id.clone(),
            }),
            Self::NewProfile
            | Self::EditProfile { .. }
            | Self::ToggleRule { .. }
            | Self::EditorCancel => None,
        }
    }

    fn pending_label(&self) -> String {
        match self {
            Self::SwitchProfile { name } => format!("Switching to {name}\u{2026}"),
            Self::DeleteProfile { name } => format!("Deleting {name}\u{2026}"),
            Self::ToggleAuto { enabled: true } => "Turning auto-switch on\u{2026}".to_owned(),
            Self::ToggleAuto { enabled: false } => "Turning auto-switch off\u{2026}".to_owned(),
            Self::RemoveBinding { connection_id } => {
                format!("Removing binding for {connection_id}\u{2026}")
            }
            _ => String::new(),
        }
    }

    fn done_label(&self) -> String {
        match self {
            Self::SwitchProfile { name } => format!("Switched to {name}"),
            Self::DeleteProfile { name } => format!("Deleted {name}"),
            Self::ToggleAuto { enabled: true } => "Auto-switch on".to_owned(),
            Self::ToggleAuto { enabled: false } => "Auto-switch off".to_owned(),
            Self::RemoveBinding { connection_id } => {
                format!("Removed binding for {connection_id}")
            }
            _ => String::new(),
        }
    }
}

/// The `data-*` values of the clicked element.
#[derive(Debug, Default)]
struct ActionAttrs {
    action: Option<String>,
    name: Option<String>,
    enabled: Option<String>,
    connection_id: Option<String>,
    index: Option<String>,
}

impl ActionAttrs {
    fn into_action(self) -> Option<UiAction> {
        match self.action.as_deref()? {
            "new-profile" => Some(UiAction::NewProfile),
            "edit-profile" => Some(UiAction::EditProfile { name: self.name? }),
            "switch-profile" => Some(UiAction::SwitchProfile { name: self.name? }),
            "delete-profile" => Some(UiAction::DeleteProfile { name: self.name? }),
            "toggle-auto" => {
                let enabled = match self.enabled.as_deref()? {
                    "true" => true,
                    "false" => false,
                    _ => return None,
                };
                Some(UiAction::ToggleAuto { enabled })
            }
            "remove-binding" => Some(UiAction::RemoveBinding {
                connection_id: self.connection_id?,
            }),
            "toggle-rule" => Some(UiAction::ToggleRule {
                index: self.index?.parse().ok()?,
            }),
            "editor-cancel" => Some(UiAction::EditorCancel),
            _ => None,
        }
    }
}

/// Data reloaded from the agent after a load or mutation.
struct LoadedData {
    dto: ProfilesDto,
    rules: Vec<RuleDto>,
}

/// What one background load produced.
enum LoadOutcome {
    Loaded { data: LoadedData, status: String },
    Failed(String),
}

/// What one background mutation produced.
struct ActOutcome {
    reply: Result<String, String>,
    reload: Option<Result<LoadedData, String>>,
}

/// Formats an error reply's code and message once. The agent's error
/// message already carries the code for some variants (thiserror renders
/// `Unavailable` as `unavailable: <reason>`), so the code is not repeated.
fn describe_error(code: &str, message: &str) -> String {
    let prefix = format!("{code}: ");
    if message.starts_with(&prefix) {
        message.to_owned()
    } else {
        format!("{prefix}{message}")
    }
}

/// Why the page could not render a reply.
fn describe_reply(reply: Response) -> String {
    match reply {
        Response::Error { code, message } => describe_error(&code, &message),
        other => format!("unexpected reply: {other:?}"),
    }
}

fn request_once(socket: &Path, request: &Request, timeout: Duration) -> Result<Response, String> {
    let mut client =
        AgentClient::connect_with_timeout(socket, timeout).map_err(|error| error.to_string())?;
    client.request(request).map_err(|error| error.to_string())
}

fn fetch(socket: &Path) -> Result<LoadedData, String> {
    let dto = match request_once(socket, &Request::ListProfiles(NoArgs {}), UI_TIMEOUT)? {
        Response::Profiles(dto) => dto,
        other => return Err(describe_reply(other)),
    };
    let rules = match request_once(socket, &Request::list_rules(), UI_TIMEOUT) {
        Ok(Response::Rules(list)) => list.rules,
        _ => Vec::new(),
    };
    Ok(LoadedData { dto, rules })
}

fn load(socket: &Path) -> LoadOutcome {
    match fetch(socket) {
        Ok(data) => LoadOutcome::Loaded {
            data,
            status: String::new(),
        },
        Err(error) => LoadOutcome::Failed(format!("could not load profiles: {error}")),
    }
}

fn act(socket: &Path, request: &Request, done: &str) -> ActOutcome {
    let reply = match request_once(socket, request, UI_TIMEOUT) {
        Ok(Response::Ok) => Ok(done.to_owned()),
        Ok(Response::Error { code, message }) => Err(describe_error(&code, &message)),
        Ok(other) => Err(format!("unexpected reply: {other:?}")),
        Err(error) => Err(format!("could not reach the agent: {error}")),
    };
    let reload = reply.as_ref().ok().map(|_| fetch(socket));
    ActOutcome { reply, reload }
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
        connection_id: read("data-connection-id"),
        index: read("data-index"),
    }
    .into_action()
}

/// Whether `selector` is in the live document and has its `open` attribute.
/// `None` when the document does not hold that element at all.
fn dialog_open(cx: &App, handle: &DocumentHandle, selector: &str) -> Option<bool> {
    let node = handle.query_selector(cx, selector).ok().flatten()?;
    Some(
        handle
            .read(cx, |doc| doc.attribute(node, "open").ok().flatten())
            .is_some(),
    )
}

fn build_page(
    weak: WeakEntity<ProfilesView>,
    html: &str,
    mode: ThemeMode,
    reduce_motion: bool,
    cx: &mut Context<'_, ProfilesView>,
) -> Result<Entity<HtmlDocument>, String> {
    let full = document(html, mode, reduce_motion);
    let doc = HtmlDocument::new(&full, "", cx).map_err(|error| error.to_string())?;
    let handle = doc.handle();
    let page = cx.new(|_| doc);
    page.update(cx, |doc, cx| wire_document(doc, &handle, weak, cx))?;
    Ok(page)
}

fn wire_document(
    doc: &mut HtmlDocument,
    handle: &DocumentHandle,
    weak: WeakEntity<ProfilesView>,
    cx: &mut Context<'_, HtmlDocument>,
) -> Result<(), String> {
    {
        let (handle, weak) = (handle.clone(), weak.clone());
        doc.on_click(
            "[data-action]",
            move |event, _window, cx| {
                if let Some(action) = action_from_event(cx, &handle, event.current_target) {
                    let _ = weak.update(cx, |view, cx| view.perform(action, cx));
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let weak = weak.clone();
        doc.on_submit(
            "form#profile-editor-form",
            move |event, _window, cx| {
                if let DomEventKind::Submit { values } = &event.kind {
                    let values = values.clone();
                    let _ = weak.update(cx, |view, cx| view.submit_editor(&values, cx));
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let weak = weak;
        doc.on_submit(
            "form#binding-form",
            move |event, _window, cx| {
                if let DomEventKind::Submit { values } = &event.kind {
                    let values = values.clone();
                    let _ = weak.update(cx, |view, cx| view.submit_binding(&values, cx));
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Editor dialog state held outside the document so a rerender keeps it.
struct EditorState {
    name: String,
    editing: bool,
    selected: BTreeSet<String>,
    error: String,
    pending: bool,
}

impl EditorState {
    fn vm(&self, rules: &[RuleDto]) -> ProfileEditorVm {
        editor_vm(
            &self.name,
            self.editing,
            &self.selected,
            rules,
            &self.error,
            self.pending,
        )
    }
}

/// The Profiles screen as a mountable GPUI entity.
pub struct ProfilesView {
    socket: PathBuf,
    page: Option<Entity<HtmlDocument>>,
    mode: ThemeMode,
    reduce_motion: bool,
    dto: ProfilesDto,
    rules: Vec<RuleDto>,
    status: SharedString,
    busy: bool,
    editor: Option<EditorState>,
    /// Whether the modelled editor dialog is already shown in the live
    /// document, so a closed dialog can be told apart from a new one.
    editor_shown: bool,
    task: Option<Task<()>>,
}

impl ProfilesView {
    /// Build the view for the agent socket at `socket` and start loading the
    /// profiles. The palette starts from the environment
    /// (`INFORMANT_THEME`, `GTK_THEME`); call [`Self::set_mode`] and
    /// [`Self::set_reduce_motion`] when a host shell owns those choices.
    pub fn new(socket: PathBuf, cx: &mut Context<'_, Self>) -> Self {
        let mode = detect_system(|key| std::env::var(key).ok());
        let reduce_motion = detect_reduced_motion(|key| std::env::var(key).ok());
        let dto = ProfilesDto::default();
        let rules = Vec::new();
        let mut status = SharedString::from("Loading profiles\u{2026}");
        let vm = profile_view::build(&dto);
        let html = page_body(&vm, None, &status);
        let weak = cx.weak_entity();
        let page = match build_page(weak, &html, mode, reduce_motion, cx) {
            Ok(page) => Some(page),
            Err(error) => {
                status = format!("could not load the profiles page: {error}").into();
                None
            }
        };
        let mut view = Self {
            socket,
            page,
            mode,
            reduce_motion,
            dto,
            rules,
            status,
            busy: false,
            editor: None,
            editor_shown: false,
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

    /// Fetch profiles and bindings again. Ignored while a request is in
    /// flight.
    pub fn reload(&mut self, cx: &mut Context<'_, Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = "Loading profiles\u{2026}".into();
        self.rerender(cx);
        cx.notify();
        let socket = self.socket.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx.background_spawn(async move { load(&socket) }).await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                view.apply_load(outcome, cx);
                cx.notify();
            });
        }));
    }

    fn vm(&self) -> ProfilesVm {
        profile_view::build(&self.dto)
    }

    fn page_html(&self) -> String {
        let vm = self.vm();
        let editor = self.editor.as_ref().map(|state| state.vm(&self.rules));
        page_body(&vm, editor.as_ref(), &self.status)
    }

    /// Replaces the document HTML and reopens the editor dialog, if one is
    /// open. Handlers are registered by selector and survive `set_html`.
    /// Escape closes the native dialog in the engine without a click, so the
    /// editor state is cleared here rather than reopening a dismissed dialog.
    fn rerender(&mut self, cx: &mut Context<'_, Self>) {
        let Some(page) = self.page.clone() else {
            return;
        };
        if self.editor.is_some()
            && self.editor_shown
            && dialog_open(cx, &page.read(cx).handle(), "#profile-editor") != Some(true)
        {
            self.editor = None;
            self.editor_shown = false;
        }
        let html = document(&self.page_html(), self.mode, self.reduce_motion);
        let reopen = self.editor.is_some();
        let result = page.update(cx, |doc, cx| -> Result<(), String> {
            doc.set_html(&html, cx).map_err(|error| error.to_string())?;
            if reopen {
                let handle = doc.handle();
                let node = handle
                    .query_selector(cx, "#profile-editor")
                    .map_err(|error| error.to_string())?;
                if let Some(node) = node {
                    doc.show_modal(node, cx)
                        .map_err(|error| error.to_string())?;
                }
            }
            Ok(())
        });
        match result {
            Ok(()) => self.editor_shown = reopen,
            Err(error) => {
                self.status = format!("could not update the profiles page: {error}").into();
            }
        }
    }

    fn perform(&mut self, action: UiAction, cx: &mut Context<'_, Self>) {
        match action {
            UiAction::EditorCancel => self.close_editor(cx),
            UiAction::NewProfile => self.open_new(cx),
            UiAction::EditProfile { name } => self.open_edit(&name, cx),
            UiAction::ToggleRule { index } => self.toggle_rule(index, cx),
            other => {
                if self.busy {
                    return;
                }
                if let Some(request) = other.request() {
                    self.start_act(request, other.done_label(), other.pending_label(), cx);
                }
            }
        }
    }

    fn open_new(&mut self, cx: &mut Context<'_, Self>) {
        if self.busy {
            return;
        }
        self.editor = Some(EditorState {
            name: String::new(),
            editing: false,
            selected: BTreeSet::new(),
            error: String::new(),
            pending: false,
        });
        self.editor_shown = false;
        self.rerender(cx);
        cx.notify();
    }

    fn open_edit(&mut self, name: &str, cx: &mut Context<'_, Self>) {
        if self.busy {
            return;
        }
        let Some(profile) = self.dto.profiles.iter().find(|p| p.name == name) else {
            self.status = format!("profile {name} is no longer loaded").into();
            self.rerender(cx);
            cx.notify();
            return;
        };
        let editor = EditorState {
            name: profile.name.clone(),
            editing: true,
            selected: selected_rules(profile),
            error: String::new(),
            pending: false,
        };
        self.editor = Some(editor);
        self.editor_shown = false;
        self.rerender(cx);
        cx.notify();
    }

    fn close_editor(&mut self, cx: &mut Context<'_, Self>) {
        if self.editor.take().is_none() {
            return;
        }
        self.editor_shown = false;
        self.rerender(cx);
        cx.notify();
    }

    fn sync_name_from_document(&mut self, cx: &Context<'_, Self>) {
        let Some(page) = self.page.clone() else {
            return;
        };
        let handle = page.read(cx).handle();
        let name = handle.read(cx, |doc| {
            doc.query_selector("#profile-name")
                .ok()
                .flatten()
                .and_then(|node| doc.control_value(node))
        });
        if let (Some(name), Some(editor)) = (name, self.editor.as_mut()) {
            editor.name = name;
        }
    }

    fn toggle_rule(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        if self.busy || self.editor.is_none() {
            return;
        }
        self.sync_name_from_document(cx);
        let choice = {
            let Some(editor) = self.editor.as_ref() else {
                return;
            };
            let vm = editor.vm(&self.rules);
            let Some(choice) = vm.rule_choices.get(index) else {
                return;
            };
            choice.name.clone()
        };
        if let Some(editor) = self.editor.as_mut()
            && !editor.selected.remove(&choice)
        {
            editor.selected.insert(choice);
        }
        self.rerender(cx);
        cx.notify();
    }

    fn submit_editor(&mut self, values: &[(String, String)], cx: &mut Context<'_, Self>) {
        if self.busy || self.editor.as_ref().is_some_and(|editor| editor.pending) {
            return;
        }
        let name = values
            .iter()
            .find(|(key, _)| key == "name")
            .map_or_else(String::new, |(_, value)| value.trim().to_owned());
        let selected: BTreeSet<String> = values
            .iter()
            .filter(|(key, _)| key == "rule")
            .map(|(_, value)| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .collect();
        let editing = match self.editor.as_mut() {
            Some(editor) => {
                editor.name.clone_from(&name);
                editor.selected.clone_from(&selected);
                editor.editing
            }
            None => return,
        };
        if name.is_empty() {
            if let Some(editor) = self.editor.as_mut() {
                "Profile name is required.".clone_into(&mut editor.error);
            }
            self.rerender(cx);
            cx.notify();
            return;
        }
        if let Err(error) = name.parse::<ProfileName>() {
            if let Some(editor) = self.editor.as_mut() {
                editor.error = error.to_string();
            }
            self.rerender(cx);
            cx.notify();
            return;
        }
        let request = Request::SaveProfile {
            name: name.clone(),
            rules: selected.into_iter().collect(),
        };
        let pending = if editing {
            format!("Saving {name}\u{2026}")
        } else {
            format!("Creating {name}\u{2026}")
        };
        let done = if editing {
            format!("Saved {name}")
        } else {
            format!("Created {name}")
        };
        if let Some(editor) = self.editor.as_mut() {
            editor.error.clear();
            editor.pending = true;
        }
        self.busy = true;
        self.status = pending.into();
        self.rerender(cx);
        cx.notify();
        let socket = self.socket.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { act(&socket, &request, &done) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.apply_editor_act(outcome, cx);
                cx.notify();
            });
        }));
    }

    fn submit_binding(&mut self, values: &[(String, String)], cx: &mut Context<'_, Self>) {
        if self.busy {
            return;
        }
        let connection_id = values
            .iter()
            .find(|(key, _)| key == "connection_id")
            .map_or_else(String::new, |(_, value)| value.trim().to_owned());
        let profile = values
            .iter()
            .find(|(key, _)| key == "profile")
            .map_or_else(String::new, |(_, value)| value.trim().to_owned());
        if connection_id.is_empty() {
            self.status = "Enter a connection id to bind.".into();
            self.rerender(cx);
            cx.notify();
            return;
        }
        if profile.is_empty() {
            self.status = "Create a profile before binding a network.".into();
            self.rerender(cx);
            cx.notify();
            return;
        }
        self.start_act(
            Request::SetNetworkBinding {
                connection_id: connection_id.clone(),
                profile,
            },
            format!("Bound {connection_id}"),
            format!("Binding {connection_id}\u{2026}"),
            cx,
        );
    }

    fn start_act(
        &mut self,
        request: Request,
        done: String,
        pending: String,
        cx: &mut Context<'_, Self>,
    ) {
        self.busy = true;
        self.status = pending.into();
        self.rerender(cx);
        cx.notify();
        let socket = self.socket.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { act(&socket, &request, &done) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.apply_act(outcome, cx);
                cx.notify();
            });
        }));
    }

    fn apply_load(&mut self, outcome: LoadOutcome, cx: &mut Context<'_, Self>) {
        match outcome {
            LoadOutcome::Loaded { data, status } => {
                self.dto = data.dto;
                self.rules = data.rules;
                self.status = status.into();
            }
            LoadOutcome::Failed(error) => {
                self.status = error.into();
            }
        }
        self.rerender(cx);
    }

    fn apply_act(&mut self, outcome: ActOutcome, cx: &mut Context<'_, Self>) {
        self.busy = false;
        let ActOutcome { reply, reload } = outcome;
        let reload_error = match reload {
            Some(Ok(data)) => {
                self.dto = data.dto;
                self.rules = data.rules;
                None
            }
            Some(Err(error)) => Some(error),
            None => None,
        };
        match reply {
            Ok(done) => {
                self.status = match reload_error {
                    Some(error) => format!("{done}, but reloading failed: {error}"),
                    None => done,
                }
                .into();
            }
            Err(error) => {
                self.status = error.into();
            }
        }
        self.rerender(cx);
    }

    fn apply_editor_act(&mut self, outcome: ActOutcome, cx: &mut Context<'_, Self>) {
        self.busy = false;
        let ActOutcome { reply, reload } = outcome;
        match reply {
            Ok(done) => {
                self.editor = None;
                self.editor_shown = false;
                let reload_error = match reload {
                    Some(Ok(data)) => {
                        self.dto = data.dto;
                        self.rules = data.rules;
                        None
                    }
                    Some(Err(error)) => Some(error),
                    None => None,
                };
                self.status = match reload_error {
                    Some(error) => format!("{done}, but reloading failed: {error}"),
                    None => done,
                }
                .into();
            }
            Err(error) => {
                if let Some(editor) = self.editor.as_mut() {
                    editor.pending = false;
                    editor.error = error;
                }
            }
        }
        self.rerender(cx);
    }
}

impl std::fmt::Debug for ProfilesView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProfilesView")
            .field("socket", &self.socket)
            .field("mode", &self.mode)
            .field("reduce_motion", &self.reduce_motion)
            .field("busy", &self.busy)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl Render for ProfilesView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<'_, Self>) -> impl IntoElement {
        match self.page.clone() {
            Some(page) => div().size_full().child(page),
            None => div().size_full().p_6().child(self.status.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attrs(action: &str) -> ActionAttrs {
        ActionAttrs {
            action: Some(action.to_owned()),
            ..ActionAttrs::default()
        }
    }

    #[test]
    fn actions_parse_from_document_attributes() {
        assert_eq!(
            attrs("new-profile").into_action(),
            Some(UiAction::NewProfile)
        );
        assert_eq!(
            attrs("editor-cancel").into_action(),
            Some(UiAction::EditorCancel)
        );
        let mut edit = attrs("edit-profile");
        edit.name = Some("Home".into());
        assert_eq!(
            edit.into_action(),
            Some(UiAction::EditProfile {
                name: "Home".into()
            })
        );
        let mut switch = attrs("switch-profile");
        switch.name = Some("Work".into());
        assert_eq!(
            switch.into_action(),
            Some(UiAction::SwitchProfile {
                name: "Work".into()
            })
        );
        let mut delete = attrs("delete-profile");
        delete.name = Some("Old".into());
        assert_eq!(
            delete.into_action(),
            Some(UiAction::DeleteProfile { name: "Old".into() })
        );
        let mut auto = attrs("toggle-auto");
        auto.enabled = Some("true".into());
        assert_eq!(
            auto.into_action(),
            Some(UiAction::ToggleAuto { enabled: true })
        );
        let mut bad_auto = attrs("toggle-auto");
        bad_auto.enabled = Some("yes".into());
        assert_eq!(bad_auto.into_action(), None);
        let mut remove = attrs("remove-binding");
        remove.connection_id = Some("HomeWiFi".into());
        assert_eq!(
            remove.into_action(),
            Some(UiAction::RemoveBinding {
                connection_id: "HomeWiFi".into()
            })
        );
        let mut rule = attrs("toggle-rule");
        rule.index = Some("4".into());
        assert_eq!(rule.into_action(), Some(UiAction::ToggleRule { index: 4 }));
        let mut bad_rule = attrs("toggle-rule");
        bad_rule.index = Some("x".into());
        assert_eq!(bad_rule.into_action(), None);
        assert_eq!(attrs("unknown").into_action(), None);
    }

    #[test]
    fn mutation_actions_build_requests_and_labels() {
        let switch = UiAction::SwitchProfile {
            name: "Home".into(),
        };
        assert_eq!(
            switch.request(),
            Some(Request::SwitchProfile {
                name: "Home".into()
            })
        );
        assert_eq!(switch.pending_label(), "Switching to Home\u{2026}");
        assert_eq!(switch.done_label(), "Switched to Home");
        let auto = UiAction::ToggleAuto { enabled: true };
        assert_eq!(
            auto.request(),
            Some(Request::SetAutoSwitch { enabled: true })
        );
        assert_eq!(auto.pending_label(), "Turning auto-switch on\u{2026}");
        assert_eq!(auto.done_label(), "Auto-switch on");
        let remove = UiAction::RemoveBinding {
            connection_id: "HomeWiFi".into(),
        };
        assert_eq!(
            remove.request(),
            Some(Request::RemoveNetworkBinding {
                connection_id: "HomeWiFi".into()
            })
        );
        assert!(remove.done_label().contains("HomeWiFi"));
        assert_eq!(UiAction::NewProfile.request(), None);
    }

    #[test]
    fn error_status_does_not_double_the_code_prefix() {
        let status = describe_reply(Response::error(
            "unavailable",
            "unavailable: daemon offline",
        ));
        assert_eq!(status, "unavailable: daemon offline");
        let html = page_body(&profile_view::build(&ProfilesDto::default()), None, &status);
        assert!(html.contains("unavailable: daemon offline"));
        assert!(!html.contains("unavailable: unavailable:"));
        assert_eq!(
            describe_reply(Response::error("failed", "disk full")),
            "failed: disk full"
        );
    }

    #[test]
    fn escape_leaves_the_editor_closed_after_rerender() -> Result<(), Box<dyn std::error::Error>> {
        use gpui::TestAppContext;

        let cx = TestAppContext::single();
        cx.update(|cx| -> Result<(), String> {
            let view = cx
                .new(|cx| ProfilesView::new(PathBuf::from("/nonexistent/informant-test.sock"), cx));
            view.update(cx, |view, cx| {
                view.busy = false;
                view.open_new(cx);
            });
            let page = view
                .read(cx)
                .page
                .clone()
                .ok_or_else(|| "profiles page missing".to_owned())?;
            let handle = page.read(cx).handle();
            assert_eq!(
                dialog_open(cx, &handle, "#profile-editor"),
                Some(true),
                "the editor opens as a modal"
            );
            let node = handle
                .query_selector(cx, "#profile-editor")
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "missing editor dialog".to_owned())?;
            page.update(cx, |doc, cx| doc.close_dialog(node, cx))
                .map_err(|error| error.to_string())?;
            assert_eq!(
                dialog_open(cx, &page.read(cx).handle(), "#profile-editor"),
                Some(false),
                "escape closes the engine dialog"
            );
            view.update(cx, super::ProfilesView::rerender);
            assert!(
                view.read(cx).editor.is_none(),
                "escape clears the editor state"
            );
            let handle = page.read(cx).handle();
            assert_eq!(
                handle
                    .query_selector(cx, "#profile-editor")
                    .map_err(|error| error.to_string())?,
                None,
                "the dismissed editor is not rebuilt"
            );
            view.update(cx, super::ProfilesView::rerender);
            assert!(
                view.read(cx).editor.is_none(),
                "a further rerender keeps it closed"
            );
            Ok(())
        })?;
        Ok(())
    }
}
