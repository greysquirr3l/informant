//! Pure HTML body fragment for the Profiles screen and its rule editor.
//!
//! Every label, count and note comes from [`ProfilesVm`] and
//! [`ProfileEditorVm`]; this module only lays them out and escapes every
//! value that originated as a string on the wire.

use std::fmt::Write as _;

use crate::application::profile_view::{BindingRowVm, ProfileEditorVm, ProfileRowVm, ProfilesVm};

const PROFILES_CSS: &str = include_str!("../../../../assets/css/profiles.css");

/// Render the full body fragment for `vm`, an optional `editor` dialog and
/// the adapter's `status` line.
///
/// Both the view-model strings and `status` are HTML-escaped before
/// insertion.
#[must_use]
pub fn body(vm: &ProfilesVm, editor: Option<&ProfileEditorVm>, status: &str) -> String {
    let mut out = String::with_capacity(4096);
    out.push_str("<style>\n");
    out.push_str(PROFILES_CSS);
    out.push_str("\n</style>\n<main class=\"profiles-page\">\n");
    header(&mut out, vm, status);
    let _ = write!(
        out,
        "<p class=\"profiles-network\">{}</p>\n<div class=\"profiles-body\">\n",
        escape(&vm.network_label)
    );
    auto_switch(&mut out, vm);
    profiles(&mut out, vm);
    bindings(&mut out, vm);
    out.push_str("</div>\n</main>\n");
    if let Some(editor) = editor {
        editor_dialog(&mut out, editor);
    }
    out
}

fn header(out: &mut String, vm: &ProfilesVm, status: &str) {
    let _ = writeln!(
        out,
        "<header class=\"profiles-head\"><h1>Profiles</h1>\
         <span class=\"profiles-summary\">{}</span>\
         <span class=\"profiles-spacer\"></span>\
         <span class=\"profiles-status\" role=\"status\">{}</span>\
         <button type=\"button\" class=\"btn primary\" data-action=\"new-profile\">New profile</button>\
         </header>",
        escape(&vm.summary),
        escape(status),
    );
}

fn auto_switch(out: &mut String, vm: &ProfilesVm) {
    let class = if vm.auto_switch {
        "switch is-on"
    } else {
        "switch"
    };
    let checked = if vm.auto_switch { "true" } else { "false" };
    let next = if vm.auto_switch { "false" } else { "true" };
    let aria = if vm.auto_switch {
        "Turn auto-switch off"
    } else {
        "Turn auto-switch on"
    };
    let _ = writeln!(
        out,
        "<section class=\"profiles-section\" id=\"profiles-auto\">\
         <div class=\"profiles-auto-row\"><div class=\"profiles-auto-main\">\
         <h2>Auto-switch by network</h2>\
         <p class=\"profiles-note\">{}</p></div>\
         <button class=\"{class}\" type=\"button\" role=\"switch\" aria-checked=\"{checked}\" \
         aria-label=\"{aria}\" data-action=\"toggle-auto\" data-enabled=\"{next}\">\
         <span class=\"thumb\"><svg viewBox=\"0 0 24 24\"><polyline points=\"20 6 9 17 4 12\"></polyline></svg></span>\
         </button></div></section>",
        escape(&vm.auto_switch_note),
    );
}

fn profiles(out: &mut String, vm: &ProfilesVm) {
    out.push_str("<section class=\"profiles-section\" id=\"profiles-list\"><h2>Profiles</h2>\n");
    if vm.rows.is_empty() {
        out.push_str(
            "<p class=\"profiles-empty\">No profiles yet. Create one to group the rules it enables.</p>\n",
        );
    } else {
        out.push_str("<div class=\"profiles-list\">\n");
        for row in &vm.rows {
            row_html(out, row);
        }
        out.push_str("</div>\n");
    }
    out.push_str("</section>\n");
}

fn row_html(out: &mut String, row: &ProfileRowVm) {
    let name = escape(&row.name);
    let badge_class = if row.active {
        "profile-badge on"
    } else {
        "profile-badge"
    };
    let _ = write!(
        out,
        "<div class=\"profile-row\" data-profile=\"{name}\"><div class=\"profile-main\">\
         <div class=\"profile-title\"><span class=\"profile-name\">{name}</span>\
         <span class=\"{badge_class}\">{}</span></div>\
         <div class=\"profile-meta\"><span>{}</span>",
        escape(row.status_label),
        escape(&row.rules_label),
    );
    for rule in &row.rule_names {
        let _ = write!(out, "<span class=\"chip\">{}</span>", escape(rule));
    }
    if let Some(more) = &row.more_label {
        let _ = write!(out, "<span>{}</span>", escape(more));
    }
    out.push_str("</div></div><div class=\"profile-actions\">");
    if row.active {
        out.push_str("<button type=\"button\" class=\"btn neutral\" disabled>Active</button>");
    } else {
        let _ = write!(
            out,
            "<button type=\"button\" class=\"btn primary\" data-action=\"switch-profile\" data-name=\"{name}\">Switch</button>"
        );
    }
    let _ = writeln!(
        out,
        "<button type=\"button\" class=\"btn neutral\" data-action=\"edit-profile\" data-name=\"{name}\">Edit rules</button>\
         <button type=\"button\" class=\"btn neutral\" data-action=\"delete-profile\" data-name=\"{name}\">Delete</button>\
         </div></div>"
    );
}

fn bindings(out: &mut String, vm: &ProfilesVm) {
    out.push_str(
        "<section class=\"profiles-section\" id=\"profiles-bindings\"><h2>Network bindings</h2>\n",
    );
    if vm.bindings.is_empty() {
        out.push_str(
            "<p class=\"profiles-empty\">No network bindings yet. Bind a connection below, then turn auto-switch on.</p>\n",
        );
    } else {
        out.push_str("<div class=\"profiles-bindings-list\">\n");
        for binding in &vm.bindings {
            binding_row(out, binding);
        }
        out.push_str("</div>\n");
    }
    if !vm.binding_note.is_empty() {
        let _ = writeln!(
            out,
            "<p class=\"profiles-note\">{}</p>",
            escape(&vm.binding_note)
        );
    }
    binding_form(out, vm);
    out.push_str("</section>\n");
}

fn binding_row(out: &mut String, binding: &BindingRowVm) {
    let connection = escape(&binding.connection_id);
    let _ = writeln!(
        out,
        "<div class=\"profiles-binding-row\"><span class=\"profiles-binding-label\">{}</span>\
         <button type=\"button\" class=\"btn neutral\" data-action=\"remove-binding\" \
         data-connection-id=\"{connection}\">Remove</button></div>",
        escape(&binding.label),
    );
}

fn binding_form(out: &mut String, vm: &ProfilesVm) {
    let disabled = disabled(vm.bindings_disabled);
    let _ = write!(
        out,
        "<form id=\"binding-form\" class=\"profiles-bind\">\
         <div class=\"profiles-field\"><label for=\"bind-connection\">Connection id</label>\
         <input id=\"bind-connection\" name=\"connection_id\" type=\"text\" value=\"\" \
         autocomplete=\"off\"{disabled}></div>\
         <div class=\"profiles-select\"><label for=\"bind-profile\">Profile</label>\
         <select id=\"bind-profile\" name=\"profile\"{disabled}>"
    );
    for name in &vm.profile_names {
        let _ = write!(out, "<option value=\"{0}\">{0}</option>", escape(name));
    }
    let _ = writeln!(
        out,
        "</select></div>\
         <button type=\"submit\" class=\"btn primary\"{disabled}>Bind</button></form>"
    );
}

fn editor_dialog(out: &mut String, editor: &ProfileEditorVm) {
    let title = escape(editor.title);
    let _ = write!(
        out,
        "<dialog id=\"profile-editor\" class=\"profile-dialog\" aria-label=\"{title}\">\
         <form id=\"profile-editor-form\" class=\"profile-form\">\
         <header class=\"profile-dialog-head\"><h2>{title}</h2>\
         <button type=\"button\" class=\"btn neutral\" data-action=\"editor-cancel\" \
         aria-label=\"Close\">&#215;</button></header>"
    );
    if !editor.error.is_empty() {
        let _ = write!(
            out,
            "<p class=\"profile-error\" role=\"alert\">{}</p>",
            escape(&editor.error)
        );
    }
    let readonly = if editor.name_readonly {
        " readonly"
    } else {
        ""
    };
    let _ = write!(
        out,
        "<div class=\"profiles-field\"><label for=\"profile-name\">Profile name</label>\
         <input id=\"profile-name\" name=\"name\" type=\"text\" value=\"{}\" \
         autocomplete=\"off\"{readonly}></div>",
        escape(&editor.name),
    );
    out.push_str("<section class=\"profiles-rules-pick\"><h3>Rules enabled</h3>");
    if !editor.rules_note.is_empty() {
        let _ = write!(
            out,
            "<p class=\"profiles-note\">{}</p>",
            escape(&editor.rules_note)
        );
    }
    if !editor.rule_choices.is_empty() {
        out.push_str("<div class=\"profiles-rule-grid\">");
        for (index, choice) in editor.rule_choices.iter().enumerate() {
            let name = escape(&choice.name);
            let checked = checked(choice.checked);
            let _ = write!(
                out,
                "<label class=\"check profile-rule\" data-action=\"toggle-rule\" data-index=\"{index}\">\
                 <input type=\"checkbox\" id=\"profile-rule-{index}\" name=\"rule\" value=\"{name}\"{checked}>\
                 <span class=\"box\"><svg viewBox=\"0 0 24 24\"><path d=\"M3.5 12 L9 17.5 L20 6\"></path></svg></span>\
                 <span class=\"profile-rule-name\">{name}</span></label>"
            );
        }
        out.push_str("</div>");
    }
    let _ = writeln!(
        out,
        "</section><footer class=\"profile-dialog-foot\">\
         <button type=\"button\" class=\"btn neutral\" data-action=\"editor-cancel\">Cancel</button>\
         <button type=\"submit\" class=\"btn primary\" id=\"profile-save\"{}>{}</button>\
         </footer></form></dialog>",
        disabled(editor.save_disabled),
        escape(editor.save_label),
    );
}

const fn disabled(on: bool) -> &'static str {
    if on { " disabled" } else { "" }
}

const fn checked(on: bool) -> &'static str {
    if on { " checked" } else { "" }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::ipc::{NetworkBindingDto, ProfileDto, ProfilesDto};
    use crate::application::profile_view::{RuleChoiceVm, build};

    fn sample_vm() -> ProfilesVm {
        build(&ProfilesDto {
            profiles: vec![
                ProfileDto {
                    name: "Home".into(),
                    rules: vec!["allow-a".into()],
                    active: true,
                },
                ProfileDto {
                    name: "Work".into(),
                    rules: vec!["allow-b".into(), "allow-c".into()],
                    active: false,
                },
            ],
            active: Some("Home".into()),
            auto_switch: true,
            bindings: vec![NetworkBindingDto {
                connection_id: "HomeWiFi".into(),
                profile: "Home".into(),
            }],
            current_network: Some("HomeWiFi".into()),
        })
    }

    fn sample_editor() -> ProfileEditorVm {
        ProfileEditorVm {
            title: "Edit profile",
            name: "Home".into(),
            name_readonly: true,
            rule_choices: vec![
                RuleChoiceVm {
                    name: "allow-a".into(),
                    checked: true,
                },
                RuleChoiceVm {
                    name: "allow-b".into(),
                    checked: false,
                },
            ],
            rules_note: String::new(),
            save_label: "Save rules",
            error: String::new(),
            save_disabled: false,
        }
    }

    #[test]
    fn body_renders_view_model_strings_and_actions() {
        let vm = sample_vm();
        let html = body(&vm, Some(&sample_editor()), "Loaded");
        assert!(html.contains("2 profiles · Home active"));
        assert!(html.contains("Current network: HomeWiFi"));
        assert!(html.contains("HomeWiFi → Home"));
        assert!(html.contains("data-action=\"switch-profile\" data-name=\"Work\""));
        assert!(html.contains("data-action=\"edit-profile\" data-name=\"Home\""));
        assert!(html.contains("data-action=\"delete-profile\" data-name=\"Work\""));
        assert!(html.contains("disabled>Active</button>"));
        assert!(html.contains("aria-checked=\"true\""));
        assert!(html.contains("data-action=\"toggle-auto\" data-enabled=\"false\""));
        assert!(html.contains("data-action=\"remove-binding\" data-connection-id=\"HomeWiFi\""));
        assert!(html.contains("<option value=\"Home\">Home</option>"));
        assert!(html.contains("id=\"profile-editor\""));
        assert!(html.contains("data-action=\"toggle-rule\" data-index=\"0\""));
        assert!(html.contains("name=\"rule\" value=\"allow-a\" checked"));
        assert!(html.contains("name=\"rule\" value=\"allow-b\">"));
        assert!(html.contains("id=\"profile-save\">Save rules</button>"));
        assert!(html.contains("Loaded"));
    }

    #[test]
    fn empty_profiles_disable_binding_and_hide_dialog() {
        let vm = build(&ProfilesDto::default());
        let html = body(&vm, None, "");
        assert!(html.contains("No profiles yet"));
        assert!(html.contains("No network bindings yet"));
        assert!(html.contains("Create a profile before binding a network."));
        assert!(html.contains("id=\"bind-connection\""));
        assert!(html.contains("disabled>Bind</button>"));
        assert!(!html.contains("id=\"profile-editor\""));
        assert!(!html.contains("data-action=\"switch-profile\""));
    }

    #[test]
    fn body_escapes_every_untrusted_field() {
        let hostile = "<script>alert(\"x\")&'</script>";
        let vm = ProfilesVm {
            rows: vec![ProfileRowVm {
                name: hostile.into(),
                active: false,
                status_label: "Inactive",
                rules_label: hostile.into(),
                rule_names: vec![hostile.into()],
                more_label: Some(hostile.into()),
            }],
            bindings: vec![BindingRowVm {
                connection_id: hostile.into(),
                profile: hostile.into(),
                label: hostile.into(),
            }],
            auto_switch: false,
            auto_switch_note: hostile.into(),
            summary: hostile.into(),
            network_label: hostile.into(),
            binding_note: hostile.into(),
            bindings_disabled: false,
            profile_names: vec![hostile.into()],
        };
        let editor = ProfileEditorVm {
            title: "New profile",
            name: hostile.into(),
            name_readonly: false,
            rule_choices: vec![RuleChoiceVm {
                name: hostile.into(),
                checked: false,
            }],
            rules_note: hostile.into(),
            save_label: "Create profile",
            error: hostile.into(),
            save_disabled: false,
        };
        let html = body(&vm, Some(&editor), hostile);
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;alert(&quot;x&quot;)&amp;&#39;&lt;/script&gt;"));
        assert!(html.contains("data-name=\"&lt;script&gt;"));
        assert!(html.contains("data-connection-id=\"&lt;script&gt;"));
    }
}
