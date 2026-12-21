//! Pure view model for the Control Center popover window.
//!
//! Everything the popover paints is decided here from the same DTOs the tray
//! tooltip uses: the filtering toggle, the profile selector, the blocklist
//! toggle, the per-app usage bars, the stat tiles and the close decisions.
//! Nothing here reads a clock or touches I/O.

use crate::application::activity_chart::ActivityData;
use crate::application::connections_vm::count_label;
use crate::application::ipc::{BlocklistDto, CountsDto, mode};

/// Most app rows painted under the chart.
pub const APP_ROW_CAP: usize = 5;
/// Minutes of activity selected when the popover opens.
pub const RECENT_SPAN_BUCKETS: usize = 10;

/// State of the filtering / Silent mode toggle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterToggleVm {
    /// Whether filtering is in Alert mode ("on").
    pub on: bool,
    /// Short label painted on the button.
    pub label: &'static str,
    /// Hover explanation.
    pub title: String,
    /// Mode requested when the toggle is clicked.
    pub next_mode: &'static str,
}

/// Build the filtering / Silent mode toggle from the snapshot's mode string.
#[must_use]
pub fn filter_toggle(current_mode: &str) -> FilterToggleVm {
    if current_mode == mode::ALERT {
        FilterToggleVm {
            on: true,
            label: "Filtering",
            title: "Filtering is on (Alert mode). Click for Silent mode.".to_owned(),
            next_mode: mode::SILENT_ALLOW,
        }
    } else {
        FilterToggleVm {
            on: false,
            label: "Silent",
            title: "Silent mode is on. Click for Alert mode.".to_owned(),
            next_mode: mode::ALERT,
        }
    }
}

/// State and action plan of the notification-sound toggle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundToggleVm {
    /// Whether notification sounds are enabled.
    pub on: bool,
    /// Hover explanation.
    pub title: String,
    /// Value written to `sound_alerts` when clicked.
    pub next: bool,
}

/// Build the notification-sound toggle from the snapshot's `sound_alerts`.
#[must_use]
pub fn sound_toggle(enabled: bool) -> SoundToggleVm {
    let (title, next) = if enabled {
        ("Notification sounds are on. Click to turn them off.", false)
    } else {
        ("Notification sounds are off. Click to turn them on.", true)
    };
    SoundToggleVm {
        on: enabled,
        title: title.to_owned(),
        next,
    }
}

/// One profile in the selector menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileVm {
    /// Profile name.
    pub name: String,
    /// Whether this is the active profile.
    pub active: bool,
}

/// Build the profile rows from the list-profiles reply.
#[must_use]
pub fn profile_rows(profiles: &[crate::application::ipc::ProfileDto]) -> Vec<ProfileVm> {
    profiles
        .iter()
        .map(|profile| ProfileVm {
            name: profile.name.clone(),
            active: profile.active,
        })
        .collect()
}

/// Text shown on the Active Profile button.
#[must_use]
pub fn active_profile_label(active: Option<&str>) -> String {
    active.unwrap_or("None").to_owned()
}

/// One blocklist enable/disable change the toggle wants to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlocklistChange {
    /// Subscription name as the agent knows it.
    pub name: String,
    /// Target state.
    pub enabled: bool,
}

/// State and action plan of the blocklists toggle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlocklistToggleVm {
    /// Whether at least one subscription is enabled.
    pub on: bool,
    /// Enabled subscriptions.
    pub enabled: u32,
    /// Stored subscriptions.
    pub total: u32,
    /// Whether the control has nothing to act on.
    pub disabled: bool,
    /// Hover explanation.
    pub title: String,
    /// Changes to send when clicked; empty when disabled.
    pub plan: Vec<BlocklistChange>,
}

/// Build the blocklists toggle from the list-blocklists reply.
///
/// On means at least one subscription is enabled. Clicking an on toggle
/// disables every enabled subscription; clicking an off toggle enables every
/// stored subscription. With no subscriptions the control is disabled rather
/// than a dead button.
#[must_use]
pub fn blocklist_toggle(subscriptions: &[BlocklistDto]) -> BlocklistToggleVm {
    let total = u32::try_from(subscriptions.len()).unwrap_or(u32::MAX);
    let enabled =
        u32::try_from(subscriptions.iter().filter(|s| s.enabled).count()).unwrap_or(u32::MAX);
    if total == 0 {
        return BlocklistToggleVm {
            on: false,
            enabled: 0,
            total: 0,
            disabled: true,
            title: "No blocklists configured".to_owned(),
            plan: Vec::new(),
        };
    }
    let on = enabled > 0;
    let plan = if on {
        subscriptions
            .iter()
            .filter(|s| s.enabled)
            .map(|s| BlocklistChange {
                name: s.name.clone(),
                enabled: false,
            })
            .collect()
    } else {
        subscriptions
            .iter()
            .map(|s| BlocklistChange {
                name: s.name.clone(),
                enabled: true,
            })
            .collect()
    };
    let title = if on {
        format!("{enabled} of {total} blocklists enabled. Click to disable all.")
    } else {
        format!("Blocklists off ({total} configured). Click to enable all.")
    };
    BlocklistToggleVm {
        on,
        enabled,
        total,
        disabled: false,
        title,
        plan,
    }
}

/// Per-app connection counts for one span, read from the history store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppUsage {
    /// Process path as stored (empty when unknown).
    pub process: String,
    /// Connections in the span.
    pub connections: u64,
    /// Denied or rejected connections in the span.
    pub denied: u64,
}

/// One painted per-app usage row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppRowVm {
    /// Short process name.
    pub name: String,
    /// Formatted connection count.
    pub connections_label: String,
    /// Bar width, 0..=100.
    pub bar_percent: u32,
    /// Whether any connection in the span was denied.
    pub denied: bool,
    /// Hover text.
    pub title: String,
}

fn app_name(process: &str) -> String {
    let trimmed = process.trim_end_matches('/');
    let name = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if name.is_empty() {
        "unknown process".to_owned()
    } else {
        name.to_owned()
    }
}

/// Turn raw per-app counts into sorted rows with bar widths.
///
/// Rows with no connections are dropped, ties sort by process path, and at
/// most `cap` rows are returned.
#[must_use]
pub fn app_rows(usage: &[AppUsage], cap: usize) -> Vec<AppRowVm> {
    let mut rows: Vec<&AppUsage> = usage.iter().filter(|entry| entry.connections > 0).collect();
    rows.sort_by(|a, b| {
        b.connections
            .cmp(&a.connections)
            .then_with(|| a.process.cmp(&b.process))
    });
    let max = rows.first().map_or(0, |first| first.connections);
    rows.into_iter()
        .take(cap)
        .map(|entry| {
            let percent = entry
                .connections
                .saturating_mul(100)
                .saturating_add(max / 2)
                .checked_div(max)
                .unwrap_or(0);
            let bar_percent = u32::try_from(percent).unwrap_or(100).clamp(1, 100);
            AppRowVm {
                name: app_name(&entry.process),
                connections_label: count_label(entry.connections),
                bar_percent,
                denied: entry.denied > 0,
                title: format!(
                    "{} connections, {} denied",
                    count_label(entry.connections),
                    count_label(entry.denied)
                ),
            }
        })
        .collect()
}

/// Connection totals over the last 24 hours, read from the history store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DayTotals {
    /// Connections recorded in the last 24 hours.
    pub connections: u64,
    /// Denied or rejected connections in the last 24 hours.
    pub denied: u64,
    /// Connections decided by a rule in the last 24 hours.
    pub rule_hits: u64,
}

/// Values painted in the three stat tiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TilesVm {
    /// Denied in the last 24 hours.
    pub denied_24h: String,
    /// Connection count from the agent snapshot.
    pub connections: String,
    /// Rule hits in the last 24 hours.
    pub rule_hits: String,
}

/// Build the stat tile strings. Missing history or snapshot shows an em dash.
#[must_use]
pub fn tiles_vm(day: Option<&DayTotals>, counts: Option<&CountsDto>) -> TilesVm {
    let denied_24h = day.map_or_else(|| "—".to_owned(), |d| count_label(d.denied));
    let connections = counts.map_or_else(
        || day.map_or_else(|| "—".to_owned(), |d| count_label(d.connections)),
        |c| count_label(c.connections),
    );
    let rule_hits = day.map_or_else(|| "—".to_owned(), |d| count_label(d.rule_hits));
    TilesVm {
        denied_24h,
        connections,
        rule_hits,
    }
}

/// Format the count shown in the Recently Denied badge.
#[must_use]
pub fn denied_badge_label(count: usize) -> String {
    count_label(u64::try_from(count).unwrap_or(u64::MAX))
}

/// The span selected when the chart opens: the last
/// [`RECENT_SPAN_BUCKETS`] buckets, or all buckets when there are fewer.
#[must_use]
pub fn initial_span(bucket_count: usize) -> Option<(usize, usize)> {
    if bucket_count == 0 {
        return None;
    }
    let take = bucket_count.min(RECENT_SPAN_BUCKETS);
    Some((bucket_count - take, bucket_count - 1))
}

/// Clamp a drag's bucket pair to the loaded chart.
#[must_use]
pub fn clamp_span(data: &ActivityData, first: usize, last: usize) -> Option<(usize, usize)> {
    data.selection_vm(first, last)
        .map(|selection| (selection.first, selection.last))
}

/// Nanosecond bounds `[since, until)` of a selected bucket span.
#[must_use]
pub fn span_bounds(data: &ActivityData, first: usize, last: usize) -> Option<(i64, i64)> {
    let (lo, hi) = clamp_span(data, first, last)?;
    let since = *data.starts_nanos.get(lo)?;
    let until = *data.starts_nanos.get(hi.checked_add(1)?)?;
    (until > since).then_some((since, until))
}

/// Whether a key press closes the popover.
#[must_use]
pub const fn key_closes(key: &str) -> bool {
    key.eq_ignore_ascii_case("escape")
}

/// Whether a window activation change closes the popover: only a real loss of
/// focus after it had been active closes it.
#[must_use]
pub const fn deactivation_closes(was_active: bool, active: bool) -> bool {
    was_active && !active
}

/// Footer version label.
#[must_use]
pub fn version_label(version: &str) -> String {
    format!("Informant {version}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::activity_chart::{
        ActivityChart, ActivityHistory, ChartEvent, ChartNow, Range, WindowTotals,
    };
    use crate::application::ipc::ProfileDto;
    use crate::application::record_event::StoreError;

    type R = Result<(), Box<dyn std::error::Error>>;

    const NOON: i64 = 1_772_971_200;
    const NANOS: i64 = 1_000_000_000;

    struct EmptyHistory;

    impl ActivityHistory for EmptyHistory {
        fn samples(
            &self,
            _since_nanos: i64,
            _until_nanos: i64,
            _step_nanos: i64,
        ) -> Result<Vec<ChartEvent>, StoreError> {
            Ok(Vec::new())
        }

        fn totals(&self, _since_nanos: i64, _until_nanos: i64) -> Result<WindowTotals, StoreError> {
            Ok(WindowTotals::default())
        }
    }

    fn hour_data() -> Result<ActivityData, Box<dyn std::error::Error>> {
        let now = ChartNow::fixed(NOON * NANOS, 0);
        Ok(ActivityChart::new(EmptyHistory).load(Range::Hour, &now)?)
    }

    fn blocklist(name: &str, enabled: bool) -> BlocklistDto {
        BlocklistDto {
            name: name.to_owned(),
            url: "https://example.com/list.txt".to_owned(),
            kind: "hosts".to_owned(),
            refresh: "daily".to_owned(),
            last_fetched: None,
            entry_count: 0,
            enabled,
        }
    }

    #[test]
    fn filter_toggle_switches_between_alert_and_silent() {
        let alert = filter_toggle(mode::ALERT);
        assert!(alert.on);
        assert_eq!(alert.label, "Filtering");
        assert_eq!(alert.next_mode, mode::SILENT_ALLOW);
        for silent in [mode::SILENT_ALLOW, mode::SILENT_DENY, mode::DENY_ALL] {
            let toggle = filter_toggle(silent);
            assert!(!toggle.on, "{silent}");
            assert_eq!(toggle.label, "Silent");
            assert_eq!(toggle.next_mode, mode::ALERT);
        }
    }

    #[test]
    fn sound_toggle_flips_the_sound_alerts_key() {
        let off = sound_toggle(false);
        assert!(!off.on);
        assert!(off.next);
        assert!(off.title.contains("off"));
        let on = sound_toggle(true);
        assert!(on.on);
        assert!(!on.next);
        assert!(on.title.contains("on"));
    }

    #[test]
    fn profile_rows_mark_the_active_one() {
        let rows = profile_rows(&[
            ProfileDto {
                name: "Home".to_owned(),
                rules: Vec::new(),
                active: false,
            },
            ProfileDto {
                name: "Office".to_owned(),
                rules: Vec::new(),
                active: true,
            },
        ]);
        assert_eq!(
            rows,
            [
                ProfileVm {
                    name: "Home".to_owned(),
                    active: false
                },
                ProfileVm {
                    name: "Office".to_owned(),
                    active: true
                }
            ]
        );
        assert_eq!(active_profile_label(Some("Office")), "Office");
        assert_eq!(active_profile_label(None), "None");
    }

    #[test]
    fn blocklist_toggle_plans_enable_and_disable() {
        let empty = blocklist_toggle(&[]);
        assert!(empty.disabled);
        assert!(!empty.on);
        assert_eq!(empty.plan.len(), 0);

        let off = blocklist_toggle(&[blocklist("ads", false), blocklist("trackers", false)]);
        assert!(!off.disabled);
        assert!(!off.on);
        assert_eq!((off.enabled, off.total), (0, 2));
        assert_eq!(
            off.plan,
            [
                BlocklistChange {
                    name: "ads".to_owned(),
                    enabled: true
                },
                BlocklistChange {
                    name: "trackers".to_owned(),
                    enabled: true
                }
            ]
        );

        let mixed = blocklist_toggle(&[blocklist("ads", true), blocklist("trackers", false)]);
        assert!(mixed.on);
        assert_eq!((mixed.enabled, mixed.total), (1, 2));
        assert_eq!(
            mixed.plan,
            [BlocklistChange {
                name: "ads".to_owned(),
                enabled: false
            }]
        );
        assert!(mixed.title.contains("1 of 2"));
    }

    #[test]
    fn app_rows_sort_cap_and_scale_the_bar() {
        let usage = [
            AppUsage {
                process: "/usr/bin/curl".to_owned(),
                connections: 2,
                denied: 0,
            },
            AppUsage {
                process: "/opt/apps/Firefox".to_owned(),
                connections: 8,
                denied: 3,
            },
            AppUsage {
                process: String::new(),
                connections: 4,
                denied: 0,
            },
            AppUsage {
                process: "/usr/bin/curl/".to_owned(),
                connections: 1,
                denied: 0,
            },
            AppUsage {
                process: "/usr/bin/zero".to_owned(),
                connections: 0,
                denied: 1,
            },
            AppUsage {
                process: "/usr/bin/a".to_owned(),
                connections: 1,
                denied: 0,
            },
            AppUsage {
                process: "/usr/bin/b".to_owned(),
                connections: 1,
                denied: 0,
            },
        ];
        let rows = app_rows(&usage, APP_ROW_CAP);
        assert_eq!(rows.len(), APP_ROW_CAP);
        assert_eq!(rows.first().map(|r| r.name.as_str()), Some("Firefox"));
        assert_eq!(rows.first().map(|r| r.bar_percent), Some(100));
        assert!(rows.first().is_some_and(|r| r.denied));
        assert_eq!(
            rows.get(1).map(|r| r.name.as_str()),
            Some("unknown process")
        );
        assert_eq!(rows.get(1).map(|r| r.bar_percent), Some(50));
        assert_eq!(rows.get(2).map(|r| r.name.as_str()), Some("curl"));
        assert_eq!(rows.get(2).map(|r| r.bar_percent), Some(25));
        assert_eq!(rows.get(3).map(|r| r.name.as_str()), Some("a"));
        assert_eq!(rows.get(3).map(|r| r.bar_percent), Some(13));
        assert_eq!(rows.get(4).map(|r| r.name.as_str()), Some("b"));
        assert!(
            rows.iter()
                .all(|r| r.bar_percent >= 1 && r.bar_percent <= 100)
        );
        assert!(rows.iter().all(|r| r.name != "zero"));
        let capped = app_rows(&usage, 2);
        assert_eq!(capped.len(), 2);
        assert_eq!(app_rows(&[], APP_ROW_CAP).len(), 0);
    }

    #[test]
    fn tiles_show_dashes_without_history_or_snapshot() {
        let empty = tiles_vm(None, None);
        assert_eq!(empty.denied_24h, "—");
        assert_eq!(empty.connections, "—");
        assert_eq!(empty.rule_hits, "—");

        let day = DayTotals {
            connections: 1_500,
            denied: 12,
            rule_hits: 34,
        };
        let counts = CountsDto {
            connections: 999,
            allowed: 900,
            denied: 99,
        };
        let tiles = tiles_vm(Some(&day), Some(&counts));
        assert_eq!(tiles.denied_24h, "12");
        assert_eq!(tiles.connections, "999");
        assert_eq!(tiles.rule_hits, "34");
        let day_only = tiles_vm(Some(&day), None);
        assert_eq!(day_only.connections, "1,500");
    }

    #[test]
    fn spans_cover_the_last_few_minutes_and_clamp() -> R {
        let data = hour_data()?;
        assert_eq!(initial_span(0), None);
        assert_eq!(initial_span(4), Some((0, 3)));
        assert_eq!(initial_span(60), Some((50, 59)));
        assert_eq!(clamp_span(&data, 0, 999), Some((0, 59)));
        assert_eq!(clamp_span(&data, 40, 10), Some((10, 40)));
        let (since, until) = span_bounds(&data, 50, 59).ok_or("span bounds")?;
        assert_eq!(since, data.starts_nanos.get(50).copied().unwrap_or(-1));
        assert_eq!(until, data.starts_nanos.get(60).copied().unwrap_or(-1));
        assert_eq!(until - since, 10 * 60 * NANOS);
        Ok(())
    }

    #[test]
    fn close_decisions_only_fire_on_escape_and_after_activation() {
        assert!(key_closes("escape"));
        assert!(key_closes("Escape"));
        assert!(!key_closes("enter"));
        assert!(!deactivation_closes(false, false));
        assert!(!deactivation_closes(false, true));
        assert!(!deactivation_closes(true, true));
        assert!(deactivation_closes(true, false));
    }

    #[test]
    fn version_and_badge_labels() {
        assert_eq!(version_label("0.1.0"), "Informant 0.1.0");
        assert_eq!(denied_badge_label(0), "0");
        assert_eq!(denied_badge_label(15), "15");
        assert_eq!(denied_badge_label(1234), "1,234");
    }
}
