//! Pure HTML body fragment for the Blocklists screen.
//!
//! Every label, count and relative time comes from [`BlocklistsVm`]; this
//! module only lays them out and escapes every value that originated as a
//! string on the wire.

use std::fmt::Write as _;

use crate::application::blocklist_view::{BlocklistsVm, CadenceOption, RowVm, SuggestionVm};

const BLOCKLISTS_CSS: &str = include_str!("../../../../assets/css/blocklists.css");

/// Render the full body fragment for `vm` and `status`.
///
/// `status` is the adapter's own line (loading, command result, error); both
/// it and every view-model string are HTML-escaped before insertion.
#[must_use]
pub fn body(vm: &BlocklistsVm, status: &str) -> String {
    let mut out = String::new();
    out.push_str("<style>\n");
    out.push_str(BLOCKLISTS_CSS);
    out.push_str("\n</style>\n<main class=\"bl-page\">\n<header class=\"bl-head\">");
    out.push_str("<h1>Blocklists</h1><span class=\"bl-summary\">");
    out.push_str(&escape(&vm.summary));
    out.push_str("</span><span class=\"bl-spacer\"></span>");
    out.push_str("<span class=\"bl-status\" role=\"status\">");
    out.push_str(&escape(status));
    out.push_str("</span></header>\n");
    out.push_str("<section id=\"bl-subs\" class=\"bl-section\"><h2>Subscriptions</h2>\n");
    if vm.rows.is_empty() {
        out.push_str(
            "<p class=\"bl-empty\">No subscriptions yet. Add one from the suggestions below.</p>\n",
        );
    } else {
        out.push_str("<div class=\"bl-list\">\n");
        for row in &vm.rows {
            out.push_str(&row_html(row));
        }
        out.push_str("</div>\n");
    }
    out.push_str("</section>\n");
    out.push_str("<section id=\"bl-suggestions\" class=\"bl-section\"><h2>Suggested lists</h2>\n");
    if vm.suggestions.is_empty() {
        out.push_str("<p class=\"bl-empty\">No suggestions available.</p>\n");
    } else {
        out.push_str("<div class=\"bl-list\">\n");
        for (index, suggestion) in vm.suggestions.iter().enumerate() {
            out.push_str(&suggestion_html(index, suggestion, &vm.cadence_options));
        }
        out.push_str("</div>\n");
    }
    out.push_str("</section>\n</main>");
    out
}

fn row_html(row: &RowVm) -> String {
    let name = escape(&row.name);
    let aria = if row.enabled {
        format!("Disable {}", row.name)
    } else {
        format!("Enable {}", row.name)
    };
    let (toggle_class, checked, next_state, badge_class, badge_text) = if row.enabled {
        ("switch is-on", "true", "false", "bl-badge on", "Enabled")
    } else {
        ("switch", "false", "true", "bl-badge", "Disabled")
    };
    format!(
        concat!(
            "<div class=\"bl-row\" data-subscription=\"{name}\">",
            "<div class=\"bl-main\">",
            "<div class=\"bl-name\">{name}</div>",
            "<div class=\"bl-sub\">{url}</div>",
            "<div class=\"bl-meta\">",
            "<span class=\"chip\">{kind}</span>",
            "<span class=\"chip\">{schedule}</span>",
            "<span class=\"{badge_class}\">{badge_text}</span>",
            "<span>{entries}</span><span>{refreshed}</span>",
            "</div></div>",
            "<div class=\"bl-actions\">",
            "<button class=\"btn neutral\" type=\"button\" data-action=\"refresh\" data-name=\"{name}\">Refresh now</button>",
            "<button class=\"{toggle_class}\" type=\"button\" role=\"switch\" aria-checked=\"{checked}\" aria-label=\"{aria}\" data-action=\"toggle\" data-name=\"{name}\" data-enabled=\"{next_state}\">",
            "<span class=\"thumb\"><svg viewBox=\"0 0 24 24\"><polyline points=\"20 6 9 17 4 12\"></polyline></svg></span>",
            "</button></div></div>\n"
        ),
        name = name,
        url = escape(&row.url),
        kind = escape(row.kind_label),
        schedule = escape(row.schedule_label),
        badge_class = badge_class,
        badge_text = badge_text,
        entries = escape(&row.entries_label),
        refreshed = escape(&row.refreshed_label),
        toggle_class = toggle_class,
        checked = checked,
        aria = escape(&aria),
        next_state = next_state,
    )
}

fn suggestion_html(
    index: usize,
    suggestion: &SuggestionVm,
    cadence_options: &[CadenceOption],
) -> String {
    let mut options = String::new();
    for option in cadence_options {
        let selected = if option.selected { " selected" } else { "" };
        let _ = write!(
            options,
            "<option value=\"{}\"{}>{}</option>",
            escape(option.value),
            selected,
            escape(option.label)
        );
    }
    format!(
        concat!(
            "<div class=\"bl-row\">",
            "<div class=\"bl-main\">",
            "<div class=\"bl-name\">{name}</div>",
            "<div class=\"bl-sub\">{description}</div>",
            "<div class=\"bl-sub\">{url}</div>",
            "<div class=\"bl-meta\">",
            "<span class=\"chip\">{topic}</span>",
            "<span class=\"chip\">{kind}</span>",
            "<span class=\"chip\">{schedule}</span>",
            "</div></div>",
            "<div class=\"bl-actions\">",
            "<label class=\"bl-cadence\" title=\"Suggested cadence: {schedule}\"><span class=\"bl-cadence-label\">Refresh</span><select id=\"bl-refresh-{index}\" class=\"bl-select\" aria-label=\"Refresh cadence for {name}\">{options}</select></label>",
            "<button class=\"btn neutral\" type=\"button\" data-action=\"add\" data-name=\"{name}\" data-url=\"{url}\" data-kind=\"{kind_wire}\" data-refresh=\"{refresh_wire}\" data-select=\"bl-refresh-{index}\">Add</button>",
            "</div></div>\n"
        ),
        name = escape(&suggestion.name),
        description = escape(&suggestion.description),
        url = escape(&suggestion.url),
        topic = escape(suggestion.topic_label),
        kind = escape(suggestion.kind_label),
        schedule = escape(suggestion.schedule_label),
        kind_wire = escape(suggestion.kind),
        refresh_wire = escape(suggestion.refresh),
        index = index,
        options = options,
    )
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

    fn cadence_options() -> Vec<CadenceOption> {
        vec![
            CadenceOption {
                value: "hourly",
                label: "Hourly",
                selected: false,
            },
            CadenceOption {
                value: "daily",
                label: "Daily",
                selected: true,
            },
            CadenceOption {
                value: "weekly",
                label: "Weekly",
                selected: false,
            },
        ]
    }

    fn sample_vm() -> BlocklistsVm {
        BlocklistsVm {
            rows: vec![
                RowVm {
                    name: "My-List".into(),
                    url: "https://example.com/list.txt".into(),
                    kind_label: "Hosts",
                    schedule_label: "Daily",
                    entries_label: "1,234 entries".into(),
                    refreshed_label: "5 minutes ago".into(),
                    enabled: true,
                },
                RowVm {
                    name: "Off-List".into(),
                    url: "https://example.com/off.txt".into(),
                    kind_label: "Networks",
                    schedule_label: "Weekly",
                    entries_label: "No entries yet".into(),
                    refreshed_label: "Never refreshed".into(),
                    enabled: false,
                },
            ],
            suggestions: vec![SuggestionVm {
                name: "Suggested".into(),
                description: "Example list".into(),
                url: "https://example.com/s.txt".into(),
                kind: "hosts",
                kind_label: "Hosts",
                refresh: "daily",
                schedule_label: "Daily",
                topic_label: "Advertising",
            }],
            summary: "1 of 2 lists, 1,234 total entries".into(),
            cadence_options: cadence_options(),
        }
    }

    #[test]
    fn body_renders_view_model_strings_and_actions() {
        let html = body(&sample_vm(), "Loaded");
        assert!(html.contains("1 of 2 lists, 1,234 total entries"));
        assert!(html.contains("My-List"));
        assert!(html.contains("1,234 entries"));
        assert!(html.contains("5 minutes ago"));
        assert!(html.contains("Never refreshed"));
        assert!(html.contains("data-action=\"refresh\" data-name=\"My-List\""));
        assert!(html.contains("role=\"switch\" aria-checked=\"true\""));
        assert!(
            html.contains("data-action=\"toggle\" data-name=\"My-List\" data-enabled=\"false\"")
        );
        assert!(
            html.contains("data-action=\"toggle\" data-name=\"Off-List\" data-enabled=\"true\"")
        );
        assert!(html.contains("aria-checked=\"false\""));
        assert!(html.contains(
            "data-action=\"add\" data-name=\"Suggested\" data-url=\"https://example.com/s.txt\" data-kind=\"hosts\" data-refresh=\"daily\""
        ));
        assert!(html.contains("<select id=\"bl-refresh-0\""), "{html}");
        assert!(html.contains("<option value=\"daily\" selected>Daily</option>"));
        assert!(html.contains("<option value=\"hourly\">Hourly</option>"));
        assert!(html.contains("Advertising"));
        assert!(html.contains("Loaded"));
        assert!(html.contains(".bl-page"));
    }

    #[test]
    fn body_escapes_every_untrusted_field() {
        let hostile = "<script>alert(\"x\")&'</script>";
        let vm = BlocklistsVm {
            rows: vec![RowVm {
                name: hostile.into(),
                url: hostile.into(),
                kind_label: "Hosts",
                schedule_label: "Daily",
                entries_label: hostile.into(),
                refreshed_label: hostile.into(),
                enabled: false,
            }],
            suggestions: vec![SuggestionVm {
                name: hostile.into(),
                description: hostile.into(),
                url: hostile.into(),
                kind: "hosts",
                kind_label: "Hosts",
                refresh: "daily",
                schedule_label: "Daily",
                topic_label: "Other",
            }],
            summary: hostile.into(),
            cadence_options: cadence_options(),
        };
        let html = body(&vm, hostile);
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;alert(&quot;x&quot;)&amp;&#39;&lt;/script&gt;"));
        assert!(html.contains("data-name=\"&lt;script&gt;"));
    }

    #[test]
    fn empty_rows_explain_where_to_add_lists() {
        let vm = BlocklistsVm {
            rows: Vec::new(),
            suggestions: Vec::new(),
            summary: "0 of 0 lists, 0 total entries".into(),
            cadence_options: cadence_options(),
        };
        let html = body(&vm, "");
        assert!(html.contains("No subscriptions yet"));
        assert!(html.contains("No suggestions available"));
        assert!(!html.contains("data-action=\"toggle\""));
    }
}
