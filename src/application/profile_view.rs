//! View-model strings for the Profiles screen. Pure: the window adapter
//! renders what this produces and never computes labels, counts or summaries
//! itself.

use std::collections::BTreeSet;

use crate::application::ipc::{ProfileDto, ProfilesDto, RuleDto};

/// Most rules offered as checkboxes when creating or editing a profile.
/// Rules already named by the profile are always included.
pub const MAX_RULE_CHOICES: usize = 500;

/// Most rule chips shown on one profile row.
pub const MAX_RULE_CHIPS: usize = 8;

/// One checkbox choice in the profile editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleChoiceVm {
    /// Rule name, also the form value.
    pub name: String,
    /// Whether the box starts checked.
    pub checked: bool,
}

/// One profile row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileRowVm {
    /// Profile name.
    pub name: String,
    /// Whether this profile is active.
    pub active: bool,
    /// "Active" or "Inactive".
    pub status_label: &'static str,
    /// "No rules enabled", "1 rule enabled", "N rules enabled".
    pub rules_label: String,
    /// The first [`MAX_RULE_CHIPS`] rule names.
    pub rule_names: Vec<String>,
    /// "+N more" when the profile names more rules than are shown as chips.
    pub more_label: Option<String>,
}

/// One network binding row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingRowVm {
    /// `NetworkManager` connection id.
    pub connection_id: String,
    /// Profile activated on that connection.
    pub profile: String,
    /// "Connection → Profile".
    pub label: String,
}

/// Everything the Profiles screen shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProfilesVm {
    /// Profile rows in stored order.
    pub rows: Vec<ProfileRowVm>,
    /// Network bindings in stored order.
    pub bindings: Vec<BindingRowVm>,
    /// Whether auto-switch is opted in.
    pub auto_switch: bool,
    /// Explains the auto-switch state.
    pub auto_switch_note: String,
    /// "2 profiles · Home active".
    pub summary: String,
    /// `Current network: HomeWiFi` or `Current network: none`.
    pub network_label: String,
    /// Note under the binding form; empty when binding is possible.
    pub binding_note: String,
    /// Whether the binding form has no profile to bind.
    pub bindings_disabled: bool,
    /// Profile names for the binding select, in stored order.
    pub profile_names: Vec<String>,
}

/// The open profile editor dialog's view model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileEditorVm {
    /// "New profile" or "Edit profile".
    pub title: &'static str,
    /// Initial name value.
    pub name: String,
    /// Whether the name field is read-only (editing an existing profile).
    pub name_readonly: bool,
    /// Rule checkboxes in display order.
    pub rule_choices: Vec<RuleChoiceVm>,
    /// Why choices are missing or truncated.
    pub rules_note: String,
    /// "Create profile", "Save rules" or "Saving…".
    pub save_label: &'static str,
    /// Validation or agent error, empty when none.
    pub error: String,
    /// Whether the save button is disabled while a request runs.
    pub save_disabled: bool,
}

/// Count label for a profile row.
#[must_use]
pub fn rules_label(count: usize) -> String {
    match count {
        0 => "No rules enabled".to_owned(),
        1 => "1 rule enabled".to_owned(),
        n => format!("{n} rules enabled"),
    }
}

const fn plural(count: usize, one: &'static str, many: &'static str) -> &'static str {
    if count == 1 { one } else { many }
}

fn summary(count: usize, active: Option<&str>) -> String {
    if count == 0 {
        return "No profiles yet".to_owned();
    }
    let profiles = format!("{count} {}", plural(count, "profile", "profiles"));
    active.map_or_else(
        || format!("{profiles} · no active profile"),
        |name| format!("{profiles} · {name} active"),
    )
}

fn auto_switch_note(auto_switch: bool) -> String {
    if auto_switch {
        "On. Bound networks switch profiles automatically when the primary connection changes."
            .to_owned()
    } else {
        "Off. Turn on to switch profiles when the primary connection changes.".to_owned()
    }
}

fn network_label(current_network: Option<&str>) -> String {
    current_network.map_or_else(
        || "Current network: none".to_owned(),
        |id| format!("Current network: {id}"),
    )
}

/// Derive the screen's labels from the agent's reply.
#[must_use]
pub fn build(dto: &ProfilesDto) -> ProfilesVm {
    let rows: Vec<ProfileRowVm> = dto
        .profiles
        .iter()
        .map(|profile| {
            let count = profile.rules.len();
            let rule_names: Vec<String> =
                profile.rules.iter().take(MAX_RULE_CHIPS).cloned().collect();
            let extra = count.saturating_sub(rule_names.len());
            ProfileRowVm {
                name: profile.name.clone(),
                active: profile.active,
                status_label: if profile.active { "Active" } else { "Inactive" },
                rules_label: rules_label(count),
                rule_names,
                more_label: (extra > 0).then(|| format!("+{extra} more")),
            }
        })
        .collect();
    let bindings: Vec<BindingRowVm> = dto
        .bindings
        .iter()
        .map(|binding| BindingRowVm {
            connection_id: binding.connection_id.clone(),
            profile: binding.profile.clone(),
            label: format!("{} → {}", binding.connection_id, binding.profile),
        })
        .collect();
    let profile_names: Vec<String> = dto
        .profiles
        .iter()
        .map(|profile| profile.name.clone())
        .collect();
    let active = dto.active.as_deref().or_else(|| {
        dto.profiles
            .iter()
            .find(|p| p.active)
            .map(|p| p.name.as_str())
    });
    ProfilesVm {
        rows,
        bindings,
        auto_switch: dto.auto_switch,
        auto_switch_note: auto_switch_note(dto.auto_switch),
        summary: summary(dto.profiles.len(), active),
        network_label: network_label(dto.current_network.as_deref()),
        binding_note: if dto.profiles.is_empty() {
            "Create a profile before binding a network.".to_owned()
        } else {
            String::new()
        },
        bindings_disabled: dto.profiles.is_empty(),
        profile_names,
    }
}

fn rule_choices(selected: &BTreeSet<String>, rules: &[RuleDto]) -> (Vec<RuleChoiceVm>, bool) {
    let available: BTreeSet<String> = rules.iter().map(|rule| rule.name.clone()).collect();
    let mut choices: BTreeSet<String> = selected.clone();
    let mut truncated = false;
    for name in available {
        if selected.contains(&name) {
            continue;
        }
        if choices.len() >= MAX_RULE_CHOICES {
            truncated = true;
            break;
        }
        choices.insert(name);
    }
    let choices = choices
        .into_iter()
        .map(|name| RuleChoiceVm {
            checked: selected.contains(&name),
            name,
        })
        .collect();
    (choices, truncated)
}

/// Build the editor dialog's view model.
#[must_use]
pub fn editor_vm(
    name: &str,
    editing: bool,
    selected: &BTreeSet<String>,
    rules: &[RuleDto],
    error: &str,
    pending: bool,
) -> ProfileEditorVm {
    let (rule_choices, truncated) = rule_choices(selected, rules);
    let rules_note = if rule_choices.is_empty() {
        "No rules are loaded by the daemon. Create rules in the Rules tab first.".to_owned()
    } else if truncated {
        format!(
            "Showing the first {MAX_RULE_CHOICES} rules. Rules already in this profile are kept."
        )
    } else {
        String::new()
    };
    let save_label = if pending {
        "Saving…"
    } else if editing {
        "Save rules"
    } else {
        "Create profile"
    };
    ProfileEditorVm {
        title: if editing {
            "Edit profile"
        } else {
            "New profile"
        },
        name: name.to_owned(),
        name_readonly: editing,
        rule_choices,
        rules_note,
        save_label,
        error: error.to_owned(),
        save_disabled: pending,
    }
}

/// Rule names of one stored profile, for seeding the edit dialog.
#[must_use]
pub fn selected_rules(profile: &ProfileDto) -> BTreeSet<String> {
    profile.rules.iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::ipc::{NetworkBindingDto, ProfileDto, ProfilesDto};

    fn profile(name: &str, rules: &[&str], active: bool) -> ProfileDto {
        ProfileDto {
            name: name.to_owned(),
            rules: rules.iter().map(|r| (*r).to_owned()).collect(),
            active,
        }
    }

    fn dto() -> ProfilesDto {
        ProfilesDto {
            profiles: vec![
                profile("Home", &["allow-a", "allow-b"], true),
                profile("Work", &[], false),
            ],
            active: Some("Home".to_owned()),
            auto_switch: true,
            bindings: vec![NetworkBindingDto {
                connection_id: "HomeWiFi".to_owned(),
                profile: "Home".to_owned(),
            }],
            current_network: Some("HomeWiFi".to_owned()),
        }
    }

    fn rule(name: &str) -> RuleDto {
        RuleDto {
            name: name.to_owned(),
            description: String::new(),
            enabled: true,
            precedence: false,
            nolog: false,
            action: "allow".to_owned(),
            duration: "always".to_owned(),
            operator: crate::application::ipc::OperatorDto {
                kind: "simple".to_owned(),
                operand: "process.path".to_owned(),
                data: "/usr/bin/curl".to_owned(),
                sensitive: false,
                list: Vec::new(),
            },
            created: 1,
        }
    }

    #[test]
    fn build_derives_summary_rows_and_bindings() -> Result<(), Box<dyn std::error::Error>> {
        let vm = build(&dto());
        assert_eq!(vm.summary, "2 profiles · Home active");
        assert_eq!(vm.network_label, "Current network: HomeWiFi");
        assert!(vm.auto_switch);
        assert!(vm.auto_switch_note.starts_with("On."));
        assert!(!vm.bindings_disabled);
        assert_eq!(vm.profile_names, vec!["Home", "Work"]);
        let first = vm.rows.first().ok_or("home row")?;
        assert_eq!(first.name, "Home");
        assert!(first.active);
        assert_eq!(first.status_label, "Active");
        assert_eq!(first.rules_label, "2 rules enabled");
        assert_eq!(first.rule_names, vec!["allow-a", "allow-b"]);
        assert!(first.more_label.is_none());
        let second = vm.rows.get(1).ok_or("work row")?;
        assert_eq!(second.status_label, "Inactive");
        assert_eq!(second.rules_label, "No rules enabled");
        let binding = vm.bindings.first().ok_or("binding")?;
        assert_eq!(binding.label, "HomeWiFi → Home");
        assert_eq!(binding.connection_id, "HomeWiFi");
        Ok(())
    }

    #[test]
    fn empty_profiles_disable_binding_and_say_so() {
        let vm = build(&ProfilesDto::default());
        assert_eq!(vm.summary, "No profiles yet");
        assert_eq!(vm.network_label, "Current network: none");
        assert!(vm.bindings_disabled);
        assert_eq!(
            vm.binding_note,
            "Create a profile before binding a network."
        );
        assert!(!vm.auto_switch);
        assert!(vm.auto_switch_note.starts_with("Off."));
    }

    #[test]
    fn long_rule_lists_cap_chips_and_editor_choices() -> Result<(), Box<dyn std::error::Error>> {
        let names: Vec<String> = (0..600).map(|i| format!("rule-{i}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut dto = dto();
        dto.profiles = vec![profile("Big", &refs, false)];
        dto.active = None;
        let vm = build(&dto);
        let row = vm.rows.first().ok_or("row")?;
        assert_eq!(row.rule_names.len(), MAX_RULE_CHIPS);
        assert_eq!(row.more_label.as_deref(), Some("+592 more"));
        assert_eq!(row.rules_label, "600 rules enabled");
        assert_eq!(vm.summary, "1 profile · no active profile");

        let rules: Vec<RuleDto> = (0..600).map(|i| rule(&format!("rule-{i}"))).collect();
        let selected = BTreeSet::from(["custom-missing".to_owned()]);
        let editor = editor_vm("", false, &selected, &rules, "", false);
        assert_eq!(editor.title, "New profile");
        assert_eq!(editor.save_label, "Create profile");
        assert!(editor.rule_choices.len() <= MAX_RULE_CHOICES + 1);
        assert!(
            editor
                .rule_choices
                .iter()
                .any(|c| c.name == "custom-missing" && c.checked)
        );
        assert!(
            editor
                .rules_note
                .starts_with("Showing the first 500 rules.")
        );
        Ok(())
    }

    #[test]
    fn editor_marks_selected_rules_and_pending_state() {
        let rules = vec![rule("allow-a"), rule("allow-b"), rule("allow-c")];
        let profile = profile("Home", &["allow-a", "allow-c"], false);
        let selected = selected_rules(&profile);
        let editor = editor_vm("Home", true, &selected, &rules, "bad name", true);
        assert_eq!(editor.title, "Edit profile");
        assert_eq!(editor.save_label, "Saving…");
        assert!(editor.name_readonly);
        assert!(editor.save_disabled);
        assert_eq!(editor.error, "bad name");
        assert_eq!(
            editor.rule_choices,
            vec![
                RuleChoiceVm {
                    name: "allow-a".to_owned(),
                    checked: true
                },
                RuleChoiceVm {
                    name: "allow-b".to_owned(),
                    checked: false
                },
                RuleChoiceVm {
                    name: "allow-c".to_owned(),
                    checked: true
                },
            ]
        );
    }

    #[test]
    fn editor_explains_when_no_rules_are_loaded() {
        let editor = editor_vm("", false, &BTreeSet::new(), &[], "", false);
        assert_eq!(editor.rule_choices, Vec::new());
        assert!(editor.rules_note.starts_with("No rules are loaded"));
    }
}
