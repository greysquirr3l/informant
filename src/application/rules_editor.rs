//! Rule editor state and the operator builder.
//!
//! Pure state transitions from the editor form to a validated domain
//! [`Rule`]. The builder edits the eight common leaf conditions; a rule whose
//! operator does not fit that shape opens locked and is saved with its
//! original operator untouched.

use crate::application::connections_vm::rule_to_dto;
use crate::application::rules_view::duration_label;
use crate::domain::rule::{Operand, Operator, OperatorType, Rule};
use crate::domain::value::{DomainError, Port, RuleDuration, RuleName, Uid, Verdict};

/// Form key of the rule name input.
pub const NAME_KEY: &str = "name";
/// Form key of the description input.
pub const DESCRIPTION_KEY: &str = "description";
/// Form key of the verdict select.
pub const VERDICT_KEY: &str = "verdict";
/// Form key of the duration select.
pub const DURATION_KEY: &str = "duration";
/// Form key of the precedence check box.
pub const PRECEDENCE_KEY: &str = "precedence";
/// Form key of the nolog check box.
pub const NOLOG_KEY: &str = "nolog";

/// One field of the operator builder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperatorField {
    /// Form field name, also the operator draft key.
    pub key: &'static str,
    /// Floating label text.
    pub label: &'static str,
}

/// The operator builder fields in display order. Multiple filled fields are
/// combined with `AND`, matching the domain list operator.
pub const OPERATOR_FIELDS: [OperatorField; 8] = [
    OperatorField {
        key: "process_path",
        label: "Process path",
    },
    OperatorField {
        key: "cmdline",
        label: "Command line",
    },
    OperatorField {
        key: "host",
        label: "Host",
    },
    OperatorField {
        key: "domain_regexp",
        label: "Host regexp",
    },
    OperatorField {
        key: "port",
        label: "Port",
    },
    OperatorField {
        key: "ip_network",
        label: "IP / network",
    },
    OperatorField {
        key: "uid",
        label: "User id",
    },
    OperatorField {
        key: "lists_dir",
        label: "Lists directory",
    },
];

/// Resolve a form field name to the id of its `.field` wrapper, or `None`
/// when the name is not one the editor generates.
///
/// The document layer uses this to toggle the floating-label `has-text` class
/// without building a selector from arbitrary DOM text.
#[must_use]
pub fn field_wrapper_id(name: &str) -> Option<String> {
    let known = name == NAME_KEY
        || name == DESCRIPTION_KEY
        || OPERATOR_FIELDS.iter().any(|field| field.key == name);
    known.then(|| format!("fld-{name}"))
}

/// Input element id for a known form field name.
#[must_use]
pub fn input_id(name: &str) -> Option<String> {
    field_wrapper_id(name).map(|id| format!("ed-{}", id.trim_start_matches("fld-")))
}

/// The eight builder values as typed in the form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OperatorDraft {
    /// `process.path` literal.
    pub process_path: String,
    /// `process.command` literal.
    pub cmdline: String,
    /// `dest.host` literal.
    pub host: String,
    /// `dest.host` regular expression.
    pub domain_regexp: String,
    /// `dest.port` literal, as digits.
    pub port: String,
    /// `dest.network` CIDR.
    pub ip_network: String,
    /// `user.id` literal, as digits.
    pub uid: String,
    /// `lists.domains` directory.
    pub lists_dir: String,
}

impl OperatorDraft {
    /// The current text of `key`, or `None` for an unknown key.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        Some(match key {
            "process_path" => self.process_path.as_str(),
            "cmdline" => self.cmdline.as_str(),
            "host" => self.host.as_str(),
            "domain_regexp" => self.domain_regexp.as_str(),
            "port" => self.port.as_str(),
            "ip_network" => self.ip_network.as_str(),
            "uid" => self.uid.as_str(),
            "lists_dir" => self.lists_dir.as_str(),
            _ => return None,
        })
    }

    /// Replace the value of `key`. Unknown keys are ignored.
    pub fn set(&mut self, key: &str, value: &str) {
        let slot = match key {
            "process_path" => &mut self.process_path,
            "cmdline" => &mut self.cmdline,
            "host" => &mut self.host,
            "domain_regexp" => &mut self.domain_regexp,
            "port" => &mut self.port,
            "ip_network" => &mut self.ip_network,
            "uid" => &mut self.uid,
            "lists_dir" => &mut self.lists_dir,
            _ => return,
        };
        value.clone_into(slot);
    }

    /// Fill the draft from `op` when every leaf maps to a distinct builder
    /// field. Returns `None` for anything else (case-sensitive comparisons,
    /// other operands, a match-all operator, nested shapes the builder cannot
    /// reproduce), which locks the operator fields for that rule.
    #[must_use]
    pub fn from_operator(op: &Operator) -> Option<Self> {
        const MAX_NODES: usize = 1024;
        let mut draft = Self::default();
        let mut pending: Vec<&Operator> = vec![op];
        let mut seen = 0usize;
        while let Some(node) = pending.pop() {
            seen += 1;
            if seen > MAX_NODES {
                return None;
            }
            if node.kind() == OperatorType::List {
                pending.extend(node.children().iter());
                continue;
            }
            let (key, value) = leaf_field(node)?;
            let slot = draft.get(key)?;
            if !slot.is_empty() {
                return None;
            }
            draft.set(key, value);
        }
        Some(draft)
    }

    /// Compile the builder values into a domain operator.
    ///
    /// # Errors
    /// Fails when no condition is filled, a port or user id is not a number,
    /// the network is not a valid address or CIDR, or the host expression is
    /// not a valid regular expression.
    pub fn compile(&self) -> Result<Operator, DomainError> {
        let mut children: Vec<Operator> = Vec::new();
        let trimmed = |value: &str| value.trim().to_owned();
        let process_path = trimmed(&self.process_path);
        if !process_path.is_empty() {
            children.push(Operator::simple(
                Operand::ProcessPath,
                &process_path,
                false,
            )?);
        }
        let cmdline = trimmed(&self.cmdline);
        if !cmdline.is_empty() {
            children.push(Operator::simple(Operand::ProcessCommand, &cmdline, false)?);
        }
        let host = trimmed(&self.host);
        if !host.is_empty() {
            children.push(Operator::simple(Operand::DestHost, &host, false)?);
        }
        let pattern = trimmed(&self.domain_regexp);
        if !pattern.is_empty() {
            children.push(Operator::regexp(Operand::DestHost, &pattern, false)?);
        }
        let port_text = trimmed(&self.port);
        if !port_text.is_empty() {
            let port: Port = port_text.parse()?;
            children.push(Operator::simple(
                Operand::DestPort,
                &port.to_string(),
                false,
            )?);
        }
        let network = trimmed(&self.ip_network);
        if !network.is_empty() {
            children.push(Operator::network(&network)?);
        }
        let uid_text = trimmed(&self.uid);
        if !uid_text.is_empty() {
            let uid: u32 = uid_text.parse().map_err(|_| DomainError::Invalid {
                kind: "user id",
                reason: "not a number in 0..=4294967295",
            })?;
            children.push(Operator::simple(
                Operand::UserId,
                &Uid(uid).to_string(),
                false,
            )?);
        }
        let lists = trimmed(&self.lists_dir);
        if !lists.is_empty() {
            children.push(Operator::lists(Operand::ListsDomains, &lists, false)?);
        }
        match children.len() {
            0 => Err(DomainError::Invalid {
                kind: "operator",
                reason: "set at least one match condition",
            }),
            1 => children.pop().ok_or(DomainError::Invalid {
                kind: "operator",
                reason: "set at least one match condition",
            }),
            _ => Operator::list(children),
        }
    }
}

fn leaf_field(op: &Operator) -> Option<(&'static str, &str)> {
    if op.sensitive() {
        return None;
    }
    let data = op.data();
    if data.is_empty() {
        return None;
    }
    Some(match (op.kind(), op.operand()) {
        (OperatorType::Simple, Operand::ProcessPath) => ("process_path", data),
        (OperatorType::Simple, Operand::ProcessCommand) => ("cmdline", data),
        (OperatorType::Simple, Operand::DestHost) => ("host", data),
        (OperatorType::Regexp, Operand::DestHost) => ("domain_regexp", data),
        (OperatorType::Simple, Operand::DestPort) => ("port", data),
        (OperatorType::Network, Operand::DestNetwork) => ("ip_network", data),
        (OperatorType::Simple, Operand::UserId) => ("uid", data),
        (OperatorType::Lists, Operand::ListsDomains) => ("lists_dir", data),
        _ => return None,
    })
}

/// Whether the editor is creating a rule or changing an existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorMode {
    /// A rule that does not exist yet; the name is editable.
    New,
    /// An existing rule; the name and creation time are kept.
    Edit,
}

impl EditorMode {
    /// Dialog heading.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::New => "New rule",
            Self::Edit => "Edit rule",
        }
    }

    /// Text of the submit button when idle.
    #[must_use]
    pub const fn submit_label(self) -> &'static str {
        match self {
            Self::New => "Create rule",
            Self::Edit => "Save rule",
        }
    }

    /// Whether this edits an existing rule.
    #[must_use]
    pub const fn is_edit(self) -> bool {
        matches!(self, Self::Edit)
    }
}

/// One option of a `<select>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectOptionVm {
    /// Wire value of the option.
    pub value: String,
    /// Display label.
    pub label: String,
    /// Whether this option is the current value.
    pub selected: bool,
}

/// One of the editor's check boxes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorCheckVm {
    /// Form field name and DOM id suffix.
    pub key: &'static str,
    /// Label text.
    pub label: &'static str,
    /// Whether the box starts checked.
    pub checked: bool,
}

/// One builder input with its DOM ids and current value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorFieldVm {
    /// Form field name.
    pub key: &'static str,
    /// Floating label text.
    pub label: &'static str,
    /// Id of the `.field` wrapper.
    pub wrapper_id: String,
    /// Id of the `<input>`.
    pub input_id: String,
    /// Current value.
    pub value: String,
}

/// The operator builder panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorPanelVm {
    /// True when the rule's operator cannot be edited here and is kept as is.
    pub locked: bool,
    /// Note shown above the fields when locked; empty otherwise.
    pub note: String,
    /// The eight builder fields.
    pub fields: Vec<OperatorFieldVm>,
}

/// Everything the editor dialog paints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorVm {
    /// Creating or editing.
    pub mode: EditorMode,
    /// Dialog heading.
    pub title: &'static str,
    /// Rule name as text.
    pub name: String,
    /// Description as text.
    pub description: String,
    /// Verdict wire value.
    pub verdict: String,
    /// Verdict choices.
    pub verdict_options: Vec<SelectOptionVm>,
    /// Duration wire value.
    pub duration: String,
    /// Duration choices.
    pub duration_options: Vec<SelectOptionVm>,
    /// Precedence and nolog check boxes.
    pub checks: Vec<EditorCheckVm>,
    /// Operator builder panel.
    pub operator: OperatorPanelVm,
    /// Read-only rule JSON preview, or `// <error>`.
    pub preview_json: String,
    /// Validation or save error; empty when none.
    pub error: String,
    /// True while the save request is in flight.
    pub pending: bool,
    /// Submit button label.
    pub save_label: String,
}

/// Live editor state for one rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleEditorState {
    original: Option<Rule>,
    initial_draft: OperatorDraft,
    /// Name text as typed (ignored for existing rules).
    pub name: String,
    /// Free-text description.
    pub description: String,
    /// Rule action.
    pub verdict: Verdict,
    /// Rule lifetime.
    pub duration: RuleDuration,
    /// Wins immediately when it matches.
    pub precedence: bool,
    /// Suppress match logging.
    pub nolog: bool,
    /// Creation time assigned to a new rule when the editor opened.
    pub created: i64,
    /// Operator builder values.
    pub draft: OperatorDraft,
    /// True when an existing rule's operator cannot be shown in the builder.
    pub operator_locked: bool,
}

impl RuleEditorState {
    /// A blank new rule: allow, always, enabled, no conditions yet.
    #[must_use]
    pub fn new(now_secs: i64) -> Self {
        Self {
            original: None,
            initial_draft: OperatorDraft::default(),
            name: String::new(),
            description: String::new(),
            verdict: Verdict::Allow,
            duration: RuleDuration::Always,
            precedence: false,
            nolog: false,
            created: now_secs,
            draft: OperatorDraft::default(),
            operator_locked: false,
        }
    }

    /// Editor state initialised from an existing rule. The operator builder
    /// locks when the rule's operator cannot be represented by it.
    #[must_use]
    pub fn from_rule(rule: &Rule) -> Self {
        let (draft, locked) = OperatorDraft::from_operator(&rule.operator)
            .map_or_else(|| (OperatorDraft::default(), true), |draft| (draft, false));
        Self {
            original: Some(rule.clone()),
            initial_draft: draft.clone(),
            name: rule.name.to_string(),
            description: rule.description.clone(),
            verdict: rule.verdict,
            duration: rule.duration,
            precedence: rule.precedence,
            nolog: rule.nolog,
            created: rule.created,
            draft,
            operator_locked: locked,
        }
    }

    /// Creating (true) or editing (false).
    #[must_use]
    pub const fn is_new(&self) -> bool {
        self.original.is_none()
    }

    /// Apply the named form values. The change is atomic: on a bad verdict or
    /// duration the previous state is kept.
    ///
    /// # Errors
    /// Fails when the verdict or duration string is not a valid domain value.
    pub fn apply_form(&mut self, values: &[(String, String)]) -> Result<(), DomainError> {
        let read = |key: &str| {
            values
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str())
        };
        let mut next = self.clone();
        if next.is_new()
            && let Some(name) = read(NAME_KEY)
        {
            name.trim().clone_into(&mut next.name);
        }
        if let Some(description) = read(DESCRIPTION_KEY) {
            description.trim().clone_into(&mut next.description);
        }
        if let Some(verdict) = read(VERDICT_KEY) {
            next.verdict = verdict.parse::<Verdict>()?;
        }
        if let Some(duration) = read(DURATION_KEY) {
            next.duration = duration.parse::<RuleDuration>()?;
        }
        next.precedence = read(PRECEDENCE_KEY).is_some_and(|value| !value.is_empty());
        next.nolog = read(NOLOG_KEY).is_some_and(|value| !value.is_empty());
        if !next.operator_locked {
            for field in OPERATOR_FIELDS {
                if let Some(value) = read(field.key) {
                    next.draft.set(field.key, value);
                }
            }
        }
        *self = next;
        Ok(())
    }

    /// Build the domain rule from the editor state.
    ///
    /// An untouched operator keeps the original operator byte-for-byte; a
    /// locked operator is always the original. A new rule parses its trimmed
    /// name and starts enabled.
    ///
    /// # Errors
    /// Fails when a new rule has no valid name, or when the operator builder
    /// cannot compile (no condition, bad port/uid/CIDR/regexp).
    pub fn compile(&self) -> Result<Rule, DomainError> {
        let operator = self.compile_operator()?;
        if let Some(original) = &self.original {
            return Ok(Rule {
                name: original.name.clone(),
                description: self.description.clone(),
                enabled: original.enabled,
                precedence: self.precedence,
                nolog: self.nolog,
                verdict: self.verdict,
                duration: self.duration,
                operator,
                created: original.created,
            });
        }
        let name_text = self.name.trim();
        if name_text.is_empty() {
            return Err(DomainError::Invalid {
                kind: "rule name",
                reason: "name is required",
            });
        }
        let name: RuleName = name_text.parse()?;
        Ok(Rule {
            name,
            description: self.description.clone(),
            enabled: true,
            precedence: self.precedence,
            nolog: self.nolog,
            verdict: self.verdict,
            duration: self.duration,
            operator,
            created: self.created,
        })
    }

    fn compile_operator(&self) -> Result<Operator, DomainError> {
        if let Some(original) = &self.original
            && (self.operator_locked || self.draft == self.initial_draft)
        {
            return Ok(original.operator.clone());
        }
        self.draft.compile()
    }

    /// The rule JSON preview as the wire DTO will send it, or a `//` comment
    /// carrying the compile error.
    #[must_use]
    pub fn preview(&self) -> String {
        match self.compile() {
            Ok(rule) => {
                let dto = rule_to_dto(&rule);
                serde_json::to_string_pretty(&dto)
                    .unwrap_or_else(|error| format!("// could not render JSON: {error}"))
            }
            Err(error) => format!("// {error}"),
        }
    }

    /// Build the view model for the dialog.
    #[must_use]
    pub fn vm(&self, error: Option<&str>, pending: bool) -> EditorVm {
        let mode = if self.is_new() {
            EditorMode::New
        } else {
            EditorMode::Edit
        };
        let current = self.compile().ok();
        let name = current
            .as_ref()
            .map_or_else(|| self.name.trim().to_owned(), |rule| rule.name.to_string());
        EditorVm {
            mode,
            title: mode.title(),
            name,
            description: self.description.clone(),
            verdict: self.verdict.as_str().to_owned(),
            verdict_options: verdict_options(self.verdict),
            duration: self.duration.to_string(),
            duration_options: duration_options(self.duration),
            checks: vec![
                EditorCheckVm {
                    key: PRECEDENCE_KEY,
                    label: "Precedence (wins immediately when it matches)",
                    checked: self.precedence,
                },
                EditorCheckVm {
                    key: NOLOG_KEY,
                    label: "No log (suppress match logging)",
                    checked: self.nolog,
                },
            ],
            operator: OperatorPanelVm {
                locked: self.operator_locked,
                note: if self.operator_locked {
                    "This rule's condition uses operands the builder cannot edit; it is kept unchanged."
                        .to_owned()
                } else {
                    String::new()
                },
                fields: OPERATOR_FIELDS
                    .iter()
                    .map(|field| OperatorFieldVm {
                        key: field.key,
                        label: field.label,
                        wrapper_id: field_wrapper_id(field.key).unwrap_or_default(),
                        input_id: input_id(field.key).unwrap_or_default(),
                        value: self.draft.get(field.key).unwrap_or_default().to_owned(),
                    })
                    .collect(),
            },
            preview_json: self.preview(),
            error: error.unwrap_or_default().to_owned(),
            pending,
            save_label: if pending {
                "Saving\u{2026}".to_owned()
            } else {
                mode.submit_label().to_owned()
            },
        }
    }
}

fn verdict_options(current: Verdict) -> Vec<SelectOptionVm> {
    [
        (Verdict::Allow, "Allow"),
        (Verdict::Deny, "Deny"),
        (Verdict::Reject, "Reject"),
    ]
    .into_iter()
    .map(|(verdict, label)| SelectOptionVm {
        value: verdict.as_str().to_owned(),
        label: label.to_owned(),
        selected: verdict == current,
    })
    .collect()
}

fn duration_options(current: RuleDuration) -> Vec<SelectOptionVm> {
    let mut choices: Vec<RuleDuration> = vec![
        RuleDuration::Always,
        RuleDuration::UntilRestart,
        RuleDuration::Once,
    ];
    for secs in RuleDuration::UI_PRESETS {
        if let Ok(duration) = RuleDuration::seconds(secs) {
            choices.push(duration);
        }
    }
    if !choices.contains(&current) {
        choices.push(current);
    }
    choices
        .into_iter()
        .map(|duration| SelectOptionVm {
            value: duration.to_string(),
            label: duration_label(duration),
            selected: duration == current,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    type E = Box<dyn std::error::Error>;

    fn form(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn simple_rule(name: &str, operand: Operand, data: &str) -> Result<Rule, E> {
        Ok(Rule {
            name: name.parse()?,
            description: String::new(),
            enabled: true,
            precedence: false,
            nolog: false,
            verdict: Verdict::Allow,
            duration: RuleDuration::Always,
            operator: Operator::simple(operand, data, false)?,
            created: 1_700_000_000,
        })
    }

    #[test]
    fn operator_builder_compiles_single_and_combined_conditions() -> Result<(), E> {
        let mut draft = OperatorDraft::default();
        draft.set("process_path", " /usr/bin/curl ");
        let single = draft.compile()?;
        assert_eq!(
            single,
            Operator::simple(Operand::ProcessPath, "/usr/bin/curl", false)?
        );

        draft.set("host", "example.com");
        draft.set("port", "443");
        draft.set("uid", "1000");
        draft.set("ip_network", "10.0.0.0/8");
        draft.set("lists_dir", "/etc/opensnitchd/lists");
        draft.set("domain_regexp", "^.*\\.example\\.com$");
        draft.set("cmdline", "curl -s");
        let combined = draft.compile()?;
        assert_eq!(combined.kind(), OperatorType::List);
        let children = combined.children();
        assert_eq!(children.len(), 8);
        assert_eq!(children.first().map(Operator::data), Some("/usr/bin/curl"));
        assert_eq!(
            children
                .last()
                .map(|op| (op.kind(), op.operand().clone(), op.data())),
            Some((
                OperatorType::Lists,
                Operand::ListsDomains,
                "/etc/opensnitchd/lists"
            ))
        );
        Ok(())
    }

    #[test]
    fn operator_builder_rejects_bad_values_and_empty() {
        let draft = OperatorDraft::default();
        assert!(draft.compile().is_err());

        let mut bad_port = OperatorDraft::default();
        bad_port.set("port", "70000");
        assert!(bad_port.compile().is_err());

        let mut bad_uid = OperatorDraft::default();
        bad_uid.set("uid", "root");
        assert!(bad_uid.compile().is_err());

        let mut bad_net = OperatorDraft::default();
        bad_net.set("ip_network", "10.0.0.0/33");
        assert!(bad_net.compile().is_err());

        let mut bad_regex = OperatorDraft::default();
        bad_regex.set("domain_regexp", "(");
        assert!(bad_regex.compile().is_err());
    }

    #[test]
    fn operator_builder_round_trips_through_protobuf() -> Result<(), E> {
        use crate::adapters::primary::grpc::test_support;

        let mut draft = OperatorDraft::default();
        draft.set("process_path", "/usr/bin/curl");
        draft.set("host", "example.com");
        draft.set("domain_regexp", "^(|.*\\.)example\\.org$");
        draft.set("port", "443");
        draft.set("ip_network", "142.250.80.0/24");
        draft.set("uid", "1000");
        draft.set("lists_dir", "/etc/opensnitchd/lists");
        draft.set("cmdline", "curl -s https://example.com");
        let operator = draft.compile()?;

        let wire = test_support::Operator::from(&operator);
        let back = Operator::try_from(wire)?;
        assert_eq!(back, operator, "operator survives the protobuf round trip");

        let restored = OperatorDraft::from_operator(&back).ok_or("draft from operator")?;
        assert_eq!(restored, draft);
        assert_eq!(restored.compile()?, operator);
        Ok(())
    }

    #[test]
    fn unusual_operators_lock_the_builder() -> Result<(), E> {
        let mut draft = OperatorDraft::default();
        draft.set("process_path", "/usr/bin/curl");
        let sensitive = Operator::simple(Operand::ProcessPath, "/usr/bin/curl", true)?;
        assert!(OperatorDraft::from_operator(&sensitive).is_none());

        let any = Operator::simple(Operand::True, "", false)?;
        assert!(OperatorDraft::from_operator(&any).is_none());

        let other = Operator::simple(Operand::DestPort, "443", false)?;
        assert!(OperatorDraft::from_operator(&other).is_some());

        let dup = Operator::list(vec![
            Operator::simple(Operand::DestHost, "a.example", false)?,
            Operator::simple(Operand::DestHost, "b.example", false)?,
        ])?;
        assert!(OperatorDraft::from_operator(&dup).is_none());

        let mut rule = simple_rule("locked", Operand::True, "")?;
        rule.operator = any.clone();
        let editor = RuleEditorState::from_rule(&rule);
        assert!(editor.operator_locked);
        let compiled = editor.compile()?;
        assert_eq!(compiled.operator, any, "locked operator is preserved");
        Ok(())
    }

    #[test]
    fn form_edits_apply_atomically_and_compile() -> Result<(), E> {
        let mut editor = RuleEditorState::new(1_700_000_000);
        let err = editor
            .apply_form(&form(&[("verdict", "maybe")]))
            .err()
            .ok_or("bad verdict rejected")?;
        assert!(err.to_string().contains("verdict"));
        assert_eq!(editor.verdict, Verdict::Allow, "state kept on error");

        editor.apply_form(&form(&[
            (NAME_KEY, "allow-curl"),
            (DESCRIPTION_KEY, "Allow curl"),
            (VERDICT_KEY, "deny"),
            (DURATION_KEY, "5m"),
            (PRECEDENCE_KEY, "on"),
            ("process_path", "/usr/bin/curl"),
            ("host", "example.com"),
        ]))?;
        assert_eq!(editor.verdict, Verdict::Deny);
        assert_eq!(editor.duration, RuleDuration::seconds(300)?);
        assert!(editor.precedence);
        assert!(!editor.nolog);

        let rule = editor.compile()?;
        assert_eq!(rule.name.as_str(), "allow-curl");
        assert_eq!(rule.description, "Allow curl");
        assert_eq!(rule.verdict, Verdict::Deny);
        assert_eq!(rule.duration.to_string(), "5m");
        assert!(rule.precedence);
        assert!(rule.enabled);
        assert_eq!(rule.created, 1_700_000_000);
        assert_eq!(rule.operator.children().len(), 2);
        Ok(())
    }

    #[test]
    fn new_rule_requires_a_valid_name() -> Result<(), E> {
        let mut editor = RuleEditorState::new(0);
        editor.apply_form(&form(&[("process_path", "/usr/bin/curl")]))?;
        assert!(editor.compile().is_err(), "missing name rejected");

        editor.apply_form(&form(&[(NAME_KEY, "bad name")]))?;
        assert!(editor.compile().is_err(), "invalid name rejected");

        editor.apply_form(&form(&[(NAME_KEY, "good-name")]))?;
        assert_eq!(editor.compile()?.name.as_str(), "good-name");
        Ok(())
    }

    #[test]
    fn editing_keeps_name_created_and_untouched_operator() -> Result<(), E> {
        let rule = simple_rule("keep-me", Operand::ProcessPath, "/usr/bin/curl")?;
        let mut editor = RuleEditorState::from_rule(&rule);
        assert!(!editor.is_new());
        // Name edits are ignored for existing rules.
        editor.apply_form(&form(&[
            (NAME_KEY, "renamed"),
            (DESCRIPTION_KEY, "New note"),
            (DURATION_KEY, "until restart"),
        ]))?;
        let compiled = editor.compile()?;
        assert_eq!(compiled.name.as_str(), "keep-me");
        assert_eq!(compiled.created, rule.created);
        assert_eq!(compiled.description, "New note");
        assert_eq!(compiled.duration, RuleDuration::UntilRestart);
        assert_eq!(compiled.operator, rule.operator);
        assert_eq!(compiled.enabled, rule.enabled);
        Ok(())
    }

    #[test]
    fn preview_is_json_or_an_error_comment() -> Result<(), E> {
        let editor = RuleEditorState::new(0);
        let preview = editor.preview();
        assert!(preview.starts_with("//"), "{preview}");

        let mut ready = RuleEditorState::new(0);
        ready.apply_form(&form(&[
            (NAME_KEY, "preview-rule"),
            ("process_path", "/usr/bin/curl"),
        ]))?;
        let json = ready.preview();
        assert!(json.contains("\"name\": \"preview-rule\""), "{json}");
        let value: serde_json::Value = serde_json::from_str(&json)?;
        assert_eq!(
            value.get("action").and_then(serde_json::Value::as_str),
            Some("allow")
        );
        assert_eq!(
            value.get("duration").and_then(serde_json::Value::as_str),
            Some("always")
        );
        Ok(())
    }

    #[test]
    fn editor_vm_lists_selects_checks_and_fields() -> Result<(), E> {
        let mut editor = RuleEditorState::new(0);
        editor.apply_form(&form(&[
            (NAME_KEY, "vm-rule"),
            (VERDICT_KEY, "deny"),
            (DURATION_KEY, "12h"),
            (NOLOG_KEY, "on"),
            ("host", "example.com"),
        ]))?;
        let vm = editor.vm(Some("oops"), true);
        assert_eq!(vm.mode, EditorMode::New);
        assert_eq!(vm.title, "New rule");
        assert_eq!(vm.save_label, "Saving\u{2026}");
        assert!(vm.pending);
        assert_eq!(vm.error, "oops");
        assert_eq!(vm.name, "vm-rule");
        let deny = vm
            .verdict_options
            .iter()
            .find(|option| option.value == "deny")
            .ok_or("deny option")?;
        assert!(deny.selected);
        let twelve = vm
            .duration_options
            .iter()
            .find(|option| option.value == "12h")
            .ok_or("12h option")?;
        assert!(twelve.selected);
        assert_eq!(twelve.label, "12 hours");
        let nolog = vm
            .checks
            .iter()
            .find(|check| check.key == NOLOG_KEY)
            .ok_or("nolog check")?;
        assert!(nolog.checked);
        let precedence = vm
            .checks
            .iter()
            .find(|check| check.key == PRECEDENCE_KEY)
            .ok_or("precedence check")?;
        assert!(!precedence.checked);
        assert_eq!(vm.operator.fields.len(), 8);
        let host = vm
            .operator
            .fields
            .iter()
            .find(|field| field.key == "host")
            .ok_or("host field")?;
        assert_eq!(host.value, "example.com");
        assert_eq!(host.wrapper_id, "fld-host");
        assert_eq!(host.input_id, "ed-host");
        assert!(!vm.operator.locked);
        assert_eq!(vm.operator.note, "");
        assert_eq!(
            field_wrapper_id("nope"),
            None,
            "unknown field names never become selectors"
        );
        Ok(())
    }
}
