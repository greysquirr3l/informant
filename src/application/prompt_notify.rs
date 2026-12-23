//! Use case: present an open prompt as a desktop notification and turn a
//! clicked action back into a [`Decision`].
//!
//! Everything here is pure. Notification text comes from the [`PromptView`]
//! the domain already built; this module only picks the button labels.

use std::future::Future;
use std::str::FromStr;

use thiserror::Error;

use crate::domain::prompt::{Decision, PromptView};
use crate::domain::rule::RuleScope;
use crate::domain::value::{RuleDuration, Verdict};

/// Desktop entry id the notification is attributed to; matches the shipped
/// `.desktop` file.
pub const DESKTOP_ENTRY: &str = "io.github.greysquirr3l.informant";

/// Notification category used for connection prompts.
pub const CATEGORY: &str = "network";

/// Server-assigned id of a shown notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NotificationId(pub u32);

/// Longest activation token accepted from a notification server.
const MAX_ACTIVATION_TOKEN: usize = 256;

/// An `xdg-activation` token a notification server hands out with a click.
///
/// Passing it to the window we open lets the compositor focus that window
/// even under focus-steal prevention. It is parsed once at the D-Bus boundary
/// and never logged.
#[derive(Clone, PartialEq, Eq)]
pub struct ActivationToken(String);

impl ActivationToken {
    /// The token text, for the child's `XDG_ACTIVATION_TOKEN` variable.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ActivationToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ActivationToken(..)")
    }
}

/// A token that is empty, too long or holds control characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("not a usable activation token")]
pub struct InvalidActivationToken;

impl TryFrom<String> for ActivationToken {
    type Error = InvalidActivationToken;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        if text.is_empty()
            || text.len() > MAX_ACTIVATION_TOKEN
            || text.chars().any(char::is_control)
        {
            return Err(InvalidActivationToken);
        }
        Ok(Self(text))
    }
}

/// The action buttons of a prompt notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKey {
    /// Allow this one connection.
    AllowOnce,
    /// Allow with a persistent rule.
    AllowAlways,
    /// Deny with a persistent rule.
    Deny,
    /// Open the detailed prompt window.
    Details,
}

/// A D-Bus action key this application never offered.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("unknown notification action `{0}`")]
pub struct UnknownAction(pub String);

impl ActionKey {
    /// All keys in button order.
    pub const ALL: [Self; 4] = [
        Self::AllowOnce,
        Self::AllowAlways,
        Self::Deny,
        Self::Details,
    ];

    /// The wire key sent in the D-Bus `actions` array.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AllowOnce => "allow-once",
            Self::AllowAlways => "allow-always",
            Self::Deny => "deny",
            Self::Details => "details",
        }
    }

    /// The button label. Notification cards are narrow and clip labels past
    /// about eight characters (Noctalia showed "Allow o..."), so these stay
    /// short; the headline above the buttons names the connection.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::AllowOnce => "Allow",
            Self::AllowAlways => "Always",
            Self::Deny => "Deny",
            Self::Details => "Details\u{2026}",
        }
    }
}

impl FromStr for ActionKey {
    type Err = UnknownAction;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|k| k.as_str() == s)
            .ok_or_else(|| UnknownAction(s.to_owned()))
    }
}

/// Notification urgency (freedesktop `urgency` hint values).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    /// Critical: stays until dealt with in most servers.
    Critical,
}

impl Urgency {
    /// The hint byte.
    #[must_use]
    pub const fn as_byte(self) -> u8 {
        match self {
            Self::Critical => 2,
        }
    }
}

/// Everything the notifier needs to show a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationSpec {
    /// Title: the application name.
    pub summary: String,
    /// Body text from the view.
    pub body: String,
    /// Buttons in display order.
    pub actions: Vec<(ActionKey, String)>,
    /// Always critical so the prompt is not missed.
    pub urgency: Urgency,
    /// Always [`CATEGORY`].
    pub category: &'static str,
    /// Always [`DESKTOP_ENTRY`].
    pub desktop_entry: &'static str,
    /// Keep the notification after an action click so `Details` does not
    /// dismiss the prompt.
    pub resident: bool,
    /// Keep the notification out of the server's history. Every prompt ends
    /// by an answer or the timeout default, and Informant records that
    /// itself, so a closed prompt has no business piling up in the shell.
    pub transient: bool,
    /// Server-side expiry in milliseconds; `0` means never.
    pub expire_ms: i32,
}

/// Failure talking to the notification server.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum NotifyError {
    /// No session bus or no notification server.
    #[error("notification service unavailable: {0}")]
    Unavailable(String),
    /// The server did not answer in time.
    #[error("notification service timed out")]
    Timeout,
}

/// Port: show, close and probe desktop notifications.
pub trait Notifier: Sync {
    /// Show `spec`, replacing `replaces` when given. Returns the id to use for
    /// later replacement or closing.
    fn show(
        &self,
        spec: NotificationSpec,
        replaces: Option<NotificationId>,
    ) -> impl Future<Output = Result<NotificationId, NotifyError>> + Send;

    /// Close a notification. Closing an unknown id is not an error.
    fn close(&self, id: NotificationId) -> impl Future<Output = Result<(), NotifyError>> + Send;

    /// Whether the server renders action buttons.
    fn supports_actions(&self) -> impl Future<Output = bool> + Send;
}

/// How a prompt reaches the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presentation {
    /// Notification with buttons.
    Notification,
    /// The server cannot show buttons: open the prompt window instead.
    WindowOnly,
}

/// Capability fallback.
#[must_use]
pub const fn presentation(supports_actions: bool) -> Presentation {
    if supports_actions {
        Presentation::Notification
    } else {
        Presentation::WindowOnly
    }
}

/// Build the notification for a prompt. Text is taken from the view only.
#[must_use]
pub fn spec_for(view: &PromptView, timeout_ms: i32) -> NotificationSpec {
    let mut body = view.headline.clone();
    body.push('\n');
    body.push_str(&view.destination);
    if let Some(badge) = &view.pending_badge {
        body.push('\n');
        body.push_str(badge);
        body.push_str(" more waiting");
    }
    NotificationSpec {
        summary: view.app_name.clone(),
        body,
        actions: ActionKey::ALL
            .into_iter()
            .map(|k| (k, k.label().to_owned()))
            .collect(),
        urgency: Urgency::Critical,
        category: CATEGORY,
        desktop_entry: DESKTOP_ENTRY,
        resident: true,
        transient: true,
        expire_ms: timeout_ms,
    }
}

/// The decision a clicked button stands for, or `None` for `Details`.
///
/// The scope is whatever the view preselects (process plus domain or host).
/// `Deny` creates a persistent rule, like the Deny button of the Little
/// Snitch alert: a one-shot deny would re-prompt on the next connection.
#[must_use]
pub fn decision_for(action: ActionKey, view: &PromptView) -> Option<Decision> {
    let scope = view
        .scope_options
        .iter()
        .find(|o| o.selected)
        .map_or(RuleScope::ProcessAndHost, |o| o.scope);
    let (verdict, duration) = match action {
        ActionKey::AllowOnce => (Verdict::Allow, RuleDuration::Once),
        ActionKey::AllowAlways => (Verdict::Allow, RuleDuration::Always),
        ActionKey::Deny => (Verdict::Deny, RuleDuration::Always),
        ActionKey::Details => return None,
    };
    Some(Decision {
        verdict,
        duration,
        scope,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn button_labels_fit_a_narrow_notification_card() {
        for key in ActionKey::ALL {
            assert!(
                key.label().chars().count() <= 8,
                "{} would be clipped",
                key.label()
            );
        }
    }

    #[test]
    fn activation_tokens_are_checked_at_the_boundary() {
        assert!(ActivationToken::try_from("abc123".to_owned()).is_ok());
        assert!(ActivationToken::try_from(String::new()).is_err());
        assert!(ActivationToken::try_from("a\nb".to_owned()).is_err());
        assert!(ActivationToken::try_from("a\0b".to_owned()).is_err());
        assert!(ActivationToken::try_from("x".repeat(257)).is_err());
        assert!(ActivationToken::try_from("x".repeat(256)).is_ok());
        let shown = format!("{:?}", ActivationToken::try_from("secret".to_owned()).ok());
        assert!(!shown.contains("secret"), "tokens stay out of logs");
    }

    use super::*;
    use crate::domain::prompt::{PromptId, ScopeOption};

    fn view(selected: RuleScope, badge: Option<&str>) -> PromptView {
        PromptView {
            id: PromptId(1),
            app_name: "curl".into(),
            process_path: "/usr/bin/curl".into(),
            headline: "curl wants to connect to example.com".into(),
            destination: "example.com:443 (tcp)".into(),
            pending_badge: badge.map(str::to_owned),
            status_line: None,
            scope_options: vec![
                ScopeOption {
                    scope: RuleScope::ProcessAny,
                    label: "Any connection".into(),
                    selected: selected == RuleScope::ProcessAny,
                },
                ScopeOption {
                    scope: RuleScope::ProcessAndDomain,
                    label: "Only domain example.com".into(),
                    selected: selected == RuleScope::ProcessAndDomain,
                },
            ],
            duration_options: Vec::new(),
        }
    }

    #[test]
    fn spec_uses_only_view_strings() {
        let v = view(RuleScope::ProcessAndDomain, Some("+2"));
        let spec = spec_for(&v, 30_000);
        assert_eq!(spec.summary, v.app_name);
        assert!(spec.body.contains(&v.headline));
        assert!(spec.body.contains(&v.destination));
        assert!(spec.body.contains("+2"));
        assert_eq!(spec.actions.len(), 4);
        assert_eq!(spec.expire_ms, 30_000);
        assert!(spec.resident);
        assert!(spec.transient, "closed prompts stay out of server history");
        assert_eq!(spec.urgency.as_byte(), 2);
    }

    #[test]
    fn spec_without_badge_has_no_badge_line() {
        let spec = spec_for(&view(RuleScope::ProcessAny, None), 0);
        assert!(!spec.body.contains("more waiting"));
    }

    #[test]
    fn decision_table() {
        let v = view(RuleScope::ProcessAndDomain, None);
        let d = |k| decision_for(k, &v);
        assert_eq!(
            d(ActionKey::AllowOnce),
            Some(Decision {
                verdict: Verdict::Allow,
                duration: RuleDuration::Once,
                scope: RuleScope::ProcessAndDomain
            })
        );
        assert_eq!(
            d(ActionKey::AllowAlways).map(|x| (x.verdict, x.duration)),
            Some((Verdict::Allow, RuleDuration::Always))
        );
        assert_eq!(
            d(ActionKey::Deny).map(|x| (x.verdict, x.duration)),
            Some((Verdict::Deny, RuleDuration::Always))
        );
        assert_eq!(d(ActionKey::Details), None);
    }

    #[test]
    fn decision_falls_back_to_host_scope() {
        let mut v = view(RuleScope::ProcessAny, None);
        v.scope_options.clear();
        assert_eq!(
            decision_for(ActionKey::AllowOnce, &v).map(|d| d.scope),
            Some(RuleScope::ProcessAndHost)
        );
    }

    #[test]
    fn presentation_fallback() {
        assert_eq!(presentation(true), Presentation::Notification);
        assert_eq!(presentation(false), Presentation::WindowOnly);
    }

    #[test]
    fn action_keys_round_trip_and_unknown_is_an_error() {
        for k in ActionKey::ALL {
            assert_eq!(k.as_str().parse::<ActionKey>(), Ok(k));
        }
        assert!("default".parse::<ActionKey>().is_err());
    }
}
