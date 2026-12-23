//! Use case: check that this desktop session can run Informant and say what to
//! fix when it can't.
//!
//! The checks are pure: they read [`Facts`] and return [`Check`]s. The D-Bus
//! and systemd facts come in through [`DesktopProbe`]; the CLI supplies the
//! local ones (display socket, environment, agent socket).

use std::fmt::Write as _;
use std::future::Future;

/// Severity of one check, least to most serious.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Working as intended.
    Ok,
    /// Works, but a feature degrades.
    Warn,
    /// Informant cannot do its job here.
    Fail,
}

/// One line of the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// How serious it is.
    pub level: Level,
    /// What was checked.
    pub title: &'static str,
    /// What was found and, when it is not fine, what to do.
    pub detail: String,
}

/// What `org.freedesktop.Notifications` reported about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationServer {
    /// Server name (`GetServerInformation`).
    pub name: String,
    /// Server version.
    pub version: String,
    /// Notification spec version the server implements.
    pub spec_version: String,
    /// Capability names (`GetCapabilities`).
    pub capabilities: Vec<String>,
}

/// Whether a `StatusNotifierHost` is there to show the tray icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayHost {
    /// No `StatusNotifierWatcher` on the bus.
    NoWatcher,
    /// A watcher exists but no host registered with it.
    NoHost,
    /// A host is registered.
    Present,
}

/// Facts the desktop answers over D-Bus and systemd.
pub trait DesktopProbe: Sync {
    /// The notification server, or `None` when nothing owns the name.
    fn notification_server(&self) -> impl Future<Output = Option<NotificationServer>> + Send;
    /// The tray host state.
    fn tray_host(&self) -> impl Future<Output = TrayHost> + Send;
    /// Whether the systemd user manager's environment has `WAYLAND_DISPLAY`;
    /// `None` when it cannot be read.
    fn user_manager_has_wayland(&self) -> impl Future<Output = Option<bool>> + Send;
}

/// Facts the command line process gathers itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFacts {
    /// `XDG_CURRENT_DESKTOP`, when set.
    pub desktop: Option<String>,
    /// `Ok` when the Wayland socket answers, else why not.
    pub wayland: Result<(), String>,
    /// `Ok` when the agent socket accepts a connection, else why not.
    pub agent: Result<(), String>,
}

/// Everything the checks read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// Gathered in the CLI process.
    pub local: LocalFacts,
    /// Notification server, if any.
    pub notifications: Option<NotificationServer>,
    /// Tray host state.
    pub tray: TrayHost,
    /// `WAYLAND_DISPLAY` in the user manager.
    pub user_manager_wayland: Option<bool>,
}

/// Gather the desktop facts and evaluate them.
pub async fn run<P: DesktopProbe>(probe: &P, local: LocalFacts) -> Vec<Check> {
    let (notifications, tray, user_manager_wayland) = tokio::join!(
        probe.notification_server(),
        probe.tray_host(),
        probe.user_manager_has_wayland(),
    );
    evaluate(&Facts {
        local,
        notifications,
        tray,
        user_manager_wayland,
    })
}

/// Turn facts into checks, in the order they are reported.
#[must_use]
pub fn evaluate(facts: &Facts) -> Vec<Check> {
    let mut checks = vec![
        session_check(facts),
        wayland_check(facts),
        environment_check(facts),
    ];
    checks.extend(notification_checks(facts));
    checks.push(tray_check(facts));
    checks.push(agent_check(facts));
    checks
}

fn check(level: Level, title: &'static str, detail: impl Into<String>) -> Check {
    Check {
        level,
        title,
        detail: detail.into(),
    }
}

fn session_check(facts: &Facts) -> Check {
    facts.local.desktop.as_deref().map_or_else(
        || {
            check(
                Level::Warn,
                "Desktop",
                "XDG_CURRENT_DESKTOP is not set; some servers and portals key off it",
            )
        },
        |desktop| check(Level::Ok, "Desktop", desktop),
    )
}

fn wayland_check(facts: &Facts) -> Check {
    match &facts.local.wayland {
        Ok(()) => check(Level::Ok, "Wayland display", "reachable"),
        Err(reason) => check(Level::Fail, "Wayland display", reason.clone()),
    }
}

fn environment_check(facts: &Facts) -> Check {
    match facts.user_manager_wayland {
        Some(true) => check(
            Level::Ok,
            "User manager environment",
            "WAYLAND_DISPLAY is imported, so windows the agent opens can connect",
        ),
        Some(false) => check(
            Level::Warn,
            "User manager environment",
            "WAYLAND_DISPLAY is missing from the systemd user manager; windows opened by \
             the agent cannot connect. Run: dbus-update-activation-environment --systemd \
             WAYLAND_DISPLAY",
        ),
        None => check(
            Level::Warn,
            "User manager environment",
            "could not read it with `systemctl --user show-environment`",
        ),
    }
}

fn notification_checks(facts: &Facts) -> Vec<Check> {
    let Some(server) = &facts.notifications else {
        return vec![check(
            Level::Fail,
            "Notification server",
            "nothing owns org.freedesktop.Notifications; prompts cannot be shown. Start your \
             shell's notification service",
        )];
    };
    let has = |name: &str| server.capabilities.iter().any(|c| c == name);
    let mut out = vec![check(
        Level::Ok,
        "Notification server",
        format!(
            "{} {} (spec {})",
            server.name, server.version, server.spec_version
        ),
    )];
    out.push(if has("actions") {
        check(Level::Ok, "Notification buttons", "supported")
    } else {
        check(
            Level::Warn,
            "Notification buttons",
            "the server shows no action buttons, so every prompt opens as a window",
        )
    });
    out.push(if has("activation-token") {
        check(
            Level::Ok,
            "Focus on open",
            "the server issues activation tokens, so Details can take focus",
        )
    } else {
        check(
            Level::Warn,
            "Focus on open",
            "no activation-token capability; the Details window may open unfocused under \
             focus-steal prevention",
        )
    });
    out
}

fn tray_check(facts: &Facts) -> Check {
    match facts.tray {
        TrayHost::Present => check(Level::Ok, "Tray", "a StatusNotifierHost is registered"),
        TrayHost::NoHost => check(
            Level::Warn,
            "Tray",
            "a StatusNotifierWatcher exists but no host registered; the tray icon will not show",
        ),
        TrayHost::NoWatcher => check(
            Level::Warn,
            "Tray",
            "no StatusNotifierWatcher; the tray icon appears once your shell or bar provides one",
        ),
    }
}

fn agent_check(facts: &Facts) -> Check {
    match &facts.local.agent {
        Ok(()) => check(Level::Ok, "Agent", "running"),
        Err(reason) => check(
            Level::Fail,
            "Agent",
            format!("{reason}; start it with: systemctl --user start informant.service"),
        ),
    }
}

/// The worst level in `checks`.
#[must_use]
pub fn worst(checks: &[Check]) -> Level {
    checks.iter().map(|c| c.level).max().unwrap_or(Level::Ok)
}

/// The report as text, one line per check.
#[must_use]
pub fn render(checks: &[Check]) -> String {
    let mut out = String::new();
    for c in checks {
        let tag = match c.level {
            Level::Ok => " ok ",
            Level::Warn => "warn",
            Level::Fail => "FAIL",
        };
        let _ = writeln!(out, "[{tag}] {}: {}", c.title, c.detail);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy() -> Facts {
        Facts {
            local: LocalFacts {
                desktop: Some("Hyprland".to_owned()),
                wayland: Ok(()),
                agent: Ok(()),
            },
            notifications: Some(NotificationServer {
                name: "noctalia".to_owned(),
                version: "5.8.0".to_owned(),
                spec_version: "1.2".to_owned(),
                capabilities: ["actions", "activation-token", "body"]
                    .map(str::to_owned)
                    .to_vec(),
            }),
            tray: TrayHost::Present,
            user_manager_wayland: Some(true),
        }
    }

    fn find<'a>(checks: &'a [Check], title: &str) -> Option<&'a Check> {
        checks.iter().find(|c| c.title == title)
    }

    #[test]
    fn a_healthy_session_has_no_warnings() {
        let checks = evaluate(&healthy());
        assert_eq!(worst(&checks), Level::Ok, "{}", render(&checks));
    }

    #[test]
    fn a_server_without_actions_or_tokens_warns() {
        let mut facts = healthy();
        if let Some(server) = facts.notifications.as_mut() {
            server.capabilities = vec!["body".to_owned()];
        }
        let checks = evaluate(&facts);
        assert_eq!(
            find(&checks, "Notification buttons").map(|c| c.level),
            Some(Level::Warn)
        );
        assert_eq!(
            find(&checks, "Focus on open").map(|c| c.level),
            Some(Level::Warn)
        );
        assert_eq!(worst(&checks), Level::Warn);
    }

    #[test]
    fn no_notification_server_fails() {
        let mut facts = healthy();
        facts.notifications = None;
        assert_eq!(worst(&evaluate(&facts)), Level::Fail);
    }

    #[test]
    fn missing_display_and_agent_fail_with_a_fix() {
        let mut facts = healthy();
        facts.local.wayland = Err("no Wayland display".to_owned());
        facts.local.agent = Err("no socket".to_owned());
        let checks = evaluate(&facts);
        assert_eq!(
            find(&checks, "Wayland display").map(|c| c.level),
            Some(Level::Fail)
        );
        let agent = find(&checks, "Agent");
        assert!(agent.is_some_and(|c| c.detail.contains("systemctl --user start")));
    }

    #[test]
    fn user_manager_without_wayland_display_names_the_fix() {
        let mut facts = healthy();
        facts.user_manager_wayland = Some(false);
        let checks = evaluate(&facts);
        let env = find(&checks, "User manager environment");
        assert_eq!(env.map(|c| c.level), Some(Level::Warn));
        assert!(env.is_some_and(|c| c.detail.contains("dbus-update-activation-environment")));
    }

    #[test]
    fn tray_states_map_to_warnings() {
        for tray in [TrayHost::NoWatcher, TrayHost::NoHost] {
            let mut facts = healthy();
            facts.tray = tray;
            let checks = evaluate(&facts);
            assert_eq!(find(&checks, "Tray").map(|c| c.level), Some(Level::Warn));
        }
    }

    #[test]
    fn render_marks_each_level() {
        let text = render(&evaluate(&healthy()));
        assert!(text.starts_with("[ ok ] Desktop: Hyprland\n"), "{text}");
        let mut facts = healthy();
        facts.local.agent = Err("x".to_owned());
        assert!(render(&evaluate(&facts)).contains("[FAIL] Agent: x;"));
    }
}
