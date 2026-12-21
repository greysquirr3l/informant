//! The prompt window's document: body HTML and page document generation.
//!
//! Every label, option and default comes from the domain [`PromptView`]; this
//! module only places those strings in the card and escapes them. The selection
//! state is kept here separately so a click or key press changes the checked
//! radio, the duration label and the details section without touching the view.

use std::fmt::Write as _;

use crate::adapters::primary::gui::assets::prompt_document;
use crate::adapters::primary::gui::theme::ThemeMode;
use crate::application::ipc::PendingDto;
use crate::domain::prompt::PromptView;
use crate::domain::rule::RuleScope;
use crate::domain::value::RuleDuration;

/// The mutable choices of the prompt card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PromptUiState {
    /// Scope currently picked in the radios.
    pub(super) selected_scope: RuleScope,
    /// Duration currently shown on the dropdown.
    pub(super) selected_duration: RuleDuration,
    /// Whether the info button has opened the details section.
    pub(super) details_open: bool,
    /// A transient message from the agent or the document engine.
    pub(super) notice: Option<String>,
}

impl PromptUiState {
    /// Start from the view's preselected scope and duration.
    #[must_use]
    pub(super) fn initial(view: &PromptView) -> Self {
        let scope = view
            .scope_options
            .iter()
            .find(|o| o.selected)
            .or_else(|| view.scope_options.first())
            .map_or(RuleScope::ProcessAndHost, |o| o.scope);
        let duration = view
            .duration_options
            .iter()
            .find(|o| o.selected)
            .or_else(|| view.duration_options.first())
            .map_or(RuleDuration::Always, |o| o.duration);
        Self {
            selected_scope: scope,
            selected_duration: duration,
            details_open: false,
            notice: None,
        }
    }

    /// Keep the user's choice when a poll refreshes the view, falling back to
    /// the view's default only if the option disappeared.
    pub(super) fn reconcile(&mut self, view: &PromptView) {
        if !view
            .scope_options
            .iter()
            .any(|o| o.scope == self.selected_scope)
        {
            self.selected_scope = Self::initial(view).selected_scope;
        }
        if !view
            .duration_options
            .iter()
            .any(|o| o.duration == self.selected_duration)
        {
            self.selected_duration = Self::initial(view).selected_duration;
        }
    }
}

/// The scope a keyboard digit 1-4 selects, counted in `scope_options` order.
#[must_use]
pub(super) fn scope_for_digit(view: &PromptView, digit: u8) -> Option<RuleScope> {
    if !(1..=4).contains(&digit) {
        return None;
    }
    let index = usize::from(digit).checked_sub(1)?;
    view.scope_options.get(index).map(|o| o.scope)
}

/// What a key press asks the prompt window to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyAction {
    /// Answer allow.
    Allow,
    /// Answer deny.
    Deny,
    /// Close the window without answering.
    Close,
    /// Select the scope option numbered 1-4.
    Scope(u8),
}

/// Maps a key name to its prompt action.
#[must_use]
pub(super) fn key_action(key: &str) -> Option<KeyAction> {
    match key.to_ascii_lowercase().as_str() {
        "a" => Some(KeyAction::Allow),
        "d" => Some(KeyAction::Deny),
        "escape" => Some(KeyAction::Close),
        "1" => Some(KeyAction::Scope(1)),
        "2" => Some(KeyAction::Scope(2)),
        "3" => Some(KeyAction::Scope(3)),
        "4" => Some(KeyAction::Scope(4)),
        _ => None,
    }
}

/// Escapes text for an HTML text node or a double-quoted attribute.
#[must_use]
pub(super) fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

const fn checked(on: bool) -> &'static str {
    if on { " checked" } else { "" }
}

const fn selected_attr(on: bool) -> &'static str {
    if on { "true" } else { "false" }
}

fn badge_parts(view: &PromptView, pending: &[PendingDto]) -> (String, String) {
    if view.pending_badge.is_none() {
        return (String::new(), String::new());
    }
    let badge = view
        .pending_badge
        .as_deref()
        .map_or_else(String::new, |badge| {
            let badge = escape_html(badge);
            format!(
                "<button id=\"pending-badge\" class=\"p-badge\" type=\"button\" popovertarget=\"pending-menu\" aria-label=\"Other pending prompts\">{badge}</button>"
            )
        });
    let mut items = String::new();
    for entry in pending {
        if entry.prompt_id == view.id.0 {
            continue;
        }
        let process = escape_html(&entry.process);
        let destination = escape_html(&entry.destination);
        let _ = write!(
            items,
            "<button class=\"menu-item p-pending-item\" type=\"button\" data-prompt-id=\"{}\"><span class=\"p-pending-proc\">{process}</span><span class=\"p-pending-dest\">{destination}</span></button>",
            entry.prompt_id
        );
    }
    let menu = format!(
        "<div id=\"pending-menu\" popover class=\"menu p-menu p-pending-menu p-menu-end\" style=\"position-anchor: --prompt-head\">{items}</div>"
    );
    (badge, menu)
}

fn status_markup(view: &PromptView) -> String {
    view.status_line
        .as_deref()
        .map_or_else(String::new, |status| {
            format!(
                "<div class=\"p-status\" role=\"status\">{}</div>",
                escape_html(status)
            )
        })
}

fn scope_parts(view: &PromptView, ui: &PromptUiState) -> (String, String) {
    let Some((first, rest)) = view.scope_options.split_first() else {
        return (String::new(), String::new());
    };
    let first_wire = crate::application::prompt_wire::scope_to_wire(first.scope);
    let first_label = escape_html(&first.label);
    let mut scope_html = format!(
        "<label class=\"p-scope\" data-scope=\"{first_wire}\" data-scope-first=\"true\"><input type=\"radio\" name=\"p-scope\" value=\"{first_wire}\"{}><span class=\"p-scope-text\">{first_label}</span></label>",
        checked(ui.selected_scope == first.scope)
    );
    let Some(shown) = rest
        .iter()
        .find(|o| o.scope == ui.selected_scope)
        .or_else(|| rest.iter().find(|o| o.selected))
        .or_else(|| rest.first())
    else {
        return (scope_html, String::new());
    };
    let shown_wire = crate::application::prompt_wire::scope_to_wire(shown.scope);
    let shown_label = escape_html(&shown.label);
    let _ = write!(
        scope_html,
        "<div class=\"p-scope-row\"><label class=\"p-scope\" data-scope=\"{shown_wire}\"><input type=\"radio\" name=\"p-scope\" value=\"{shown_wire}\" aria-label=\"{shown_label}\"{}></label><button type=\"button\" class=\"p-scope-trigger\" popovertarget=\"scope-menu\" style=\"anchor-name: --prompt-scope\" aria-label=\"Choose scope\"><span>{shown_label}</span><svg viewBox=\"0 0 24 24\"><use href=\"#p-chev\"/></svg></button></div>",
        checked(ui.selected_scope == shown.scope)
    );
    let mut items = String::new();
    for option in rest {
        let wire = crate::application::prompt_wire::scope_to_wire(option.scope);
        let label = escape_html(&option.label);
        let selected = ui.selected_scope == option.scope;
        let _ = write!(
            items,
            "<button class=\"menu-item p-scope-item\" type=\"button\" data-scope=\"{wire}\" aria-selected=\"{}\">{label}</button>",
            selected_attr(selected)
        );
    }
    let menu = format!(
        "<div id=\"scope-menu\" popover class=\"menu p-menu\" style=\"position-anchor: --prompt-scope\">{items}</div>"
    );
    (scope_html, menu)
}

fn duration_parts(view: &PromptView, ui: &PromptUiState) -> (String, String) {
    if view.duration_options.is_empty() {
        return (String::new(), String::new());
    }
    let shown = view
        .duration_options
        .iter()
        .find(|o| o.duration == ui.selected_duration)
        .or_else(|| view.duration_options.iter().find(|o| o.selected))
        .or_else(|| view.duration_options.first());
    let label = shown.map_or("", |o| o.label.as_str());
    let label = escape_html(label);
    let mut items = String::new();
    for option in &view.duration_options {
        let wire = option.duration.to_string();
        let label = escape_html(&option.label);
        let selected = ui.selected_duration == option.duration;
        let _ = write!(
            items,
            "<button class=\"menu-item p-duration-item\" type=\"button\" data-duration=\"{wire}\" aria-selected=\"{}\">{label}</button>",
            selected_attr(selected)
        );
    }
    let toggle = format!(
        "<button id=\"duration-toggle\" class=\"p-duration\" type=\"button\" popovertarget=\"duration-menu\" style=\"anchor-name: --prompt-duration\" aria-label=\"Choose duration\"><span>{label}</span><svg viewBox=\"0 0 24 24\"><use href=\"#p-chev\"/></svg></button>"
    );
    let menu = format!(
        "<div id=\"duration-menu\" popover class=\"menu p-menu\" style=\"position-anchor: --prompt-duration\">{items}</div>"
    );
    (toggle, menu)
}

fn details_markup(ui: &PromptUiState, destination: &str, process_path: &str) -> String {
    if !ui.details_open {
        return String::new();
    }
    format!(
        "<div class=\"p-details\"><div class=\"p-detail-row\"><span class=\"p-k\">Destination</span><span class=\"p-v\">{destination}</span></div><div class=\"p-detail-row\"><span class=\"p-k\">Process</span><span class=\"p-v\">{process_path}</span></div></div>"
    )
}

fn notice_markup(ui: &PromptUiState) -> String {
    ui.notice.as_deref().map_or_else(String::new, |notice| {
        format!(
            "<div class=\"p-notice\" role=\"alert\">{}</div>",
            escape_html(notice)
        )
    })
}

/// The body fragment of the prompt card.
#[must_use]
pub(super) fn render_body(view: &PromptView, ui: &PromptUiState, pending: &[PendingDto]) -> String {
    let headline = escape_html(&view.headline);
    let destination = escape_html(&view.destination);
    let process_path = escape_html(&view.process_path);
    let (badge_html, pending_menu) = badge_parts(view, pending);
    let status_html = status_markup(view);
    let (scope_html, scope_menu) = scope_parts(view, ui);
    let (duration_html, duration_menu) = duration_parts(view, ui);
    let details_html = details_markup(ui, &destination, &process_path);
    let notice_html = notice_markup(ui);

    // TODO(T22): enable the add-user-rule and advanced-editor buttons once
    // the rules editor has a backend to open; they ship disabled until then.
    format!(
        "<svg width=\"0\" height=\"0\" style=\"position:absolute\" aria-hidden=\"true\">\
<symbol id=\"p-app\" viewBox=\"0 0 24 24\"><rect x=\"4\" y=\"5\" width=\"16\" height=\"14\" rx=\"3\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.8\"/><path d=\"M4 9h16\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.8\"/></symbol>\
<symbol id=\"p-chev\" viewBox=\"0 0 24 24\"><path d=\"M8 9l4-4 4 4M8 15l4 4 4-4\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2.2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/></symbol>\
<symbol id=\"p-personadd\" viewBox=\"0 0 24 24\"><circle cx=\"10\" cy=\"8\" r=\"3\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.8\"/><path d=\"M4 20c0-3 3-5 6-5s6 2 6 5M19 8v6M16 11h6\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.8\" stroke-linecap=\"round\"/></symbol>\
<symbol id=\"p-info\" viewBox=\"0 0 24 24\"><circle cx=\"12\" cy=\"12\" r=\"9\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.8\"/><path d=\"M12 11v6M12 7.5v.5\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.8\" stroke-linecap=\"round\"/></symbol>\
<symbol id=\"p-pencil\" viewBox=\"0 0 24 24\"><path d=\"M4 20l4-1 11-11-3-3L5 16l-1 4z\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.8\" stroke-linejoin=\"round\"/></symbol>\
</svg>\
<div class=\"p-card\">\
<div class=\"p-icon\" aria-hidden=\"true\"><svg viewBox=\"0 0 24 24\"><use href=\"#p-app\"/></svg></div>\
<header class=\"p-head\" style=\"anchor-name: --prompt-head\">\
<div class=\"p-headline\"><span class=\"p-headline-text\">{headline}</span>{badge_html}</div>\
{status_html}\
<div class=\"p-strip\" role=\"toolbar\" aria-label=\"Prompt actions\">\
<button id=\"p-user-rule\" class=\"p-icon-btn p-icon-btn-off\" type=\"button\" aria-label=\"Add rule for a user\" disabled><svg viewBox=\"0 0 24 24\"><use href=\"#p-personadd\"/></svg></button>\
<button id=\"p-info\" class=\"p-icon-btn\" type=\"button\" aria-label=\"Details\" aria-pressed=\"{info_pressed}\"><svg viewBox=\"0 0 24 24\"><use href=\"#p-info\"/></svg></button>\
<button id=\"p-advanced\" class=\"p-icon-btn p-icon-btn-off\" type=\"button\" aria-label=\"Advanced rule editor\" disabled><svg viewBox=\"0 0 24 24\"><use href=\"#p-pencil\"/></svg></button>\
</div>\
</header>\
<div class=\"p-body\">\
<div class=\"p-duration-row\">{duration_html}</div>\
<div class=\"p-scope-list\">{scope_html}</div>\
{details_html}\
{notice_html}\
<div class=\"p-actions\">\
<button id=\"deny-btn\" class=\"btn tonal p-deny\" type=\"button\">Deny</button>\
<button id=\"allow-btn\" class=\"btn primary p-allow\" type=\"button\">Allow</button>\
</div>\
</div>\
</div>\
{pending_menu}\
{scope_menu}\
{duration_menu}",
        info_pressed = selected_attr(ui.details_open),
    )
}

/// The full document for the prompt card.
#[must_use]
pub(super) fn document(
    view: &PromptView,
    ui: &PromptUiState,
    pending: &[PendingDto],
    mode: ThemeMode,
    reduce_motion: bool,
) -> String {
    prompt_document(&render_body(view, ui, pending), mode, reduce_motion)
}
