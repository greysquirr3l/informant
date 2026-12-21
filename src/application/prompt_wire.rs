//! Mapping between the domain prompt view and its wire form.
//!
//! The prompt window runs in its own process and gets everything it shows over
//! the agent's IPC; this module is the one place the typed domain view and the
//! flat JSON DTOs meet. The answer request built here is what both the window
//! and any test compares against.

use crate::application::ipc::{
    DurationOptionDto, PromptViewDto, Request, ScopeOptionDto, scope as wire_scope,
};
use crate::domain::prompt::{PromptId, PromptView};
use crate::domain::rule::RuleScope;
use crate::domain::value::{DomainError, RuleDuration, Verdict};

/// The wire spelling of a scope, matching the `scope` constants in `ipc`.
#[must_use]
pub const fn scope_to_wire(scope: RuleScope) -> &'static str {
    match scope {
        RuleScope::ProcessAndHost => wire_scope::PROCESS_AND_HOST,
        RuleScope::ProcessAndDomain => wire_scope::PROCESS_AND_DOMAIN,
        RuleScope::ProcessAndPort => wire_scope::PROCESS_AND_PORT,
        RuleScope::ProcessAny => wire_scope::PROCESS_ANY,
        RuleScope::HostAnyProcess => wire_scope::HOST_ANY_PROCESS,
    }
}

/// Parse a wire scope string, or `None` when it is not one of the five.
#[must_use]
pub fn scope_from_wire(text: &str) -> Option<RuleScope> {
    match text {
        wire_scope::PROCESS_AND_HOST => Some(RuleScope::ProcessAndHost),
        wire_scope::PROCESS_AND_DOMAIN => Some(RuleScope::ProcessAndDomain),
        wire_scope::PROCESS_AND_PORT => Some(RuleScope::ProcessAndPort),
        wire_scope::PROCESS_ANY => Some(RuleScope::ProcessAny),
        wire_scope::HOST_ANY_PROCESS => Some(RuleScope::HostAnyProcess),
        _ => None,
    }
}

/// The `AnswerPrompt` request for one decision: the pure mapping from the
/// selected scope, verdict and duration to the wire message.
#[must_use]
pub fn answer_request(
    id: PromptId,
    scope: RuleScope,
    verdict: Verdict,
    duration: RuleDuration,
) -> Request {
    Request::AnswerPrompt {
        prompt_id: id.0,
        scope: scope_to_wire(scope).to_owned(),
        verdict: verdict.as_str().to_owned(),
        duration: duration.to_string(),
    }
}

/// Flatten a domain view for the wire.
#[must_use]
pub fn prompt_view_to_dto(view: &PromptView) -> PromptViewDto {
    PromptViewDto {
        prompt_id: view.id.0,
        app_name: view.app_name.clone(),
        process_path: view.process_path.clone(),
        headline: view.headline.clone(),
        destination: view.destination.clone(),
        pending_badge: view.pending_badge.clone(),
        status_line: view.status_line.clone(),
        scope_options: view
            .scope_options
            .iter()
            .map(|option| ScopeOptionDto {
                scope: scope_to_wire(option.scope).to_owned(),
                label: option.label.clone(),
                selected: option.selected,
            })
            .collect(),
        duration_options: view
            .duration_options
            .iter()
            .map(|option| DurationOptionDto {
                duration: option.duration.to_string(),
                label: option.label.clone(),
                selected: option.selected,
            })
            .collect(),
    }
}

/// Parse a wire view back into the domain value the window renders.
///
/// # Errors
///
/// Returns a `DomainError` when a scope or duration string in the DTO is not one
/// the domain understands.
pub fn prompt_view_from_dto(dto: PromptViewDto) -> Result<PromptView, DomainError> {
    let scope_options = dto
        .scope_options
        .into_iter()
        .map(|option| {
            let scope = scope_from_wire(&option.scope).ok_or(DomainError::Invalid {
                kind: "scope",
                reason: "unknown scope",
            })?;
            Ok(crate::domain::prompt::ScopeOption {
                scope,
                label: option.label,
                selected: option.selected,
            })
        })
        .collect::<Result<Vec<_>, DomainError>>()?;
    let duration_options = dto
        .duration_options
        .into_iter()
        .map(|option| {
            let duration = option.duration.parse::<RuleDuration>()?;
            Ok(crate::domain::prompt::DurationOption {
                duration,
                label: option.label,
                selected: option.selected,
            })
        })
        .collect::<Result<Vec<_>, DomainError>>()?;
    Ok(PromptView {
        id: PromptId(dto.prompt_id),
        app_name: dto.app_name,
        process_path: dto.process_path,
        headline: dto.headline,
        destination: dto.destination,
        pending_badge: dto.pending_badge,
        status_line: dto.status_line,
        scope_options,
        duration_options,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn scopes_round_trip_through_the_wire_spelling() {
        for scope in [
            RuleScope::ProcessAndHost,
            RuleScope::ProcessAndDomain,
            RuleScope::ProcessAndPort,
            RuleScope::ProcessAny,
            RuleScope::HostAnyProcess,
        ] {
            assert_eq!(scope_from_wire(scope_to_wire(scope)), Some(scope));
        }
        assert_eq!(scope_from_wire("anywhere"), None);
    }

    #[test]
    fn answer_request_maps_every_part_of_the_decision() -> R {
        let request = answer_request(
            PromptId(7),
            RuleScope::ProcessAndDomain,
            Verdict::Allow,
            RuleDuration::Always,
        );
        assert_eq!(
            request,
            Request::AnswerPrompt {
                prompt_id: 7,
                scope: "process-and-domain".into(),
                verdict: "allow".into(),
                duration: "always".into(),
            }
        );
        let once = answer_request(
            PromptId(2),
            RuleScope::ProcessAny,
            Verdict::Deny,
            RuleDuration::For(std::num::NonZeroU32::new(300).ok_or("non-zero")?),
        );
        assert_eq!(
            once,
            Request::AnswerPrompt {
                prompt_id: 2,
                scope: "process-any".into(),
                verdict: "deny".into(),
                duration: "5m".into(),
            }
        );
        Ok(())
    }

    #[test]
    fn view_round_trips_through_its_dto() -> R {
        let view = PromptView {
            id: PromptId(3),
            app_name: "curl".into(),
            process_path: "/usr/bin/curl".into(),
            headline: "curl wants to connect to example.com".into(),
            destination: "example.com:443 (tcp)".into(),
            pending_badge: Some("+2".into()),
            status_line: Some("auto-answered 3 minutes ago".into()),
            scope_options: vec![crate::domain::prompt::ScopeOption {
                scope: RuleScope::ProcessAndDomain,
                label: "Only domain example.com".into(),
                selected: true,
            }],
            duration_options: vec![crate::domain::prompt::DurationOption {
                duration: RuleDuration::Always,
                label: "Forever".into(),
                selected: true,
            }],
        };
        let back = prompt_view_from_dto(prompt_view_to_dto(&view))?;
        assert_eq!(back, view);
        Ok(())
    }

    #[test]
    fn bad_scope_and_duration_are_refused() {
        let mut dto = PromptViewDto {
            prompt_id: 1,
            app_name: String::new(),
            process_path: String::new(),
            headline: String::new(),
            destination: String::new(),
            pending_badge: None,
            status_line: None,
            scope_options: vec![],
            duration_options: vec![],
        };
        dto.scope_options.push(ScopeOptionDto {
            scope: "nope".into(),
            label: String::new(),
            selected: false,
        });
        assert!(prompt_view_from_dto(dto).is_err());
        let mut dto = prompt_view_to_dto(&PromptView {
            id: PromptId(1),
            app_name: String::new(),
            process_path: String::new(),
            headline: String::new(),
            destination: String::new(),
            pending_badge: None,
            status_line: None,
            scope_options: vec![],
            duration_options: vec![],
        });
        dto.duration_options.push(DurationOptionDto {
            duration: "whenever".into(),
            label: String::new(),
            selected: false,
        });
        assert!(prompt_view_from_dto(dto).is_err());
    }
}
