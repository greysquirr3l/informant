//! Use case: what the tray "Control Center" shows.
//!
//! [`build_menu`] turns the agent state into a small menu tree; the tray
//! adapter renders that tree and sends back the [`ActionId`] the user picked.
//! Nothing here touches D-Bus, so the whole menu is testable without a bus.
//!
//! Offline policy: the mode radios stay enabled (the mode is a local setting
//! the agent re-syncs when the daemon returns). Items that need the daemon
//! (pause, resume, allow a denied connection) are disabled while it is
//! offline, and a label at the top says so.

use std::fmt;
use std::future::Future;
use std::str::FromStr;

use thiserror::Error;

use crate::application::set_mode::ModeSetting;
use crate::domain::profile::ProfileName;

/// How many recently denied connections the menu lists, whatever the caller
/// passes in.
pub const RECENTLY_DENIED_CAP: usize = 10;

/// Minutes offered by the pause item.
pub const PAUSE_MINUTES: u32 = 5;

/// Whether the daemon stream is attached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DaemonState {
    /// The daemon is connected.
    #[default]
    Online,
    /// The daemon is not connected.
    Offline,
}

/// Connection counters shown in the tooltip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    /// All connections seen.
    pub connections: u64,
    /// Connections allowed.
    pub allowed: u64,
    /// Connections denied.
    pub denied: u64,
}

/// One recently denied connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeniedItem {
    /// Event id the allow actions refer to.
    pub id: u64,
    /// Text shown in the menu, for example `firefox -> example.com:443`.
    pub label: String,
}

/// Everything the tray menu depends on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrayState {
    /// Current prompting mode.
    pub mode: ModeSetting,
    /// Unix seconds until which filtering is paused, if it is.
    pub paused_until: Option<i64>,
    /// Daemon attachment.
    pub daemon: DaemonState,
    /// Prompts still waiting for an answer.
    pub pending: u32,
    /// Counters for the tooltip.
    pub counts: Counts,
    /// Denied connections, newest first. Only the first
    /// [`RECENTLY_DENIED_CAP`] are shown.
    pub recently_denied: Vec<DeniedItem>,
    /// Profile names offered by the switcher, in stored order.
    pub profiles: Vec<ProfileName>,
    /// Active profile, if any.
    pub active_profile: Option<ProfileName>,
}

impl TrayState {
    /// Whether filtering is paused at `now` (unix seconds).
    #[must_use]
    pub fn is_paused(&self, now: i64) -> bool {
        self.paused_until.is_some_and(|until| until > now)
    }
}

/// What a menu entry does when picked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionId {
    /// Switch the prompting mode.
    SetMode(ModeSetting),
    /// Activate a profile.
    SwitchProfile(ProfileName),
    /// Pause filtering for this many minutes.
    Pause(u32),
    /// End a pause early.
    Resume,
    /// Open the monitor window.
    OpenMonitor,
    /// Open the Control Center popover window.
    OpenControlCenter,
    /// Open the prompt window.
    OpenPrompt,
    /// Allow a denied connection once.
    AllowDeniedOnce(u64),
    /// Allow a denied connection with a permanent rule.
    AllowDeniedAlways(u64),
    /// Stop the agent.
    Quit,
}

/// A key string that names no action.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("unknown tray action {0:?}")]
pub struct UnknownAction(pub String);

impl fmt::Display for ActionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SetMode(mode) => write!(f, "mode:{}", mode.as_str()),
            Self::SwitchProfile(name) => write!(f, "profile:{name}"),
            Self::Pause(minutes) => write!(f, "pause:{minutes}"),
            Self::Resume => f.write_str("resume"),
            Self::OpenMonitor => f.write_str("open-monitor"),
            Self::OpenControlCenter => f.write_str("open-control-center"),
            Self::OpenPrompt => f.write_str("open-prompt"),
            Self::AllowDeniedOnce(id) => write!(f, "allow-once:{id}"),
            Self::AllowDeniedAlways(id) => write!(f, "allow-always:{id}"),
            Self::Quit => f.write_str("quit"),
        }
    }
}

impl FromStr for ActionId {
    type Err = UnknownAction;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let unknown = || UnknownAction(s.to_owned());
        match s.split_once(':') {
            Some(("mode", mode)) => mode.parse().map(Self::SetMode).map_err(|_| unknown()),
            Some(("profile", name)) => name
                .parse::<ProfileName>()
                .map(Self::SwitchProfile)
                .map_err(|_| unknown()),
            Some(("pause", minutes)) => minutes.parse().map(Self::Pause).map_err(|_| unknown()),
            Some(("allow-once", id)) => {
                id.parse().map(Self::AllowDeniedOnce).map_err(|_| unknown())
            }
            Some(("allow-always", id)) => id
                .parse()
                .map(Self::AllowDeniedAlways)
                .map_err(|_| unknown()),
            Some(_) => Err(unknown()),
            None => match s {
                "resume" => Ok(Self::Resume),
                "open-monitor" => Ok(Self::OpenMonitor),
                "open-control-center" => Ok(Self::OpenControlCenter),
                "open-prompt" => Ok(Self::OpenPrompt),
                "quit" => Ok(Self::Quit),
                _ => Err(unknown()),
            },
        }
    }
}

/// One option of a radio group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadioOption {
    /// Action sent when picked.
    pub id: ActionId,
    /// Text shown.
    pub text: String,
    /// Whether this option is the current one.
    pub selected: bool,
    /// Whether it can be picked.
    pub enabled: bool,
}

/// One entry of the menu tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// Greyed-out text.
    Label {
        /// Text shown.
        text: String,
    },
    /// A clickable entry.
    Action {
        /// Action sent when clicked.
        id: ActionId,
        /// Text shown.
        text: String,
        /// Whether it can be clicked.
        enabled: bool,
    },
    /// A group of mutually exclusive options.
    Radio {
        /// The options, in display order.
        options: Vec<RadioOption>,
    },
    /// A divider.
    Separator,
    /// A nested menu.
    Submenu {
        /// Text shown.
        text: String,
        /// Entries inside.
        items: Vec<Self>,
        /// Whether it can be opened.
        enabled: bool,
    },
}

/// The whole menu, top to bottom.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MenuModel {
    /// Top-level entries.
    pub items: Vec<Item>,
}

/// Which icon the tray shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconKind {
    /// Alert mode, connected.
    Alert,
    /// Silent mode, connected.
    Silent,
    /// Deny-all mode, connected.
    DenyAll,
    /// Filtering is paused.
    Paused,
    /// The daemon is offline.
    Offline,
}

/// What the tray adapter calls when the user picks an entry.
pub trait TrayCommands: Sync {
    /// Carry out `id`. Failures are the implementor's to report; the tray has
    /// nothing useful to do with them.
    fn act(&self, id: ActionId) -> impl Future<Output = ()> + Send;
}

/// Icon for `state` at `now`. Offline beats paused beats the mode.
#[must_use]
pub fn icon_for(state: &TrayState, now: i64) -> IconKind {
    if state.daemon == DaemonState::Offline {
        IconKind::Offline
    } else if state.is_paused(now) {
        IconKind::Paused
    } else {
        match state.mode {
            ModeSetting::Alert => IconKind::Alert,
            ModeSetting::SilentAllow | ModeSetting::SilentDeny => IconKind::Silent,
            ModeSetting::DenyAll => IconKind::DenyAll,
        }
    }
}

/// Tooltip title and text.
#[must_use]
pub fn tooltip(state: &TrayState, now: i64) -> (String, String) {
    let text = if state.daemon == DaemonState::Offline {
        "Daemon offline".to_owned()
    } else {
        let c = state.counts;
        let counts = format!(
            "{} {} \u{b7} {} allowed \u{b7} {} denied",
            c.connections,
            plural(c.connections, "connection", "connections"),
            c.allowed,
            c.denied
        );
        if state.is_paused(now) {
            format!("Filtering paused \u{b7} {counts}")
        } else {
            counts
        }
    };
    ("Informant".to_owned(), text)
}

/// Build the menu for `state` at `now` (unix seconds).
#[must_use]
pub fn build_menu(state: &TrayState, now: i64) -> MenuModel {
    let online = state.daemon == DaemonState::Online;
    let mut items = Vec::new();

    if !online {
        items.push(Item::Label {
            text: "Daemon offline".to_owned(),
        });
        items.push(Item::Separator);
    }

    items.push(mode_radio(state.mode));
    items.push(Item::Separator);
    items.push(profile_submenu(state, online));
    items.push(Item::Separator);
    items.push(pause_item(state, now, online));
    items.push(Item::Separator);

    if state.pending > 0 {
        items.push(Item::Action {
            id: ActionId::OpenPrompt,
            text: format!(
                "{} pending {}\u{2026}",
                state.pending,
                plural(u64::from(state.pending), "prompt", "prompts")
            ),
            enabled: true,
        });
    }
    items.push(denied_submenu(&state.recently_denied, online));
    items.push(Item::Action {
        id: ActionId::OpenControlCenter,
        text: "Open Control Center".to_owned(),
        enabled: true,
    });
    items.push(Item::Action {
        id: ActionId::OpenMonitor,
        text: "Open Monitor".to_owned(),
        enabled: true,
    });
    items.push(Item::Separator);
    items.push(Item::Action {
        id: ActionId::Quit,
        text: "Quit Informant".to_owned(),
        enabled: true,
    });
    MenuModel { items }
}

fn mode_radio(current: ModeSetting) -> Item {
    let options = [
        (ModeSetting::Alert, "Alert"),
        (ModeSetting::SilentAllow, "Silent \u{2013} allow"),
        (ModeSetting::SilentDeny, "Silent \u{2013} deny"),
        (ModeSetting::DenyAll, "Deny all"),
    ]
    .into_iter()
    .map(|(mode, text)| RadioOption {
        id: ActionId::SetMode(mode),
        text: text.to_owned(),
        selected: mode == current,
        enabled: true,
    })
    .collect();
    Item::Radio { options }
}

fn profile_submenu(state: &TrayState, online: bool) -> Item {
    let title = state.active_profile.as_ref().map_or_else(
        || "Profile: none".to_owned(),
        |name| format!("Profile: {name}"),
    );
    let items = if state.profiles.is_empty() {
        vec![Item::Label {
            text: "No profiles yet".to_owned(),
        }]
    } else {
        vec![Item::Radio {
            options: state
                .profiles
                .iter()
                .map(|name| RadioOption {
                    id: ActionId::SwitchProfile(name.clone()),
                    text: name.to_string(),
                    selected: state.active_profile.as_ref() == Some(name),
                    enabled: online,
                })
                .collect(),
        }]
    };
    Item::Submenu {
        text: title,
        enabled: true,
        items,
    }
}

fn pause_item(state: &TrayState, now: i64, online: bool) -> Item {
    state.paused_until.filter(|until| *until > now).map_or_else(
        || Item::Action {
            id: ActionId::Pause(PAUSE_MINUTES),
            text: format!("Pause filtering for {PAUSE_MINUTES} minutes"),
            enabled: online,
        },
        |until| {
            let minutes = until.saturating_sub(now).saturating_add(59) / 60;
            Item::Action {
                id: ActionId::Resume,
                text: format!("Resume filtering ({minutes} min left)"),
                enabled: online,
            }
        },
    )
}

fn denied_submenu(denied: &[DeniedItem], online: bool) -> Item {
    let items: Vec<Item> = denied
        .iter()
        .take(RECENTLY_DENIED_CAP)
        .map(|d| Item::Submenu {
            text: d.label.clone(),
            enabled: online,
            items: vec![
                Item::Action {
                    id: ActionId::AllowDeniedOnce(d.id),
                    text: "Allow once".to_owned(),
                    enabled: online,
                },
                Item::Action {
                    id: ActionId::AllowDeniedAlways(d.id),
                    text: "Allow always".to_owned(),
                    enabled: online,
                },
            ],
        })
        .collect();
    if items.is_empty() {
        Item::Submenu {
            text: "Recently denied".to_owned(),
            enabled: true,
            items: vec![Item::Label {
                text: "Nothing denied recently".to_owned(),
            }],
        }
    } else {
        Item::Submenu {
            text: "Recently denied".to_owned(),
            enabled: true,
            items,
        }
    }
}

const fn plural<'a>(n: u64, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 { one } else { many }
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    const NOW: i64 = 1_000;

    fn denied(n: u64) -> Vec<DeniedItem> {
        (0..n)
            .map(|i| DeniedItem {
                id: i,
                label: format!("app{i} -> host{i}:443"),
            })
            .collect()
    }

    fn radio(model: &MenuModel) -> Option<&[RadioOption]> {
        model.items.iter().find_map(|i| match i {
            Item::Radio { options } => Some(options.as_slice()),
            _ => None,
        })
    }

    fn denied_menu(model: &MenuModel) -> Option<&[Item]> {
        model.items.iter().find_map(|i| match i {
            Item::Submenu { text, items, .. } if text == "Recently denied" => {
                Some(items.as_slice())
            }
            _ => None,
        })
    }

    fn action<'a>(model: &'a MenuModel, wanted: &ActionId) -> Option<(&'a str, bool)> {
        model.items.iter().find_map(|i| match i {
            Item::Action { id, text, enabled } if id == wanted => Some((text.as_str(), *enabled)),
            _ => None,
        })
    }

    #[test]
    fn radio_selects_the_current_mode() -> R {
        for mode in [
            ModeSetting::Alert,
            ModeSetting::SilentAllow,
            ModeSetting::SilentDeny,
            ModeSetting::DenyAll,
        ] {
            let model = build_menu(
                &TrayState {
                    mode,
                    ..TrayState::default()
                },
                NOW,
            );
            let options = radio(&model).ok_or("no radio")?;
            assert_eq!(options.len(), 4);
            let selected: Vec<_> = options.iter().filter(|o| o.selected).collect();
            assert_eq!(selected.len(), 1);
            assert!(matches!(selected.first(), Some(o) if o.id == ActionId::SetMode(mode)));
        }
        Ok(())
    }

    #[test]
    fn pause_item_offers_five_minutes() -> R {
        let model = build_menu(&TrayState::default(), NOW);
        let (text, enabled) = action(&model, &ActionId::Pause(5)).ok_or("no pause item")?;
        assert_eq!(text, "Pause filtering for 5 minutes");
        assert!(enabled);
        Ok(())
    }

    #[test]
    fn paused_state_shows_resume_with_minutes_rounded_up() -> R {
        let state = TrayState {
            paused_until: Some(NOW + 61),
            ..TrayState::default()
        };
        let model = build_menu(&state, NOW);
        let (text, _) = action(&model, &ActionId::Resume).ok_or("no resume item")?;
        assert_eq!(text, "Resume filtering (2 min left)");
        assert!(action(&model, &ActionId::Pause(5)).is_none());
        Ok(())
    }

    #[test]
    fn expired_pause_is_not_paused() {
        let state = TrayState {
            paused_until: Some(NOW),
            ..TrayState::default()
        };
        assert!(!state.is_paused(NOW));
        assert_eq!(icon_for(&state, NOW), IconKind::Alert);
    }

    #[test]
    fn offline_disables_daemon_items_but_not_modes() -> R {
        let state = TrayState {
            daemon: DaemonState::Offline,
            recently_denied: denied(1),
            ..TrayState::default()
        };
        let model = build_menu(&state, NOW);
        assert!(
            matches!(model.items.first(), Some(Item::Label { text }) if text == "Daemon offline")
        );
        let (_, enabled) = action(&model, &ActionId::Pause(5)).ok_or("no pause")?;
        assert!(!enabled);
        assert!(radio(&model).ok_or("no radio")?.iter().all(|o| o.enabled));
        let inner = denied_menu(&model).ok_or("no denied menu")?;
        assert!(matches!(
            inner.first(),
            Some(Item::Submenu { enabled: false, items, .. })
                if items.iter().all(|i| matches!(i, Item::Action { enabled: false, .. }))
        ));
        let (_, monitor_enabled) = action(&model, &ActionId::OpenMonitor).ok_or("no monitor")?;
        assert!(monitor_enabled);
        Ok(())
    }

    #[test]
    fn recently_denied_is_capped_and_keeps_order() -> R {
        let state = TrayState {
            recently_denied: denied(25),
            ..TrayState::default()
        };
        let model = build_menu(&state, NOW);
        let inner = denied_menu(&model).ok_or("no denied menu")?;
        assert_eq!(inner.len(), RECENTLY_DENIED_CAP);
        assert!(
            matches!(inner.first(), Some(Item::Submenu { text, .. }) if text == "app0 -> host0:443")
        );
        let Some(Item::Submenu { items, .. }) = inner.get(9) else {
            return Err("tenth entry missing".into());
        };
        assert!(matches!(
            items.as_slice(),
            [
                Item::Action {
                    id: ActionId::AllowDeniedOnce(9),
                    ..
                },
                Item::Action {
                    id: ActionId::AllowDeniedAlways(9),
                    ..
                },
            ]
        ));
        Ok(())
    }

    #[test]
    fn empty_denied_list_shows_a_label() -> R {
        let model = build_menu(&TrayState::default(), NOW);
        let inner = denied_menu(&model).ok_or("no denied menu")?;
        assert_eq!(
            inner,
            [Item::Label {
                text: "Nothing denied recently".to_owned()
            }]
        );
        Ok(())
    }

    #[test]
    fn pending_item_only_when_pending() -> R {
        let none = build_menu(&TrayState::default(), NOW);
        assert!(action(&none, &ActionId::OpenPrompt).is_none());
        for (pending, text) in [
            (1, "1 pending prompt\u{2026}"),
            (3, "3 pending prompts\u{2026}"),
        ] {
            let model = build_menu(
                &TrayState {
                    pending,
                    ..TrayState::default()
                },
                NOW,
            );
            let (got, enabled) = action(&model, &ActionId::OpenPrompt).ok_or("no pending item")?;
            assert_eq!(got, text);
            assert!(enabled);
        }
        Ok(())
    }

    #[test]
    fn menu_offers_open_control_center_before_the_monitor() -> R {
        let model = build_menu(&TrayState::default(), NOW);
        let (text, enabled) =
            action(&model, &ActionId::OpenControlCenter).ok_or("no control center item")?;
        assert_eq!(text, "Open Control Center");
        assert!(enabled);
        let ids: Vec<&ActionId> = model
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Action { id, .. } => Some(id),
                _ => None,
            })
            .collect();
        let cc = ids
            .iter()
            .position(|id| **id == ActionId::OpenControlCenter)
            .ok_or("missing control center")?;
        let monitor = ids
            .iter()
            .position(|id| **id == ActionId::OpenMonitor)
            .ok_or("missing monitor")?;
        assert!(cc < monitor);
        Ok(())
    }

    #[test]
    fn menu_ends_with_monitor_separator_quit() {
        let model = build_menu(&TrayState::default(), NOW);
        let tail: Vec<_> = model.items.iter().rev().take(3).collect();
        assert!(matches!(
            tail.as_slice(),
            [
                Item::Action { id: ActionId::Quit, text, .. },
                Item::Separator,
                Item::Action { id: ActionId::OpenMonitor, .. },
            ] if text == "Quit Informant"
        ));
    }

    fn profile_menu(model: &MenuModel) -> Option<&[Item]> {
        model.items.iter().find_map(|item| match item {
            Item::Submenu { text, items, .. } if text.starts_with("Profile:") => {
                Some(items.as_slice())
            }
            _ => None,
        })
    }

    #[test]
    fn profile_submenu_offers_stored_profiles_with_the_active_one_selected() -> R {
        let state = TrayState {
            profiles: vec!["Home".parse()?, "Work".parse()?],
            active_profile: Some("Home".parse()?),
            ..TrayState::default()
        };
        let model = build_menu(&state, NOW);
        let submenu = profile_menu(&model).ok_or("no profile submenu")?;
        let Some(Item::Radio { options }) = submenu.first() else {
            return Err("profile submenu should hold a radio".into());
        };
        assert_eq!(options.len(), 2);
        let home: ProfileName = "Home".parse()?;
        let home_id = ActionId::SwitchProfile(home);
        assert!(
            options
                .first()
                .is_some_and(|o| o.selected && o.text == "Home" && o.id == home_id)
        );
        assert!(
            options
                .get(1)
                .is_some_and(|o| !o.selected && o.text == "Work")
        );
        assert!(
            model
                .items
                .iter()
                .any(|item| matches!(item, Item::Submenu { text, .. } if text == "Profile: Home"))
        );
        Ok(())
    }

    #[test]
    fn empty_profile_submenu_says_there_are_none_and_offline_disables_options() -> R {
        let empty = build_menu(&TrayState::default(), NOW);
        let submenu = profile_menu(&empty).ok_or("no profile submenu")?;
        assert_eq!(
            submenu,
            [Item::Label {
                text: "No profiles yet".to_owned()
            }]
        );
        let offline = build_menu(
            &TrayState {
                daemon: DaemonState::Offline,
                profiles: vec!["Home".parse()?],
                active_profile: None,
                ..TrayState::default()
            },
            NOW,
        );
        let submenu = profile_menu(&offline).ok_or("no profile submenu")?;
        assert!(matches!(
            submenu.first(),
            Some(Item::Radio { options }) if options.iter().all(|o| !o.enabled && !o.selected)
        ));
        Ok(())
    }

    #[test]
    fn icon_priority_table() {
        let paused = Some(NOW + 60);
        let cases = [
            (
                DaemonState::Offline,
                paused,
                ModeSetting::DenyAll,
                IconKind::Offline,
            ),
            (
                DaemonState::Online,
                paused,
                ModeSetting::DenyAll,
                IconKind::Paused,
            ),
            (
                DaemonState::Online,
                None,
                ModeSetting::Alert,
                IconKind::Alert,
            ),
            (
                DaemonState::Online,
                None,
                ModeSetting::SilentAllow,
                IconKind::Silent,
            ),
            (
                DaemonState::Online,
                None,
                ModeSetting::SilentDeny,
                IconKind::Silent,
            ),
            (
                DaemonState::Online,
                None,
                ModeSetting::DenyAll,
                IconKind::DenyAll,
            ),
        ];
        for (daemon, paused_until, mode, want) in cases {
            let state = TrayState {
                mode,
                paused_until,
                daemon,
                ..TrayState::default()
            };
            assert_eq!(icon_for(&state, NOW), want);
        }
    }

    #[test]
    fn tooltip_strings() {
        let mut state = TrayState {
            counts: Counts {
                connections: 12,
                allowed: 9,
                denied: 3,
            },
            ..TrayState::default()
        };
        assert_eq!(
            tooltip(&state, NOW),
            (
                "Informant".to_owned(),
                "12 connections \u{b7} 9 allowed \u{b7} 3 denied".to_owned()
            )
        );
        state.counts = Counts {
            connections: 1,
            allowed: 1,
            denied: 0,
        };
        assert_eq!(
            tooltip(&state, NOW).1,
            "1 connection \u{b7} 1 allowed \u{b7} 0 denied"
        );
        state.counts = Counts::default();
        assert_eq!(
            tooltip(&state, NOW).1,
            "0 connections \u{b7} 0 allowed \u{b7} 0 denied"
        );
        state.paused_until = Some(NOW + 1);
        assert!(tooltip(&state, NOW).1.starts_with("Filtering paused"));
        state.daemon = DaemonState::Offline;
        assert_eq!(tooltip(&state, NOW).1, "Daemon offline");
    }

    struct Recorder(std::sync::Mutex<Vec<ActionId>>);

    impl TrayCommands for Recorder {
        fn act(&self, id: ActionId) -> impl Future<Output = ()> + Send {
            if let Ok(mut seen) = self.0.lock() {
                seen.push(id);
            }
            std::future::ready(())
        }
    }

    #[tokio::test]
    async fn commands_port_receives_the_action() -> R {
        let recorder = Recorder(std::sync::Mutex::new(Vec::new()));
        recorder.act(ActionId::Quit).await;
        let seen = recorder.0.lock().map_err(|_| "poisoned")?;
        assert_eq!(seen.as_slice(), [ActionId::Quit]);
        Ok(())
    }

    #[test]
    fn action_keys_round_trip() -> R {
        let ids = [
            ActionId::SetMode(ModeSetting::Alert),
            ActionId::SetMode(ModeSetting::SilentAllow),
            ActionId::SetMode(ModeSetting::SilentDeny),
            ActionId::SetMode(ModeSetting::DenyAll),
            ActionId::SwitchProfile("Home".parse()?),
            ActionId::Pause(5),
            ActionId::Resume,
            ActionId::OpenMonitor,
            ActionId::OpenControlCenter,
            ActionId::OpenPrompt,
            ActionId::AllowDeniedOnce(u64::MAX),
            ActionId::AllowDeniedAlways(0),
            ActionId::Quit,
        ];
        for id in ids {
            assert_eq!(id.to_string().parse::<ActionId>()?, id);
        }
        assert_eq!(ActionId::Pause(5).to_string(), "pause:5");
        assert_eq!(
            ActionId::SetMode(ModeSetting::DenyAll).to_string(),
            "mode:deny-all"
        );
        assert_eq!(
            ActionId::SwitchProfile("Home".parse()?).to_string(),
            "profile:Home"
        );
        for bad in [
            "",
            "mode:nope",
            "profile:",
            "profile:   ",
            "pause:x",
            "allow-once:-1",
            "bogus:1",
            "quit:1",
        ] {
            assert!(bad.parse::<ActionId>().is_err(), "{bad}");
        }
        Ok(())
    }
}
