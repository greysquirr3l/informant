//! Pure HTML body fragment for the Rules manager screen.
//!
//! Every label, count and relative time comes from the application view
//! models ([`RulesVm`], [`EditorVm`], [`ImportVm`]); this module only lays
//! them out and escapes every value that originated as text.

use std::fmt::Write as _;

use crate::application::rules_editor::EditorVm;
use crate::application::rules_view::{
    ImportVm, PageItem, RuleRowVm, RulesPage, RulesVm, SwitchState,
};
use crate::domain::value::Verdict;

/// Stylesheet for the Rules screen, also inlined into the monitor document.
pub(super) const RULES_CSS: &str = include_str!("../../../../assets/css/rules.css");

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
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

const fn disabled(flag: bool) -> &'static str {
    if flag { " disabled" } else { "" }
}

const fn checked(flag: bool) -> &'static str {
    if flag { " checked" } else { "" }
}

const fn selected(flag: bool) -> &'static str {
    if flag { " selected" } else { "" }
}

const fn aria_current(flag: bool) -> &'static str {
    if flag { " aria-current=\"page\"" } else { "" }
}

/// Render the full body fragment for the Rules page.
#[must_use]
pub fn body(page: &RulesPage<'_>) -> String {
    let mut out = String::with_capacity(8192);
    out.push_str("<style>\n");
    out.push_str(RULES_CSS);
    out.push_str("\n</style>\n<main class=\"rules-page\">\n");
    header(&mut out, page);
    filters(&mut out, page.vm);
    bulk(&mut out, page.vm);
    out.push_str("<div class=\"rules-body\">");
    tidy_panel(&mut out, page.vm);
    table(&mut out, page.vm);
    out.push_str("</div>");
    pager(&mut out, page.vm);
    fab(&mut out, page.fab_open, page.vm.locked);
    if let Some(editor) = page.editor {
        editor_dialog(&mut out, editor);
    }
    if let Some(import) = page.import {
        import_dialog(&mut out, import);
    }
    out.push_str("</main>");
    out
}

fn header(out: &mut String, page: &RulesPage<'_>) {
    let _ = write!(
        out,
        "<header class=\"rules-head\"><h1>Rules</h1>\
         <span class=\"rules-summary\">{}</span><span class=\"rules-spacer\"></span>\
         <span class=\"rules-status\" role=\"status\">{}</span></header>",
        escape(&page.vm.summary),
        escape(page.status),
    );
    if !page.usage_note.is_empty() {
        let _ = write!(
            out,
            "<p class=\"rules-usage\">{}</p>",
            escape(page.usage_note)
        );
    }
}

fn filters(out: &mut String, vm: &RulesVm) {
    out.push_str("<div class=\"rules-filters\" role=\"group\" aria-label=\"Quick filters\">");
    for chip in &vm.filters {
        let pressed = if chip.pressed { "true" } else { "false" };
        let _ = write!(
            out,
            "<button type=\"button\" class=\"fc\" data-action=\"filter\" \
             data-filter=\"{}\" aria-pressed=\"{pressed}\">\
             <span class=\"ck\" aria-hidden=\"true\">\u{2713}</span>{} \
             <span class=\"n\">{}</span></button>",
            escape(chip.key),
            escape(chip.label),
            escape(&chip.count_label),
        );
    }
    if vm.has_filters {
        out.push_str(
            "<button type=\"button\" class=\"fc clear-fc\" data-action=\"filter-clear\">\
             Clear filters</button>",
        );
    }
    out.push_str("</div>");
}

fn bulk(out: &mut String, vm: &RulesVm) {
    let none = vm.selected_count == 0 || vm.locked;
    let checked = if vm.all_selected { "true" } else { "false" };
    let _ = write!(
        out,
        "<div class=\"rules-bulk\">\
         <button type=\"button\" class=\"check\" role=\"checkbox\" aria-checked=\"{checked}\" \
         aria-label=\"Select all visible rules\" data-action=\"select-all\">\
         <span class=\"box\"><svg viewBox=\"0 0 24 24\"><path d=\"M3.5 12 L9 17.5 L20 6\"></path></svg></span>\
         Select all</button>"
    );
    for (action, label) in [
        ("bulk-enable", "Enable"),
        ("bulk-disable", "Disable"),
        ("bulk-delete", "Delete"),
        ("bulk-export", "Export"),
    ] {
        let _ = write!(
            out,
            "<button type=\"button\" class=\"btn neutral\" data-action=\"{action}\"{}>{label}</button>",
            disabled(none)
        );
    }
    let _ = write!(
        out,
        "<span class=\"sel\">{}</span></div>",
        escape(&vm.selected_label)
    );
}

fn tidy_panel(out: &mut String, vm: &RulesVm) {
    let tidy = &vm.tidy;
    out.push_str("<section class=\"tidy-panel\" id=\"tidy-panel\" aria-label=\"Tidy Up\"><div class=\"tidy-head\"><h2>Tidy Up</h2>");
    if !tidy.count_label.is_empty() {
        let _ = write!(
            out,
            "<span class=\"tidy-count\">{}</span>",
            escape(&tidy.count_label)
        );
    }
    out.push_str("</div>");
    if tidy.items.is_empty() {
        let _ = write!(out, "<p class=\"tidy-note\">{}</p>", escape(&tidy.note));
    } else {
        for item in &tidy.items {
            let budget = disabled(vm.locked);
            let _ = write!(
                out,
                "<div class=\"tidy-row\" data-tidy-rule=\"{rule}\"><div class=\"tidy-main\">\
                 <div class=\"tidy-title\"><span class=\"tidy-kind\" data-kind=\"{kind}\">{kind_label}</span>\
                 <span class=\"tidy-rule\">{rule}</span></div>",
                rule = escape(&item.rule),
                kind = escape(item.kind),
                kind_label = escape(item.kind_label),
            );
            if !item.because_label.is_empty() {
                let _ = write!(
                    out,
                    "<div class=\"tidy-detail tidy-because\">{}</div>",
                    escape(&item.because_label)
                );
            }
            let _ = write!(
                out,
                "<div class=\"tidy-detail\">{}</div></div><div class=\"tidy-actions\">\
                 <button type=\"button\" class=\"btn neutral\" data-action=\"tidy-edit\" \
                 data-rule=\"{rule}\"{budget}>Edit</button>\
                 <button type=\"button\" class=\"btn tonal\" data-action=\"tidy-delete\" \
                 data-rule=\"{rule}\"{budget}>Delete</button></div></div>",
                escape(&item.note),
                rule = escape(&item.rule),
                budget = budget,
            );
        }
        if !tidy.note.is_empty() {
            let _ = write!(out, "<p class=\"tidy-note\">{}</p>", escape(&tidy.note));
        }
    }
    out.push_str("</section>");
}

fn table(out: &mut String, vm: &RulesVm) {
    out.push_str(
        "<section class=\"rules-table\" aria-label=\"Rules\">\
         <div class=\"rules-row head\"><span class=\"cell\"></span><span class=\"cell\"></span>\
         <span class=\"cell\">Name</span><span class=\"cell\">Verdict</span>\
         <span class=\"cell\">Duration</span><span class=\"cell\">Operator</span>\
         <span class=\"cell\">Hits</span><span class=\"cell\">Last hit</span>\
         <span class=\"cell actions\">Actions</span></div>",
    );
    if vm.rows.is_empty() {
        let _ = write!(
            out,
            "<p class=\"rules-empty\">{}</p>",
            escape(&vm.empty_note)
        );
    } else {
        for row in &vm.rows {
            row_html(out, row);
        }
    }
    out.push_str("</section>");
}

fn row_html(out: &mut String, row: &RuleRowVm) {
    let name = escape(&row.name);
    let selected_attr = if row.selected { "true" } else { "false" };
    let (switch_class, switch_on, switch_next, action_label) = match row.switch {
        SwitchState::Off => ("switch", "false", "true", "Enable"),
        SwitchState::On => ("switch is-on", "true", "false", "Disable"),
        SwitchState::PendingOff => ("switch is-pending", "false", "true", "Enable"),
        SwitchState::PendingOn => ("switch is-on is-pending", "true", "false", "Disable"),
    };
    let _ = write!(
        out,
        "<div class=\"rules-row\" data-rule=\"{name}\">\
         <button type=\"button\" class=\"check rsel\" role=\"checkbox\" aria-checked=\"{selected_attr}\" \
         aria-label=\"Select {name}\" data-action=\"select\" data-rule=\"{name}\">\
         <span class=\"box\"><svg viewBox=\"0 0 24 24\"><path d=\"M3.5 12 L9 17.5 L20 6\"></path></svg></span></button>\
         <button type=\"button\" class=\"{switch_class}\" role=\"switch\" aria-checked=\"{switch_on}\" \
         aria-label=\"{action_label} {name}\" data-action=\"toggle\" data-rule=\"{name}\" \
         data-enabled=\"{switch_next}\"{switch_disabled}>\
         <span class=\"thumb\"><svg viewBox=\"0 0 24 24\"><polyline points=\"20 6 9 17 4 12\"></polyline></svg></span></button>\
         <div class=\"cell rules-name\"><span class=\"r-name\">{name}</span>",
        switch_disabled = disabled(row.switches_disabled),
    );
    if !row.description.is_empty() {
        let _ = write!(
            out,
            "<span class=\"r-desc\">{}</span>",
            escape(&row.description)
        );
    }
    if !row.chips.is_empty() {
        out.push_str("<span class=\"r-chips\">");
        for chip in &row.chips {
            let _ = write!(out, "<span class=\"chip\">{}</span>", escape(chip));
        }
        out.push_str("</span>");
    }
    let tone = match row.verdict {
        Verdict::Allow => "allow",
        Verdict::Deny | Verdict::Reject => "deny",
    };
    let budget = disabled(row.switches_disabled);
    let _ = write!(
        out,
        "</div>\
         <span class=\"cell rule-verdict {tone}\"><span class=\"dot {tone}\" aria-hidden=\"true\"></span>{verdict}</span>\
         <span class=\"cell\">{duration}</span>\
         <span class=\"cell\">{summary}</span>\
         <span class=\"cell num\">{hits}</span>\
         <span class=\"cell\">{last_hit}</span>\
         <span class=\"cell actions\">\
         <button type=\"button\" class=\"btn neutral\" data-action=\"edit\" data-rule=\"{name}\"{budget}>Edit</button>\
         <button type=\"button\" class=\"btn neutral\" data-action=\"delete\" data-rule=\"{name}\"{budget}>Delete</button>\
         </span></div>",
        verdict = escape(row.verdict_label),
        duration = escape(&row.duration_label),
        summary = escape(&row.summary),
        hits = escape(&row.hits_label),
        last_hit = escape(&row.last_hit_label),
    );
}

fn pager(out: &mut String, vm: &RulesVm) {
    let first = vm.page == 0;
    let last = vm.page + 1 >= vm.pages;
    let prev = vm.page.saturating_sub(1);
    let next = (vm.page + 1).min(vm.pages.saturating_sub(1));
    let last_index = vm.pages.saturating_sub(1);
    let _ = write!(
        out,
        "<footer class=\"rules-foot\"><p class=\"pager-label\">{}</p><span class=\"grow\"></span>\
         <nav class=\"pager\" aria-label=\"Pagination\">\
         <button type=\"button\" data-action=\"page\" data-index=\"0\" aria-label=\"First page\"{}>&laquo;</button>\
         <button type=\"button\" data-action=\"page\" data-index=\"{prev}\" aria-label=\"Previous page\"{}>&lsaquo;</button>\
         <span class=\"pages\">",
        escape(&vm.summary),
        disabled(first),
        disabled(first),
    );
    for item in &vm.page_items {
        match item {
            PageItem::Page { index, number } => {
                let current = aria_current(*index == vm.page);
                let _ = write!(
                    out,
                    "<button type=\"button\" data-action=\"page\" data-index=\"{index}\"{current}>{number}</button>"
                );
            }
            PageItem::Gap => out.push_str("<span class=\"gap\">\u{2026}</span>"),
        }
    }
    let _ = write!(
        out,
        "</span>\
         <button type=\"button\" data-action=\"page\" data-index=\"{next}\" aria-label=\"Next page\"{}>&rsaquo;</button>\
         <button type=\"button\" data-action=\"page\" data-index=\"{last_index}\" aria-label=\"Last page\"{}>&raquo;</button>\
         <p class=\"pager-label\">{}</p></nav></footer>",
        disabled(last),
        disabled(last),
        escape(&vm.page_label),
    );
}

fn fab(out: &mut String, open: bool, locked: bool) {
    let open_class = if open { "fab-menu open" } else { "fab-menu" };
    let expanded = if open { "true" } else { "false" };
    let budget = disabled(locked);
    let _ = write!(
        out,
        "<div class=\"rules-fab\"><div class=\"{open_class}\" id=\"rules-fab\">\
         <div class=\"item-list\">\
         <button type=\"button\" class=\"item\" data-action=\"fab-new\"{budget}>New rule</button>\
         <button type=\"button\" class=\"item\" data-action=\"fab-import\"{budget}>Import rules</button>\
         <button type=\"button\" class=\"item\" data-action=\"fab-blocklist\"{budget}>New blocklist</button>\
         </div>\
         <button type=\"button\" class=\"fab-btn\" data-action=\"fab-toggle\" \
         aria-label=\"Add\" aria-expanded=\"{expanded}\">+</button></div></div>",
    );
}

fn select_html(
    id: &str,
    name: &str,
    label: &str,
    options: &[crate::application::rules_editor::SelectOptionVm],
) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "<div class=\"rule-select\"><label for=\"{id}\">{}</label><select id=\"{id}\" name=\"{name}\">",
        escape(label)
    );
    for option in options {
        let _ = write!(
            out,
            "<option value=\"{}\"{}>{}</option>",
            escape(&option.value),
            selected(option.selected),
            escape(&option.label)
        );
    }
    out.push_str("</select></div>");
    out
}

fn text_field(
    wrapper_id: &str,
    input_id: &str,
    name: &str,
    label: &str,
    value: &str,
    extra: &str,
) -> String {
    let class = if value.is_empty() {
        "field"
    } else {
        "field has-text"
    };
    format!(
        "<div class=\"{class}\" id=\"{}\"><label for=\"{}\">{}</label>\
         <input id=\"{}\" name=\"{}\" type=\"text\" value=\"{}\" autocomplete=\"off\"{}></div>",
        escape(wrapper_id),
        escape(input_id),
        escape(label),
        escape(input_id),
        escape(name),
        escape(value),
        extra,
    )
}

fn editor_dialog(out: &mut String, editor: &EditorVm) {
    let _ = write!(
        out,
        "<dialog id=\"rule-editor\" class=\"rule-dialog\" aria-label=\"{}\">\
         <form id=\"rule-editor-form\" class=\"rule-form\">\
         <header class=\"rule-dialog-head\"><h2>{}</h2>\
         <button type=\"button\" class=\"btn neutral\" data-action=\"editor-cancel\" \
         aria-label=\"Close\">&#215;</button></header>",
        escape(editor.title),
        escape(editor.title),
    );
    if !editor.error.is_empty() {
        let _ = write!(
            out,
            "<p class=\"rule-error\" role=\"alert\">{}</p>",
            escape(&editor.error)
        );
    }
    out.push_str("<div class=\"rule-grid\">");
    let readonly = if editor.mode.is_edit() {
        " readonly"
    } else {
        ""
    };
    let name_extra = readonly;
    out.push_str(&text_field(
        "fld-name",
        "ed-name",
        "name",
        "Rule name",
        &editor.name,
        name_extra,
    ));
    out.push_str(&text_field(
        "fld-description",
        "ed-description",
        "description",
        "Description",
        &editor.description,
        "",
    ));
    out.push_str(&select_html(
        "ed-verdict",
        "verdict",
        "Verdict",
        &editor.verdict_options,
    ));
    out.push_str(&select_html(
        "ed-duration",
        "duration",
        "Duration",
        &editor.duration_options,
    ));
    for check in &editor.checks {
        let _ = write!(
            out,
            "<label class=\"check\" data-action=\"editor-check\" data-check=\"{key}\">\
             <input type=\"checkbox\" id=\"ed-{key}\" name=\"{key}\" value=\"on\"{checked}>\
             <span class=\"box\"><svg viewBox=\"0 0 24 24\"><path d=\"M3.5 12 L9 17.5 L20 6\"></path></svg></span>\
             {label}</label>",
            key = escape(check.key),
            checked = checked(check.checked),
            label = escape(check.label),
        );
    }
    out.push_str("</div>");
    match_section(out, editor);
    let _ = write!(
        out,
        "<section class=\"rule-preview\"><h3>Rule JSON</h3>\
         <pre id=\"rule-json\">{}</pre></section>\
         <footer class=\"rule-dialog-foot\">\
         <button type=\"button\" class=\"btn neutral\" data-action=\"editor-cancel\">Cancel</button>\
         <button type=\"submit\" class=\"btn primary\" id=\"rule-save\"{}>{}</button>\
         </footer></form></dialog>",
        escape(&editor.preview_json),
        disabled(editor.pending),
        escape(&editor.save_label),
    );
}

fn match_section(out: &mut String, editor: &EditorVm) {
    out.push_str("<section class=\"rule-section\"><h3>Match conditions</h3>");
    if !editor.operator.note.is_empty() {
        let _ = write!(
            out,
            "<p class=\"rule-lock\">{}</p>",
            escape(&editor.operator.note)
        );
    }
    out.push_str("<div class=\"rule-op-grid\">");
    for field in &editor.operator.fields {
        let class = match (editor.operator.locked, field.value.is_empty()) {
            (true, _) => "field is-disabled",
            (false, true) => "field",
            (false, false) => "field has-text",
        };
        let _ = write!(
            out,
            "<div class=\"{class}\" id=\"{}\"{}><label for=\"{}\"{}>{}</label>\
             <input id=\"{}\" name=\"{}\" type=\"text\" value=\"{}\" autocomplete=\"off\"{}></div>",
            escape(&field.wrapper_id),
            disabled(editor.operator.locked),
            escape(&field.input_id),
            disabled(editor.operator.locked),
            escape(field.label),
            escape(&field.input_id),
            escape(field.key),
            escape(&field.value),
            disabled(editor.operator.locked),
        );
    }
    out.push_str(
        "</div><p class=\"rule-hint\">Every filled condition must match (AND).</p></section>",
    );
}

fn import_dialog(out: &mut String, import: &ImportVm) {
    out.push_str(
        "<dialog id=\"import-dialog\" class=\"rule-dialog rule-dialog-sm\" aria-label=\"Import rules\">\
         <form id=\"import-form\" class=\"rule-form\">\
         <header class=\"rule-dialog-head\"><h2>Import rules</h2>\
         <button type=\"button\" class=\"btn neutral\" data-action=\"import-cancel\" \
         aria-label=\"Close\">&#215;</button></header>",
    );
    if !import.error.is_empty() {
        let _ = write!(
            out,
            "<p class=\"rule-error\" role=\"alert\">{}</p>",
            escape(&import.error)
        );
    }
    out.push_str(&text_field(
        "fld-import-path",
        "ed-import-path",
        "path",
        "Rule file or folder",
        &import.path,
        "",
    ));
    out.push_str(
        "<p class=\"rule-hint\">Absolute path to a rule file, or a folder of rule files, as \
         opensnitchd stores them (one JSON rule per file). Each rule is sent through the daemon \
         separately.</p>\
         <footer class=\"rule-dialog-foot\">\
         <button type=\"button\" class=\"btn neutral\" data-action=\"import-cancel\">Cancel</button>",
    );
    let label = if import.pending {
        "Importing\u{2026}"
    } else {
        "Import"
    };
    let _ = write!(
        out,
        "<button type=\"submit\" class=\"btn primary\" id=\"import-go\"{}>{label}</button>\
         </footer></form></dialog>",
        disabled(import.pending),
    );
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::application::rules_editor::RuleEditorState;
    use crate::application::rules_view::{QuickFilter, RulesBuild, build};
    use crate::domain::rule::{Operand, Operator, Rule};
    use crate::domain::value::{RuleDuration, RuleName, Verdict};

    type E = Box<dyn std::error::Error>;

    fn mk(name: &str, op: Operator, verdict: Verdict, precedence: bool) -> Result<Rule, E> {
        Ok(Rule {
            name: name.parse()?,
            description: format!("{name} desc"),
            enabled: true,
            precedence,
            nolog: false,
            verdict,
            duration: RuleDuration::Always,
            operator: op,
            created: 1_700_000_000,
        })
    }

    fn shadow_rules() -> Result<Vec<Rule>, E> {
        let curl = Operator::simple(Operand::ProcessPath, "/usr/bin/curl", false)?;
        Ok(vec![
            mk("allow-curl", curl.clone(), Verdict::Allow, false)?,
            mk("000-deny-curl", curl, Verdict::Deny, true)?,
        ])
    }

    fn build_vm(rules: &[Rule], filters: &BTreeSet<QuickFilter>) -> RulesVm {
        let selection: BTreeSet<RuleName> = BTreeSet::new();
        build(&RulesBuild {
            rules,
            usage: &[],
            usage_available: true,
            now_nanos: 1_700_000_000 * 1_000_000_000,
            filters,
            selection: &selection,
            pending: None,
            page: 0,
        })
    }

    #[test]
    fn body_renders_table_filters_tidy_and_pager() -> Result<(), E> {
        let rules = shadow_rules()?;
        let filters = BTreeSet::new();
        let vm = build_vm(&rules, &filters);
        let page = RulesPage {
            vm: &vm,
            status: "Loaded",
            usage_note: "Hits come from local history.",
            editor: None,
            import: None,
            fab_open: false,
        };
        let html = body(&page);
        assert!(html.contains("<h1>Rules</h1>"));
        assert!(html.contains("Loaded"));
        assert!(html.contains("Hits come from local history."));
        assert!(
            html.contains("data-action=\"filter\" data-filter=\"recent\" aria-pressed=\"false\"")
        );
        assert!(
            html.contains("<span class=\"n\">1</span>"),
            "tidy count chip"
        );
        assert!(html.contains("Tidy Up"));
        assert!(html.contains("allow-curl"));
        assert!(html.contains("000-deny-curl"));
        assert!(html.contains("Shadowed by 000-deny-curl"));
        assert!(html.contains("data-action=\"tidy-edit\" data-rule=\"allow-curl\""));
        assert!(html.contains("data-action=\"tidy-delete\" data-rule=\"allow-curl\""));
        assert!(html.contains("role=\"switch\" aria-checked=\"true\""));
        assert!(
            html.contains("data-action=\"toggle\" data-rule=\"allow-curl\" data-enabled=\"false\"")
        );
        assert!(html.contains("role=\"checkbox\" aria-checked=\"false\""));
        assert!(html.contains("data-action=\"select\" data-rule=\"allow-curl\""));
        assert!(html.contains("data-action=\"edit\" data-rule=\"allow-curl\""));
        assert!(html.contains("data-action=\"delete\" data-rule=\"allow-curl\""));
        assert!(html.contains("class=\"fab-menu\""), "FAB closed");
        assert!(html.contains("data-action=\"fab-new\""));
        assert!(html.contains("data-action=\"fab-import\""));
        assert!(html.contains("data-action=\"fab-blocklist\""));
        assert!(
            !html.contains("<span class=\"gap\">"),
            "one page has no ellipsis"
        );
        assert!(
            html.contains(
                "data-action=\"page\" data-index=\"0\" aria-label=\"First page\" disabled"
            )
        );
        assert!(html.contains("Page 1 of 1"));
        assert!(
            !html.contains("id=\"rule-editor\"") && !html.contains("id=\"import-dialog\""),
            "no dialog when none is open"
        );
        assert!(html.contains(".rules-page"), "rules stylesheet inlined");
        Ok(())
    }

    #[test]
    fn active_filter_and_pending_switch_render_state() -> Result<(), E> {
        let rules = shadow_rules()?;
        let mut filters = BTreeSet::new();
        filters.insert(QuickFilter::TidyFindings);
        let name: RuleName = "allow-curl".parse()?;
        let pending = crate::application::rules_view::PendingOp::Toggle {
            name,
            target: false,
        };
        let selection = BTreeSet::new();
        let vm = build(&RulesBuild {
            rules: &rules,
            usage: &[],
            usage_available: true,
            now_nanos: 1_700_000_000 * 1_000_000_000,
            filters: &filters,
            selection: &selection,
            pending: Some(&pending),
            page: 0,
        });
        let page = RulesPage {
            vm: &vm,
            status: "Disabling allow-curl\u{2026}",
            usage_note: "",
            editor: None,
            import: None,
            fab_open: true,
        };
        let html = body(&page);
        assert!(html.contains("data-filter=\"tidy\" aria-pressed=\"true\""));
        assert!(html.contains("data-action=\"filter-clear\""));
        assert!(
            html.contains("class=\"switch is-pending\""),
            "pending target drawn"
        );
        assert!(html.contains(
            "data-action=\"toggle\" data-rule=\"allow-curl\" data-enabled=\"true\" disabled"
        ));
        assert!(html.contains("data-action=\"bulk-delete\" disabled"));
        assert!(html.contains("data-action=\"fab-new\" disabled"));
        assert!(html.contains("class=\"fab-menu open\""));
        assert_eq!(
            vm.rows.len(),
            1,
            "only the tidy-flagged rule passes the filter"
        );
        Ok(())
    }

    #[test]
    fn dialogs_render_editor_fields_and_import_path() -> Result<(), E> {
        let rules = shadow_rules()?;
        let filters = BTreeSet::new();
        let vm = build_vm(&rules, &filters);
        let first = rules.first().ok_or("a rule")?;
        let mut editor_state = RuleEditorState::from_rule(first);
        editor_state.apply_form(&[
            ("description".to_owned(), "Updated".to_owned()),
            ("host".to_owned(), "example.com".to_owned()),
            ("precedence".to_owned(), "on".to_owned()),
        ])?;
        let editor = editor_state.vm(Some("name taken"), false);
        let import = ImportVm {
            path: "/home/user/rules".to_owned(),
            error: "not a folder".to_owned(),
            pending: false,
        };
        let page = RulesPage {
            vm: &vm,
            status: "",
            usage_note: "",
            editor: Some(&editor),
            import: Some(&import),
            fab_open: false,
        };
        let html = body(&page);
        assert!(html.contains("<dialog id=\"rule-editor\" class=\"rule-dialog\""));
        assert!(html.contains("Edit rule"));
        assert!(html.contains("name taken"));
        assert!(html.contains("class=\"field has-text\" id=\"fld-name\""));
        assert!(html.contains("id=\"ed-name\" name=\"name\" type=\"text\" value=\"allow-curl\""));
        assert!(
            html.contains(" readonly>"),
            "existing rule names stay fixed"
        );
        assert!(html.contains(
            "id=\"ed-description\" name=\"description\" type=\"text\" value=\"Updated\""
        ));
        assert!(html.contains("<label for=\"ed-verdict\">Verdict</label>"));
        assert!(html.contains("<option value=\"allow\" selected>Allow</option>"));
        assert!(html.contains("<option value=\"always\" selected>Always</option>"));
        assert!(html.contains("data-action=\"editor-check\" data-check=\"precedence\""));
        assert!(html.contains("id=\"ed-precedence\" name=\"precedence\" value=\"on\" checked"));
        assert!(html.contains("id=\"ed-host\" name=\"host\" type=\"text\" value=\"example.com\""));
        assert!(html.contains("id=\"rule-json\""));
        assert!(
            html.contains("&quot;name&quot;: &quot;allow-curl&quot;"),
            "JSON preview in dialog"
        );
        assert!(html.contains("Save rule"));
        assert!(html.contains("<dialog id=\"import-dialog\""));
        assert!(html.contains("not a folder"));
        assert!(html.contains(
            "id=\"ed-import-path\" name=\"path\" type=\"text\" value=\"/home/user/rules\""
        ));
        Ok(())
    }

    #[test]
    fn new_rule_dialog_editable_and_pending_save_disabled() -> Result<(), E> {
        let rules = shadow_rules()?;
        let filters = BTreeSet::new();
        let vm = build_vm(&rules, &filters);
        let editor_state = RuleEditorState::new(1_700_000_000);
        let editor = editor_state.vm(None, true);
        let page = RulesPage {
            vm: &vm,
            status: "",
            usage_note: "",
            editor: Some(&editor),
            import: None,
            fab_open: false,
        };
        let html = body(&page);
        assert!(html.contains("New rule"));
        assert!(!html.contains(" readonly>"), "new rule name is editable");
        assert!(html.contains("Saving\u{2026}"));
        assert!(html.contains("id=\"rule-save\" disabled"));
        assert!(html.contains("id=\"rule-json\""));
        Ok(())
    }

    #[test]
    fn body_escapes_untrusted_text() {
        let hostile = "<script>alert(\"x\")&'</script>";
        let vm = RulesVm {
            rows: vec![RuleRowVm {
                name: "safe-name".to_owned(),
                description: hostile.to_owned(),
                summary: hostile.to_owned(),
                verdict: Verdict::Deny,
                verdict_label: "Deny",
                duration_label: hostile.to_owned(),
                switch: SwitchState::Off,
                hits_label: hostile.to_owned(),
                last_hit_label: hostile.to_owned(),
                chips: vec![hostile],
                selected: false,
                switches_disabled: false,
            }],
            filters: Vec::new(),
            tidy: crate::application::rules_tidy::TidyVm::default(),
            total: 1,
            visible: 1,
            visible_names: Vec::new(),
            page: 0,
            pages: 1,
            page_items: vec![PageItem::Page {
                index: 0,
                number: 1,
            }],
            page_label: hostile.to_owned(),
            summary: hostile.to_owned(),
            selected_count: 0,
            selected_label: hostile.to_owned(),
            all_selected: false,
            locked: false,
            has_filters: false,
            empty_note: hostile.to_owned(),
        };
        let import = ImportVm {
            path: hostile.to_owned(),
            error: hostile.to_owned(),
            pending: false,
        };
        let page = RulesPage {
            vm: &vm,
            status: hostile,
            usage_note: hostile,
            editor: None,
            import: Some(&import),
            fab_open: false,
        };
        let html = body(&page);
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;alert(&quot;x&quot;)&amp;&#39;&lt;/script&gt;"));
        assert!(!html.contains("data-action=\"tidy-edit\" data-rule=\"allow-curl\""));
    }

    #[test]
    fn empty_table_explains_the_state() {
        let filters = BTreeSet::new();
        let vm = build_vm(&[], &filters);
        let page = RulesPage {
            vm: &vm,
            status: "",
            usage_note: "",
            editor: None,
            import: None,
            fab_open: false,
        };
        let html = body(&page);
        assert!(html.contains("No rules loaded"));
        assert!(!html.contains("data-action=\"toggle\""));
        assert!(
            !html.contains("data-action=\"bulk-delete\">"),
            "bulk actions disabled"
        );
        assert!(html.contains("data-action=\"bulk-delete\" disabled"));
    }
}
