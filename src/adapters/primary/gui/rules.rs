//! The Rules manager screen: a sparklemotion document view over the agent's
//! rules, with quick filters, Tidy Up, the rule editor and import/export.
//!
//! Rules come from the agent over local IPC (`Request::ListRules`) and every
//! change travels through the existing rule commands (`Request::ToggleRule`,
//! `Request::SaveRule`, `Request::DeleteRule`); the daemon's reply is the
//! source of truth, so a successful mutation reloads the list from the agent.
//! Usage statistics (hit counts and last hit) come from the local event
//! history's `rule_hits` table in read-only SQLite; when the history cannot be
//! read the page says so and hides those columns rather than inventing zeros.
//!
//! No I/O runs on the foreground thread: every request, SQLite read and file
//! operation runs on `cx.background_spawn` through blocking clients, and only
//! the resulting view-model update touches the entity.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{
    App, Context, Entity, EventEmitter, Render, SharedString, Task, WeakEntity, Window, div,
    prelude::*,
};
use sparklemotion::adapters::primary::document::{DocumentHandle, DomEventKind, HtmlDocument};
use sparklemotion::domain::element_state::ElementState;
use sparklemotion::domain::ids::NodeId;

use crate::adapters::primary::cli::rules_io::{self, RuleFileDto, RuleFileEntry, RuleFileOperator};
use crate::adapters::secondary::agent_client::AgentClient;
use crate::adapters::secondary::sqlite::{Mode, SqliteStore};
use crate::application::connections_vm::rule_to_dto;
use crate::application::ipc::{OperatorDto, Request, Response, RuleDto};
use crate::application::query_events::{QueryEvents, RuleUsage};
use crate::application::rules_editor::{self, EditorVm, RuleEditorState};
use crate::application::rules_view::{
    self, BulkAction, ImportVm, PendingOp, QuickFilter, RulesBuild, RulesPage, RulesVm,
};
use crate::domain::rule::Rule;
use crate::domain::value::RuleName;

use super::assets::document;
use super::error_text::describe_error;
use super::rules_html::body as page_body;
use super::theme::{ThemeMode, detect_reduced_motion, detect_system};

/// Timeout for one list or rule command round trip.
const UI_TIMEOUT: Duration = Duration::from_secs(10);
/// Form controls whose edits refresh the editor preview.
const EDITOR_CONTROLS: &str = "#rule-editor-form input, #rule-editor-form select";
/// Form control whose edits float the import path label.
const IMPORT_CONTROLS: &str = "#import-form input";
/// How many export folders may share one second before giving up.
const EXPORT_ATTEMPTS: usize = 16;

/// Events the Rules view sends to the host shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RulesEvent {
    /// The user picked New blocklist in the FAB menu; switch to Blocklists.
    OpenBlocklists,
}

/// Which one-rule mutation is in flight, for the result handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActKind {
    Toggle,
    Save,
    Delete,
}

/// Check boxes in the rule editor, keyed by their form name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorCheck {
    Precedence,
    Nolog,
}

impl EditorCheck {
    fn from_key(text: &str) -> Option<Self> {
        if text == rules_editor::PRECEDENCE_KEY {
            Some(Self::Precedence)
        } else if text == rules_editor::NOLOG_KEY {
            Some(Self::Nolog)
        } else {
            None
        }
    }

    fn input_id(self) -> String {
        match self {
            Self::Precedence => rules_editor::input_id(rules_editor::PRECEDENCE_KEY),
            Self::Nolog => rules_editor::input_id(rules_editor::NOLOG_KEY),
        }
        .unwrap_or_default()
    }
}

/// A user action read from the document's data attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum UiAction {
    Filter { filter: QuickFilter },
    FilterClear,
    Select { name: RuleName },
    SelectAll,
    Toggle { name: RuleName, target: bool },
    Edit { name: RuleName },
    Delete { name: RuleName },
    Bulk { action: BulkAction },
    Page { index: usize },
    FabToggle,
    FabNew,
    FabImport,
    FabBlocklist,
    EditorCancel,
    EditorCheck { check: EditorCheck },
    ImportCancel,
}

/// The data attributes of the clicked element.
#[derive(Debug, Default)]
struct ActionAttrs {
    action: Option<String>,
    filter: Option<String>,
    rule: Option<String>,
    enabled: Option<String>,
    index: Option<String>,
    check: Option<String>,
}

impl ActionAttrs {
    fn into_action(self) -> Option<UiAction> {
        match self.action.as_deref()? {
            "filter" => Some(UiAction::Filter {
                filter: QuickFilter::from_key(&self.filter?)?,
            }),
            "filter-clear" => Some(UiAction::FilterClear),
            "select" => Some(UiAction::Select {
                name: self.rule?.parse().ok()?,
            }),
            "select-all" => Some(UiAction::SelectAll),
            "toggle" => {
                let name = self.rule?.parse().ok()?;
                let target = match self.enabled.as_deref()? {
                    "true" => true,
                    "false" => false,
                    _ => return None,
                };
                Some(UiAction::Toggle { name, target })
            }
            "edit" | "tidy-edit" => Some(UiAction::Edit {
                name: self.rule?.parse().ok()?,
            }),
            "delete" | "tidy-delete" => Some(UiAction::Delete {
                name: self.rule?.parse().ok()?,
            }),
            "bulk-enable" => Some(UiAction::Bulk {
                action: BulkAction::Enable,
            }),
            "bulk-disable" => Some(UiAction::Bulk {
                action: BulkAction::Disable,
            }),
            "bulk-delete" => Some(UiAction::Bulk {
                action: BulkAction::Delete,
            }),
            "bulk-export" => Some(UiAction::Bulk {
                action: BulkAction::Export,
            }),
            "page" => Some(UiAction::Page {
                index: self.index?.parse().ok()?,
            }),
            "fab-toggle" => Some(UiAction::FabToggle),
            "fab-new" => Some(UiAction::FabNew),
            "fab-import" => Some(UiAction::FabImport),
            "fab-blocklist" => Some(UiAction::FabBlocklist),
            "editor-cancel" => Some(UiAction::EditorCancel),
            "editor-check" => Some(UiAction::EditorCheck {
                check: EditorCheck::from_key(&self.check?)?,
            }),
            "import-cancel" => Some(UiAction::ImportCancel),
            _ => None,
        }
    }
}

/// What one background load produced.
struct LoadResult {
    rules: Result<Vec<Rule>, String>,
    usage: Result<Vec<RuleUsage>, String>,
}

/// What one rule mutation produced.
struct ActOutcome {
    reply: Result<(), String>,
    reload: Option<LoadResult>,
}

/// What a selection-wide daemon action produced.
struct BulkOutcome {
    total: usize,
    ok: usize,
    failed: usize,
    first_error: Option<String>,
    reload: Option<LoadResult>,
}

/// Rule files read from disk, ready to send.
struct ImportPlan {
    entries: Vec<RuleFileEntry>,
    rejected: usize,
    rejected_first: Option<String>,
}

/// What sending an import produced.
struct ImportOutcome {
    ok: usize,
    failed: usize,
    first_error: Option<String>,
    reload: Option<LoadResult>,
}

fn now_nanos() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX)
        })
}

fn now_secs() -> i64 {
    now_nanos().div_euclid(1_000_000_000)
}

fn request_once(socket: &Path, request: &Request) -> Result<Response, String> {
    let mut client =
        AgentClient::connect_with_timeout(socket, UI_TIMEOUT).map_err(|error| error.to_string())?;
    client.request(request).map_err(|error| error.to_string())
}

fn reply_ok(socket: &Path, request: &Request) -> Result<(), String> {
    match request_once(socket, request)? {
        Response::Ok => Ok(()),
        Response::Error { code, message } => Err(describe_error(&code, &message)),
        other => Err(format!("unexpected reply: {other:?}")),
    }
}

fn fetch_rules(socket: &Path) -> Result<Vec<Rule>, String> {
    match request_once(socket, &Request::list_rules())? {
        Response::Rules(list) => {
            let mut rules = Vec::with_capacity(list.rules.len());
            for dto in &list.rules {
                let rule =
                    Rule::try_from(dto).map_err(|error| format!("rule {}: {error}", dto.name))?;
                rules.push(rule);
            }
            Ok(rules)
        }
        Response::Error { code, message } => Err(describe_error(&code, &message)),
        other => Err(format!("unexpected reply: {other:?}")),
    }
}

/// Prefixes a rules load error for the status line. The label already says
/// `unavailable`, so an `unavailable: ` code carried by the error is dropped
/// instead of repeating the prefix.
fn rules_unavailable_status(error: &str) -> String {
    let reason = error.strip_prefix("unavailable: ").unwrap_or(error);
    format!("rules unavailable: {reason}")
}

/// `$XDG_STATE_HOME/informant/history.sqlite3`, else
/// `$HOME/.local/state/informant/history.sqlite3`, mirroring the monitor.
fn default_history_path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".local").join("state"))
        })?;
    Some(state.join("informant").join("history.sqlite3"))
}

fn read_usage() -> Result<Vec<RuleUsage>, String> {
    let path = default_history_path()
        .ok_or_else(|| "no history directory (set XDG_STATE_HOME or HOME)".to_owned())?;
    if !path.exists() {
        return Err("no local event history yet".to_owned());
    }
    let store = SqliteStore::open(&path, Mode::ReadOnly).map_err(|error| error.to_string())?;
    QueryEvents::new(store)
        .rule_usage()
        .map_err(|error| error.to_string())
}

fn load(socket: &Path) -> LoadResult {
    LoadResult {
        rules: fetch_rules(socket),
        usage: read_usage(),
    }
}

fn toggle_outcome(socket: &Path, name: &RuleName, target: bool) -> ActOutcome {
    let reply = reply_ok(
        socket,
        &Request::ToggleRule {
            name: name.to_string(),
            enabled: target,
        },
    );
    let reload = reply.as_ref().ok().map(|()| load(socket));
    ActOutcome { reply, reload }
}

fn save_outcome(socket: &Path, dto: &RuleDto) -> ActOutcome {
    let reply = reply_ok(socket, &Request::SaveRule { rule: dto.clone() });
    let reload = reply.as_ref().ok().map(|()| load(socket));
    ActOutcome { reply, reload }
}

fn delete_outcome(socket: &Path, name: &RuleName) -> ActOutcome {
    let reply = reply_ok(
        socket,
        &Request::DeleteRule {
            name: name.to_string(),
        },
    );
    let reload = reply.as_ref().ok().map(|()| load(socket));
    ActOutcome { reply, reload }
}

fn bulk_request(action: BulkAction, name: &RuleName) -> Option<Request> {
    match action {
        BulkAction::Enable => Some(Request::ToggleRule {
            name: name.to_string(),
            enabled: true,
        }),
        BulkAction::Disable => Some(Request::ToggleRule {
            name: name.to_string(),
            enabled: false,
        }),
        BulkAction::Delete => Some(Request::DeleteRule {
            name: name.to_string(),
        }),
        BulkAction::Export => None,
    }
}

fn bulk_outcome(socket: &Path, action: BulkAction, names: &[RuleName]) -> BulkOutcome {
    let mut ok = 0usize;
    let mut failed = 0usize;
    let mut first_error = None;
    for name in names {
        let Some(request) = bulk_request(action, name) else {
            continue;
        };
        match reply_ok(socket, &request) {
            Ok(()) => ok += 1,
            Err(error) => {
                failed += 1;
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
    }
    let reload = (ok > 0).then(|| load(socket));
    BulkOutcome {
        total: names.len(),
        ok,
        failed,
        first_error,
        reload,
    }
}

fn plan_import(path_text: &str) -> Result<ImportPlan, String> {
    let trimmed = path_text.trim();
    if trimmed.is_empty() {
        return Err("enter a rule file or folder path".to_owned());
    }
    let resolved =
        fs::canonicalize(trimmed).map_err(|error| format!("cannot open {trimmed}: {error}"))?;
    let files = rules_io::read_rules(&resolved).map_err(|error| error.to_string())?;
    let mut entries = Vec::new();
    let mut rejected = 0usize;
    let mut rejected_first = None;
    for file in files {
        match file.outcome {
            Ok(entry) => entries.push(entry),
            Err(error) => {
                rejected += 1;
                if rejected_first.is_none() {
                    rejected_first = Some(format!("{}: {error}", file.path.display()));
                }
            }
        }
    }
    if entries.is_empty() {
        return Err(rejected_first.map_or_else(
            || "no rule files found at that path".to_owned(),
            |error| format!("no importable rules ({rejected} rejected: {error})"),
        ));
    }
    Ok(ImportPlan {
        entries,
        rejected,
        rejected_first,
    })
}

fn send_import(socket: &Path, plan: ImportPlan) -> ImportOutcome {
    let ImportPlan {
        entries,
        rejected,
        rejected_first,
    } = plan;
    let mut ok = 0usize;
    let mut failed = rejected;
    let mut first_error = rejected_first;
    for entry in &entries {
        match reply_ok(
            socket,
            &Request::SaveRule {
                rule: entry.dto.clone(),
            },
        ) {
            Ok(()) => ok += 1,
            Err(error) => {
                failed += 1;
                if first_error.is_none() {
                    first_error = Some(format!("{}: {error}", entry.rule.name));
                }
            }
        }
    }
    let reload = (ok > 0).then(|| load(socket));
    ImportOutcome {
        ok,
        failed,
        first_error,
        reload,
    }
}

/// `$XDG_DATA_HOME/informant/exports`, else `$HOME/.local/share/informant/exports`.
fn export_root() -> Option<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".local").join("share"))
        })?;
    Some(data.join("informant").join("exports"))
}

fn create_export_dir(root: &Path) -> Result<PathBuf, String> {
    let secs = now_secs();
    for attempt in 0..EXPORT_ATTEMPTS {
        let name = if attempt == 0 {
            format!("rules-{secs}")
        } else {
            format!("rules-{secs}-{attempt}")
        };
        let path = root.join(name);
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("cannot create {}: {error}", path.display())),
        }
    }
    Err("could not create an export folder".to_owned())
}

fn file_operator(dto: &OperatorDto) -> RuleFileOperator {
    RuleFileOperator {
        kind: dto.kind.clone(),
        operand: dto.operand.clone(),
        data: dto.data.clone(),
        sensitive: dto.sensitive,
        list: dto.list.iter().map(file_operator).collect(),
    }
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let doe = shifted - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        year + i64::from(month <= 2),
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

/// Format unix seconds as an RFC3339 UTC timestamp the daemon accepts.
fn format_rfc3339_unix(secs: i64) -> Option<String> {
    if secs < 0 {
        return None;
    }
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    if !(0..=9999).contains(&year) {
        return None;
    }
    let (hour, minute, second) = (rem / 3_600, (rem % 3_600) / 60, rem % 60);
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
    ))
}

fn rule_file_entry(rule: &Rule) -> Result<RuleFileEntry, String> {
    let dto = rule_to_dto(rule);
    let created = format_rfc3339_unix(rule.created)
        .ok_or_else(|| format!("rule {} has an unsupported creation time", rule.name))?;
    let file = RuleFileDto {
        created,
        updated: String::new(),
        name: dto.name.clone(),
        description: dto.description.clone(),
        action: dto.action.clone(),
        duration: dto.duration.clone(),
        operator: file_operator(&dto.operator),
        enabled: dto.enabled,
        precedence: dto.precedence,
        nolog: dto.nolog,
    };
    Ok(RuleFileEntry {
        file,
        dto,
        rule: rule.clone(),
    })
}

fn export_rules(rules: &[Rule]) -> Result<PathBuf, String> {
    let root =
        export_root().ok_or_else(|| "no data directory (set XDG_DATA_HOME or HOME)".to_owned())?;
    fs::create_dir_all(&root)
        .map_err(|error| format!("cannot create {}: {error}", root.display()))?;
    let dir = create_export_dir(&root)?;
    for rule in rules {
        let entry = rule_file_entry(rule)?;
        rules_io::write_rule(&dir, &entry)
            .map_err(|error| format!("writing {}: {error}", rule.name))?;
    }
    Ok(dir)
}

fn read_attr(cx: &App, handle: &DocumentHandle, node: NodeId, name: &str) -> Option<String> {
    handle.read(cx, |engine| engine.attribute(node, name).ok().flatten())
}

/// Reads the clicked element's data attributes and turns them into an action.
fn action_from_event(cx: &App, handle: &DocumentHandle, node: NodeId) -> Option<UiAction> {
    let read = |name: &str| read_attr(cx, handle, node, name);
    ActionAttrs {
        action: read("data-action"),
        filter: read("data-filter"),
        rule: read("data-rule"),
        enabled: read("data-enabled"),
        index: read("data-index"),
        check: read("data-check"),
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

fn form_values(cx: &App, handle: &DocumentHandle, selector: &str) -> Vec<(String, String)> {
    handle.read(cx, |doc| {
        let mut values = Vec::new();
        for node in doc.query_selector_all(selector).unwrap_or_default() {
            let Some(name) = doc.attribute(node, "name").ok().flatten() else {
                continue;
            };
            if let Some(value) = doc.control_value(node) {
                values.push((name, value));
            }
        }
        values
    })
}

fn build_page(
    weak: WeakEntity<RulesView>,
    page_html: &str,
    mode: ThemeMode,
    reduce_motion: bool,
    cx: &mut Context<'_, RulesView>,
) -> Result<Entity<HtmlDocument>, String> {
    let html = document(page_html, mode, reduce_motion);
    let doc = HtmlDocument::new(&html, "", cx).map_err(|error| error.to_string())?;
    let handle = doc.handle();
    let page = cx.new(|_| doc);
    page.update(cx, |doc, cx| wire_document(doc, &handle, weak, cx))?;
    Ok(page)
}

fn wire_document(
    doc: &mut HtmlDocument,
    handle: &DocumentHandle,
    weak: WeakEntity<RulesView>,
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
            "form#rule-editor-form",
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
        let weak = weak.clone();
        doc.on_input(
            EDITOR_CONTROLS,
            move |_event, _window, cx| {
                let _ = weak.update(cx, RulesView::sync_editor);
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let weak = weak.clone();
        doc.on_change(
            EDITOR_CONTROLS,
            move |_event, _window, cx| {
                let _ = weak.update(cx, RulesView::sync_editor);
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let weak = weak.clone();
        doc.on_submit(
            "form#import-form",
            move |event, _window, cx| {
                if let DomEventKind::Submit { values } = &event.kind {
                    let path = values
                        .iter()
                        .find(|(name, _)| name == "path")
                        .map_or_else(String::new, |(_, value)| value.clone());
                    let _ = weak.update(cx, |view, cx| view.submit_import(path, cx));
                }
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let weak = weak.clone();
        doc.on_input(
            IMPORT_CONTROLS,
            move |_event, _window, cx| {
                let _ = weak.update(cx, RulesView::sync_import_path);
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    {
        let weak = weak;
        doc.on_change(
            IMPORT_CONTROLS,
            move |_event, _window, cx| {
                let _ = weak.update(cx, RulesView::sync_import_path);
            },
            cx,
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Whether the modelled rule or import dialog has been painted into the live
/// document yet, so a dialog closed by Escape can be told apart from a newly
/// opened one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogPainted {
    /// The state is set but the document has not shown the dialog yet.
    Pending,
    /// The document showed the dialog.
    Shown,
}

/// The Rules screen as a mountable GPUI entity.
pub struct RulesView {
    socket: PathBuf,
    page: Option<Entity<HtmlDocument>>,
    mode: ThemeMode,
    reduce_motion: bool,
    rules: Vec<Rule>,
    usage: Option<Vec<RuleUsage>>,
    usage_error: Option<String>,
    filters: BTreeSet<QuickFilter>,
    selection: BTreeSet<RuleName>,
    pending: Option<PendingOp>,
    status: SharedString,
    editor: Option<RuleEditorState>,
    editor_error: Option<String>,
    import: Option<ImportVm>,
    dialog_painted: DialogPainted,
    fab_open: bool,
    page_index: usize,
    task: Option<Task<()>>,
    busy: bool,
}

impl EventEmitter<RulesEvent> for RulesView {}

impl RulesView {
    /// Build the view for the agent socket at `socket` and start loading the
    /// rules. The palette starts from the environment (`INFORMANT_THEME`,
    /// `GTK_THEME`); call [`Self::set_mode`] and [`Self::set_reduce_motion`]
    /// when a host shell owns those choices.
    pub fn new(socket: PathBuf, cx: &mut Context<'_, Self>) -> Self {
        let mode = detect_system(|key| std::env::var(key).ok());
        let reduce_motion = detect_reduced_motion(|key| std::env::var(key).ok());
        let mut view = Self {
            socket,
            page: None,
            mode,
            reduce_motion,
            rules: Vec::new(),
            usage: None,
            usage_error: None,
            filters: BTreeSet::new(),
            selection: BTreeSet::new(),
            pending: None,
            status: SharedString::from("Loading rules\u{2026}"),
            editor: None,
            editor_error: None,
            import: None,
            dialog_painted: DialogPainted::Pending,
            fab_open: false,
            page_index: 0,
            task: None,
            busy: false,
        };
        let vm = view.vm(now_nanos());
        let html = view.page_html(&vm);
        let weak = cx.weak_entity();
        match build_page(weak, &html, mode, reduce_motion, cx) {
            Ok(page) => view.page = Some(page),
            Err(error) => {
                view.status = format!("could not load the rules page: {error}").into();
            }
        }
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

    /// Fetch the rules and usage statistics again. Ignored while another
    /// request is in flight.
    pub fn reload(&mut self, cx: &mut Context<'_, Self>) {
        if self.busy || self.pending.is_some() {
            return;
        }
        self.busy = true;
        self.status = "Loading rules\u{2026}".into();
        self.rerender(cx);
        cx.notify();
        let socket = self.socket.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx.background_spawn(async move { load(&socket) }).await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                view.apply_load(outcome, String::new(), cx);
                cx.notify();
            });
        }));
    }

    fn vm(&self, now_nanos: i64) -> RulesVm {
        let usage: &[RuleUsage] = self.usage.as_deref().unwrap_or(&[]);
        let input = RulesBuild {
            rules: &self.rules,
            usage,
            usage_available: self.usage.is_some(),
            now_nanos,
            filters: &self.filters,
            selection: &self.selection,
            pending: self.pending.as_ref(),
            page: self.page_index,
        };
        rules_view::build(&input)
    }

    fn usage_note(&self) -> String {
        self.usage_error.as_ref().map_or_else(String::new, |error| {
            format!("Usage statistics are unavailable: {error}")
        })
    }

    fn page_html(&self, vm: &RulesVm) -> String {
        let usage_note = self.usage_note();
        let save_pending = matches!(self.pending, Some(PendingOp::Save { .. }));
        let editor: Option<EditorVm> = self
            .editor
            .as_ref()
            .map(|state| state.vm(self.editor_error.as_deref(), save_pending));
        page_body(&RulesPage {
            vm,
            status: &self.status,
            usage_note: &usage_note,
            editor: editor.as_ref(),
            import: self.import.as_ref(),
            fab_open: self.fab_open,
        })
    }

    /// Replaces the document HTML and reopens the modal dialog, if one is
    /// modelled. Handlers are registered by selector and survive `set_html`.
    /// Escape closes the native dialog in the engine without a click, so the
    /// editor or import state is cleared here rather than reopening it.
    fn rerender(&mut self, cx: &mut Context<'_, Self>) {
        let Some(page) = self.page.clone() else {
            return;
        };
        let now = now_nanos();
        let vm = self.vm(now);
        self.page_index = vm.page;
        if self.dialog_painted == DialogPainted::Shown {
            let handle = page.read(cx).handle();
            let dialog = match (self.editor.is_some(), self.import.is_some()) {
                (true, _) => Some("#rule-editor"),
                (false, true) => Some("#import-dialog"),
                (false, false) => None,
            };
            if let Some(selector) = dialog
                && dialog_open(cx, &handle, selector) != Some(true)
            {
                self.editor = None;
                self.editor_error = None;
                self.import = None;
                self.dialog_painted = DialogPainted::Pending;
            }
        }
        let html = document(&self.page_html(&vm), self.mode, self.reduce_motion);
        let dialog = match (self.editor.is_some(), self.import.is_some()) {
            (true, _) => Some("#rule-editor"),
            (false, true) => Some("#import-dialog"),
            (false, false) => None,
        };
        let result = page.update(cx, |doc, cx| -> Result<(), String> {
            doc.set_html(&html, cx).map_err(|error| error.to_string())?;
            if let Some(selector) = dialog {
                let handle = doc.handle();
                let node = handle
                    .query_selector(cx, selector)
                    .map_err(|error| error.to_string())?;
                if let Some(node) = node {
                    doc.show_modal(node, cx)
                        .map_err(|error| error.to_string())?;
                }
            }
            Ok(())
        });
        match result {
            Ok(()) => {
                self.dialog_painted = if dialog.is_some() {
                    DialogPainted::Shown
                } else {
                    DialogPainted::Pending
                };
            }
            Err(error) => {
                self.status = format!("could not update the rules page: {error}").into();
            }
        }
    }

    fn perform(&mut self, action: UiAction, cx: &mut Context<'_, Self>) {
        match action {
            UiAction::EditorCancel => self.close_editor(cx),
            UiAction::ImportCancel => self.close_import(cx),
            UiAction::FabToggle => self.toggle_fab(cx),
            other => {
                if self.busy || self.pending.is_some() {
                    return;
                }
                self.perform_action(other, cx);
            }
        }
    }

    fn perform_action(&mut self, action: UiAction, cx: &mut Context<'_, Self>) {
        match action {
            UiAction::Filter { filter } => self.toggle_filter(filter, cx),
            UiAction::FilterClear => self.clear_filters(cx),
            UiAction::Select { name } => self.toggle_select(&name, cx),
            UiAction::SelectAll => self.toggle_select_all(cx),
            UiAction::Page { index } => self.go_to_page(index, cx),
            UiAction::FabNew => self.open_new_rule(cx),
            UiAction::FabImport => self.open_import(cx),
            UiAction::FabBlocklist => self.open_blocklists(cx),
            UiAction::Edit { name } => self.open_editor(&name, cx),
            UiAction::EditorCheck { check } => self.toggle_check(check, cx),
            UiAction::Toggle { name, target } => self.toggle_rule(name, target, cx),
            UiAction::Delete { name } => self.delete_rule(name, cx),
            UiAction::Bulk { action } => self.start_bulk(action, cx),
            UiAction::EditorCancel | UiAction::ImportCancel | UiAction::FabToggle => {}
        }
    }

    fn close_editor(&mut self, cx: &mut Context<'_, Self>) {
        if self.editor.take().is_none() {
            return;
        }
        self.editor_error = None;
        self.dialog_painted = DialogPainted::Pending;
        self.rerender(cx);
        cx.notify();
    }

    fn close_import(&mut self, cx: &mut Context<'_, Self>) {
        if self.import.take().is_none() {
            return;
        }
        self.dialog_painted = DialogPainted::Pending;
        self.rerender(cx);
        cx.notify();
    }

    fn toggle_fab(&mut self, cx: &mut Context<'_, Self>) {
        if self.editor.is_some() || self.import.is_some() {
            return;
        }
        self.fab_open = !self.fab_open;
        self.rerender(cx);
        cx.notify();
    }

    fn toggle_filter(&mut self, filter: QuickFilter, cx: &mut Context<'_, Self>) {
        if !self.filters.remove(&filter) {
            self.filters.insert(filter);
        }
        self.page_index = 0;
        self.rerender(cx);
        cx.notify();
    }

    fn clear_filters(&mut self, cx: &mut Context<'_, Self>) {
        self.filters.clear();
        self.page_index = 0;
        self.rerender(cx);
        cx.notify();
    }

    fn toggle_select(&mut self, name: &RuleName, cx: &mut Context<'_, Self>) {
        if !self.rules.iter().any(|rule| rule.name == *name) {
            return;
        }
        if !self.selection.remove(name) {
            self.selection.insert(name.clone());
        }
        self.rerender(cx);
        cx.notify();
    }

    fn toggle_select_all(&mut self, cx: &mut Context<'_, Self>) {
        let vm = self.vm(now_nanos());
        if vm.all_selected {
            for name in &vm.visible_names {
                self.selection.remove(name);
            }
        } else {
            for name in vm.visible_names {
                self.selection.insert(name);
            }
        }
        self.rerender(cx);
        cx.notify();
    }

    fn go_to_page(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        self.page_index = index;
        self.rerender(cx);
        cx.notify();
    }

    fn open_blocklists(&mut self, cx: &mut Context<'_, Self>) {
        self.fab_open = false;
        self.rerender(cx);
        cx.notify();
        cx.emit(RulesEvent::OpenBlocklists);
    }

    fn open_new_rule(&mut self, cx: &mut Context<'_, Self>) {
        self.editor = Some(RuleEditorState::new(now_secs()));
        self.editor_error = None;
        self.import = None;
        self.dialog_painted = DialogPainted::Pending;
        self.fab_open = false;
        self.rerender(cx);
        cx.notify();
    }

    fn open_import(&mut self, cx: &mut Context<'_, Self>) {
        self.import = Some(ImportVm::default());
        self.editor = None;
        self.editor_error = None;
        self.dialog_painted = DialogPainted::Pending;
        self.fab_open = false;
        self.rerender(cx);
        cx.notify();
    }

    fn open_editor(&mut self, name: &RuleName, cx: &mut Context<'_, Self>) {
        let Some(rule) = self.rules.iter().find(|rule| rule.name == *name).cloned() else {
            self.status = format!("rule {name} is no longer loaded").into();
            self.rerender(cx);
            cx.notify();
            return;
        };
        self.editor = Some(RuleEditorState::from_rule(&rule));
        self.editor_error = None;
        self.import = None;
        self.dialog_painted = DialogPainted::Pending;
        self.fab_open = false;
        self.rerender(cx);
        cx.notify();
    }

    fn toggle_check(&mut self, check: EditorCheck, cx: &mut Context<'_, Self>) {
        let Some(page) = self.page.clone() else {
            return;
        };
        if self.editor.is_none() {
            return;
        }
        let selector = format!("#{}", check.input_id());
        let handle = page.read(cx).handle();
        let current = handle.read(cx, |doc| {
            doc.query_selector(&selector)
                .ok()
                .flatten()
                .and_then(|node| doc.has_state(node, ElementState::Checked).ok())
                .unwrap_or(false)
        });
        handle.update(cx, |doc| {
            if let Some(node) = doc.query_selector(&selector).ok().flatten() {
                let _ = doc.set_state(node, ElementState::Checked, !current);
            }
        });
        self.sync_editor(cx);
    }

    /// Pulls the editor form's current values into the editor state and
    /// refreshes the JSON preview and floating labels without replacing the
    /// document (which would drop the focus).
    fn sync_editor(&mut self, cx: &mut Context<'_, Self>) {
        let Some(page) = self.page.clone() else {
            return;
        };
        if self.editor.is_none() {
            return;
        }
        let handle = page.read(cx).handle();
        let values = form_values(cx, &handle, EDITOR_CONTROLS);
        let (error, preview, classes) = {
            let Some(state) = self.editor.as_mut() else {
                return;
            };
            let error = state
                .apply_form(&values)
                .err()
                .map(|error| error.to_string());
            let preview = state.preview();
            let classes: Vec<(String, bool)> = values
                .iter()
                .filter_map(|(name, value)| {
                    rules_editor::field_wrapper_id(name)
                        .map(|wrapper| (wrapper, !value.trim().is_empty()))
                })
                .collect();
            (error, preview, classes)
        };
        if let Some(error) = error {
            self.editor_error = Some(error);
        }
        handle.update(cx, |doc| {
            if let Some(node) = doc.query_selector("#rule-json").ok().flatten() {
                let _ = doc.set_text(node, &preview);
            }
            for (wrapper, filled) in &classes {
                let selector = format!("#{wrapper}");
                if let Ok(Some(node)) = doc.query_selector(&selector) {
                    let _ = if *filled {
                        doc.add_class(node, "has-text")
                    } else {
                        doc.remove_class(node, "has-text")
                    };
                }
            }
        });
        cx.notify();
    }

    fn sync_import_path(&mut self, cx: &mut Context<'_, Self>) {
        let Some(page) = self.page.clone() else {
            return;
        };
        if self.import.is_none() {
            return;
        }
        let handle = page.read(cx).handle();
        let value = handle.read(cx, |doc| {
            doc.query_selector("#ed-import-path")
                .ok()
                .flatten()
                .and_then(|node| doc.control_value(node))
                .unwrap_or_default()
        });
        let filled = !value.trim().is_empty();
        if let Some(import) = self.import.as_mut() {
            import.path = value;
        }
        handle.update(cx, |doc| {
            if let Ok(Some(node)) = doc.query_selector("#fld-import-path") {
                let _ = if filled {
                    doc.add_class(node, "has-text")
                } else {
                    doc.remove_class(node, "has-text")
                };
            }
        });
        cx.notify();
    }

    fn submit_editor(&mut self, values: &[(String, String)], cx: &mut Context<'_, Self>) {
        if self.busy || self.pending.is_some() {
            return;
        }
        let compiled = match self.editor.as_mut() {
            Some(state) => state
                .apply_form(values)
                .and_then(|()| state.compile())
                .map(|rule| {
                    let is_new = state.is_new();
                    (rule, is_new)
                }),
            None => return,
        };
        let (rule, is_new) = match compiled {
            Ok(pair) => pair,
            Err(error) => {
                self.editor_error = Some(error.to_string());
                self.rerender(cx);
                cx.notify();
                return;
            }
        };
        self.editor_error = None;
        let pending = PendingOp::Save {
            name: (!is_new).then(|| rule.name.clone()),
        };
        self.status = pending.pending_label().into();
        self.pending = Some(pending);
        self.busy = true;
        self.rerender(cx);
        cx.notify();
        let socket = self.socket.clone();
        let dto = rule_to_dto(&rule);
        self.task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { save_outcome(&socket, &dto) })
                .await;
            let _ = this.update(cx, |view, cx| view.apply_act(ActKind::Save, outcome, cx));
        }));
    }

    fn submit_import(&mut self, path: String, cx: &mut Context<'_, Self>) {
        if self.busy || self.pending.is_some() {
            return;
        }
        let path_text = match self.import.as_mut() {
            Some(import) => {
                import.path = path;
                import.error.clear();
                import.pending = true;
                import.path.clone()
            }
            None => return,
        };
        self.busy = true;
        self.status = "Reading rule files\u{2026}".into();
        self.rerender(cx);
        cx.notify();
        self.task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { plan_import(&path_text) })
                .await;
            let _ = this.update(cx, |view, cx| view.apply_import_plan(outcome, cx));
        }));
    }

    fn toggle_rule(&mut self, name: RuleName, target: bool, cx: &mut Context<'_, Self>) {
        let pending = PendingOp::Toggle {
            name: name.clone(),
            target,
        };
        self.status = pending.pending_label().into();
        self.pending = Some(pending);
        self.busy = true;
        self.rerender(cx);
        cx.notify();
        let socket = self.socket.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { toggle_outcome(&socket, &name, target) })
                .await;
            let _ = this.update(cx, |view, cx| view.apply_act(ActKind::Toggle, outcome, cx));
        }));
    }

    fn delete_rule(&mut self, name: RuleName, cx: &mut Context<'_, Self>) {
        let pending = PendingOp::Delete { name: name.clone() };
        self.status = pending.pending_label().into();
        self.pending = Some(pending);
        self.busy = true;
        self.rerender(cx);
        cx.notify();
        let socket = self.socket.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { delete_outcome(&socket, &name) })
                .await;
            let _ = this.update(cx, |view, cx| view.apply_act(ActKind::Delete, outcome, cx));
        }));
    }

    fn start_bulk(&mut self, action: BulkAction, cx: &mut Context<'_, Self>) {
        let names: Vec<RuleName> = self
            .selection
            .iter()
            .filter(|name| self.rules.iter().any(|rule| rule.name == **name))
            .cloned()
            .collect();
        if names.is_empty() {
            return;
        }
        let pending = PendingOp::Bulk {
            action,
            count: names.len(),
        };
        self.status = pending.pending_label().into();
        self.pending = Some(pending);
        self.busy = true;
        self.rerender(cx);
        cx.notify();
        if action == BulkAction::Export {
            let rules: Vec<Rule> = names
                .iter()
                .filter_map(|name| self.rules.iter().find(|rule| rule.name == *name).cloned())
                .collect();
            self.task = Some(cx.spawn(async move |this, cx| {
                let outcome = cx
                    .background_spawn(async move { export_rules(&rules) })
                    .await;
                let _ = this.update(cx, |view, cx| view.apply_export(outcome, cx));
            }));
            return;
        }
        let socket = self.socket.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { bulk_outcome(&socket, action, &names) })
                .await;
            let _ = this.update(cx, |view, cx| view.apply_bulk(outcome, cx));
        }));
    }

    fn apply_load(&mut self, loaded: LoadResult, done: String, cx: &mut Context<'_, Self>) {
        let mut status = done;
        match loaded.rules {
            Ok(rules) => {
                let known: BTreeSet<RuleName> =
                    rules.iter().map(|rule| rule.name.clone()).collect();
                self.selection.retain(|name| known.contains(name));
                self.rules = rules;
            }
            Err(error) => status = rules_unavailable_status(&error),
        }
        match loaded.usage {
            Ok(usage) => {
                self.usage = Some(usage);
                self.usage_error = None;
            }
            Err(error) => {
                self.usage = None;
                self.usage_error = Some(error);
            }
        }
        self.status = status.into();
        self.rerender(cx);
    }

    fn apply_act(&mut self, kind: ActKind, outcome: ActOutcome, cx: &mut Context<'_, Self>) {
        self.busy = false;
        let done = self
            .pending
            .take()
            .map_or_else(String::new, |pending| pending.done_label());
        match outcome.reply {
            Ok(()) => {
                if matches!(kind, ActKind::Save) {
                    self.editor = None;
                    self.editor_error = None;
                }
                if let Some(reloaded) = outcome.reload {
                    self.apply_load(reloaded, done, cx);
                } else {
                    self.status = done.into();
                    self.rerender(cx);
                }
            }
            Err(error) => {
                let message = match kind {
                    ActKind::Save => {
                        self.editor_error = Some(error.clone());
                        format!("could not save the rule: {error}")
                    }
                    ActKind::Toggle => format!("could not change the rule: {error}"),
                    ActKind::Delete => format!("could not delete the rule: {error}"),
                };
                self.status = message.into();
                self.rerender(cx);
            }
        }
        cx.notify();
    }

    fn apply_bulk(&mut self, outcome: BulkOutcome, cx: &mut Context<'_, Self>) {
        self.busy = false;
        let done = self
            .pending
            .take()
            .map_or_else(String::new, |pending| pending.done_label());
        let status = if outcome.failed == 0 {
            done
        } else {
            let suffix = outcome
                .first_error
                .as_ref()
                .map_or_else(String::new, |error| format!(": {error}"));
            format!(
                "{} of {} done, {} failed{suffix}",
                outcome.ok, outcome.total, outcome.failed
            )
        };
        if let Some(reloaded) = outcome.reload {
            self.apply_load(reloaded, status, cx);
        } else {
            self.status = status.into();
            self.rerender(cx);
        }
        cx.notify();
    }

    fn apply_export(&mut self, outcome: Result<PathBuf, String>, cx: &mut Context<'_, Self>) {
        self.busy = false;
        let done = self
            .pending
            .take()
            .map_or_else(String::new, |pending| pending.done_label());
        self.status = match outcome {
            Ok(dir) => format!("{done} to {}", dir.display()),
            Err(error) => format!("export failed: {error}"),
        }
        .into();
        self.rerender(cx);
        cx.notify();
    }

    fn apply_import_plan(
        &mut self,
        outcome: Result<ImportPlan, String>,
        cx: &mut Context<'_, Self>,
    ) {
        let plan = match outcome {
            Ok(plan) => plan,
            Err(error) => {
                self.busy = false;
                if let Some(import) = self.import.as_mut() {
                    import.pending = false;
                    import.error.clone_from(&error);
                }
                self.status = format!("import failed: {error}").into();
                self.rerender(cx);
                cx.notify();
                return;
            }
        };
        let pending = PendingOp::Import {
            count: plan.entries.len(),
        };
        self.status = pending.pending_label().into();
        self.pending = Some(pending);
        self.rerender(cx);
        cx.notify();
        let socket = self.socket.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { send_import(&socket, plan) })
                .await;
            let _ = this.update(cx, |view, cx| view.apply_import_sent(outcome, cx));
        }));
    }

    fn apply_import_sent(&mut self, outcome: ImportOutcome, cx: &mut Context<'_, Self>) {
        self.busy = false;
        let done = self
            .pending
            .take()
            .map_or_else(String::new, |pending| pending.done_label());
        if outcome.failed == 0 && outcome.ok > 0 {
            self.import = None;
            if let Some(reloaded) = outcome.reload {
                self.apply_load(reloaded, done, cx);
            } else {
                self.status = done.into();
                self.rerender(cx);
            }
            cx.notify();
            return;
        }
        let message = match &outcome.first_error {
            Some(error) => format!(
                "{} imported, {} failed: {error}",
                outcome.ok, outcome.failed
            ),
            None => format!("{} imported, {} failed", outcome.ok, outcome.failed),
        };
        if let Some(import) = self.import.as_mut() {
            import.pending = false;
            import.error.clone_from(&message);
        }
        if let Some(reloaded) = outcome.reload {
            self.apply_load(reloaded, message, cx);
        } else {
            self.status = message.into();
            self.rerender(cx);
        }
        cx.notify();
    }
}

impl std::fmt::Debug for RulesView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RulesView")
            .field("socket", &self.socket)
            .field("mode", &self.mode)
            .field("reduce_motion", &self.reduce_motion)
            .field("busy", &self.busy)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl Render for RulesView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<'_, Self>) -> impl IntoElement {
        match self.page.clone() {
            Some(page) => div().size_full().min_w_0().min_h_0().child(page),
            None => div().size_full().p_6().child(self.status.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::rule::{Operand, Operator};
    use crate::domain::value::{RuleDuration, Verdict};

    type E = Box<dyn std::error::Error>;

    fn attrs(action: &str) -> ActionAttrs {
        ActionAttrs {
            action: Some(action.to_owned()),
            ..ActionAttrs::default()
        }
    }

    fn sample_rule() -> Result<Rule, E> {
        Ok(Rule {
            name: "allow-curl".parse()?,
            description: "Allow curl".to_owned(),
            enabled: true,
            precedence: false,
            nolog: false,
            verdict: Verdict::Allow,
            duration: RuleDuration::Always,
            operator: Operator::simple(Operand::ProcessPath, "/usr/bin/curl", false)?,
            created: 1_700_000_000,
        })
    }

    fn accepts_emitter<T: EventEmitter<RulesEvent>>() {}

    #[test]
    fn view_api_is_reachable() {
        let _ = RulesView::new;
        let _ = RulesView::reload;
        let _ = RulesView::set_mode;
        let _ = RulesView::set_reduce_motion;
        accepts_emitter::<RulesView>();
    }

    #[test]
    fn actions_parse_from_document_attributes() -> Result<(), E> {
        let name: RuleName = "allow-curl".parse()?;
        let filter = ActionAttrs {
            filter: Some("recent".to_owned()),
            ..attrs("filter")
        };
        assert_eq!(
            filter.into_action(),
            Some(UiAction::Filter {
                filter: QuickFilter::RecentlyModified,
            })
        );
        let bad_filter = ActionAttrs {
            filter: Some("nope".to_owned()),
            ..attrs("filter")
        };
        assert_eq!(bad_filter.into_action(), None);
        assert_eq!(
            attrs("filter-clear").into_action(),
            Some(UiAction::FilterClear)
        );

        let select = ActionAttrs {
            rule: Some("allow-curl".to_owned()),
            ..attrs("select")
        };
        assert_eq!(
            select.into_action(),
            Some(UiAction::Select { name: name.clone() })
        );
        let bad_rule = ActionAttrs {
            rule: Some("bad name".to_owned()),
            ..attrs("select")
        };
        assert_eq!(bad_rule.into_action(), None);
        assert_eq!(attrs("select-all").into_action(), Some(UiAction::SelectAll));

        let toggle = ActionAttrs {
            rule: Some("allow-curl".to_owned()),
            enabled: Some("true".to_owned()),
            ..attrs("toggle")
        };
        assert_eq!(
            toggle.into_action(),
            Some(UiAction::Toggle { name, target: true })
        );
        let bad_toggle = ActionAttrs {
            rule: Some("allow-curl".to_owned()),
            enabled: Some("maybe".to_owned()),
            ..attrs("toggle")
        };
        assert_eq!(bad_toggle.into_action(), None);

        Ok(())
    }

    #[test]
    fn dialog_and_fab_actions_parse_from_document_attributes() -> Result<(), E> {
        let name: RuleName = "allow-curl".parse()?;
        let edit = ActionAttrs {
            rule: Some("allow-curl".to_owned()),
            ..attrs("tidy-edit")
        };
        assert_eq!(
            edit.into_action(),
            Some(UiAction::Edit { name: name.clone() })
        );
        let delete = ActionAttrs {
            rule: Some("allow-curl".to_owned()),
            ..attrs("tidy-delete")
        };
        assert_eq!(delete.into_action(), Some(UiAction::Delete { name }));
        assert_eq!(
            attrs("bulk-export").into_action(),
            Some(UiAction::Bulk {
                action: BulkAction::Export,
            })
        );
        let page = ActionAttrs {
            index: Some("3".to_owned()),
            ..attrs("page")
        };
        assert_eq!(page.into_action(), Some(UiAction::Page { index: 3 }));
        let check = ActionAttrs {
            check: Some("nolog".to_owned()),
            ..attrs("editor-check")
        };
        assert_eq!(
            check.into_action(),
            Some(UiAction::EditorCheck {
                check: EditorCheck::Nolog,
            })
        );
        assert_eq!(attrs("fab-new").into_action(), Some(UiAction::FabNew));
        assert_eq!(attrs("fab-toggle").into_action(), Some(UiAction::FabToggle));
        assert_eq!(
            attrs("editor-cancel").into_action(),
            Some(UiAction::EditorCancel)
        );
        assert_eq!(
            attrs("import-cancel").into_action(),
            Some(UiAction::ImportCancel)
        );
        assert_eq!(attrs("unknown").into_action(), None);
        Ok(())
    }

    #[test]
    fn pending_labels_cover_each_operation() -> Result<(), E> {
        let name: RuleName = "allow-curl".parse()?;
        let toggle = PendingOp::Toggle {
            name: name.clone(),
            target: true,
        };
        assert_eq!(toggle.pending_label(), "Enabling allow-curl\u{2026}");
        assert_eq!(toggle.done_label(), "allow-curl enabled");
        assert_eq!(toggle.toggle_target(&name), Some(true));
        assert_eq!(
            PendingOp::Save {
                name: Some(name.clone()),
            }
            .done_label(),
            "Saved allow-curl"
        );
        assert_eq!(
            PendingOp::Save { name: None }.done_label(),
            "Saved new rule"
        );
        assert_eq!(
            PendingOp::Delete { name }.done_label(),
            "Deleted allow-curl"
        );
        assert_eq!(
            PendingOp::Bulk {
                action: BulkAction::Delete,
                count: 2,
            }
            .done_label(),
            "Deleted 2 rules"
        );
        assert_eq!(
            PendingOp::Import { count: 3 }.done_label(),
            "Imported 3 rule(s)"
        );
        Ok(())
    }

    #[test]
    fn rfc3339_formats_utc_timestamps() {
        assert_eq!(
            format_rfc3339_unix(1_700_000_000).as_deref(),
            Some("2023-11-14T22:13:20Z")
        );
        assert_eq!(
            format_rfc3339_unix(0).as_deref(),
            Some("1970-01-01T00:00:00Z")
        );
        assert_eq!(
            format_rfc3339_unix(1_709_164_800).as_deref(),
            Some("2024-02-29T00:00:00Z")
        );
        assert_eq!(format_rfc3339_unix(-1), None);
    }

    #[test]
    fn export_entry_uses_the_daemon_file_shape_and_round_trips() -> Result<(), E> {
        let rule = sample_rule()?;
        let entry = rule_file_entry(&rule).map_err(io::Error::other)?;
        assert_eq!(entry.file.created, "2023-11-14T22:13:20Z");
        assert_eq!(entry.file.updated, "");
        assert_eq!(entry.file.name, "allow-curl");
        assert_eq!(entry.file.action, "allow");
        assert_eq!(entry.file.duration, "always");
        assert_eq!(entry.file.operator.kind, "simple");
        assert_eq!(entry.file.operator.operand, "process.path");
        assert_eq!(entry.file.operator.data, "/usr/bin/curl");
        assert!(entry.file.enabled);
        let tmp = tempfile::tempdir()?;
        rules_io::write_rule(tmp.path(), &entry).map_err(io::Error::other)?;
        let files = rules_io::read_rules(tmp.path())?;
        let back = files.into_iter().next().ok_or("one file")?.outcome?;
        assert_eq!(back.file, entry.file);
        assert_eq!(back.dto, entry.dto);
        assert_eq!(back.rule, entry.rule);
        Ok(())
    }

    #[test]
    fn export_rejects_unsupported_creation_times() -> Result<(), E> {
        let mut rule = sample_rule()?;
        rule.created = -5;
        assert!(rule_file_entry(&rule).is_err());
        Ok(())
    }

    #[test]
    fn escape_leaves_editor_and_import_closed_after_rerender() -> Result<(), E> {
        use gpui::TestAppContext;

        let cx = TestAppContext::single();
        cx.update(|cx| -> Result<(), String> {
            let view =
                cx.new(|cx| RulesView::new(PathBuf::from("/nonexistent/informant-test.sock"), cx));
            view.update(cx, |view, cx| {
                view.busy = false;
                view.open_new_rule(cx);
            });
            let page = view
                .read(cx)
                .page
                .clone()
                .ok_or_else(|| "rules page missing".to_owned())?;
            let handle = page.read(cx).handle();
            assert_eq!(
                dialog_open(cx, &handle, "#rule-editor"),
                Some(true),
                "the rule editor opens as a modal"
            );
            let node = handle
                .query_selector(cx, "#rule-editor")
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "missing rule editor".to_owned())?;
            page.update(cx, |doc, cx| doc.close_dialog(node, cx))
                .map_err(|error| error.to_string())?;
            view.update(cx, super::RulesView::rerender);
            assert!(view.read(cx).editor.is_none(), "escape clears the editor");
            let handle = page.read(cx).handle();
            assert_eq!(
                handle
                    .query_selector(cx, "#rule-editor")
                    .map_err(|error| error.to_string())?,
                None,
                "the dismissed editor is not rebuilt"
            );

            view.update(cx, |view, cx| {
                view.busy = false;
                view.open_import(cx);
            });
            let handle = page.read(cx).handle();
            assert_eq!(
                dialog_open(cx, &handle, "#import-dialog"),
                Some(true),
                "the import dialog opens as a modal"
            );
            let node = handle
                .query_selector(cx, "#import-dialog")
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "missing import dialog".to_owned())?;
            page.update(cx, |doc, cx| doc.close_dialog(node, cx))
                .map_err(|error| error.to_string())?;
            view.update(cx, super::RulesView::rerender);
            assert!(view.read(cx).import.is_none(), "escape clears the import");
            let handle = page.read(cx).handle();
            assert_eq!(
                handle
                    .query_selector(cx, "#import-dialog")
                    .map_err(|error| error.to_string())?,
                None,
                "the dismissed import dialog is not rebuilt"
            );
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn error_status_does_not_double_the_code_prefix() {
        let error = describe_error("unavailable", "unavailable: daemon offline");
        let status = rules_unavailable_status(&error);
        assert_eq!(status, "rules unavailable: daemon offline");
        let vm = RulesVm::default();
        let page = RulesPage {
            vm: &vm,
            status: &status,
            usage_note: "",
            editor: None,
            import: None,
            fab_open: false,
        };
        let html = page_body(&page);
        assert!(html.contains("rules unavailable: daemon offline"));
        assert!(!html.contains("unavailable: unavailable:"));
        assert_eq!(html.matches("unavailable:").count(), 1);
    }
}
