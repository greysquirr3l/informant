//! View-model strings for the Blocklists screen. Pure: the window adapter
//! renders what this produces and never computes labels, counts or relative
//! times itself.

use crate::application::ipc::{BlocklistsDto, SettingsDto};
use crate::domain::blocklist::Refresh;

/// One subscription row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowVm {
    /// Slug used in requests.
    pub name: String,
    /// List URL.
    pub url: String,
    /// Human-readable content kind.
    pub kind_label: &'static str,
    /// Human-readable refresh cadence.
    pub schedule_label: &'static str,
    /// "1,234 entries", "No entries yet".
    pub entries_label: String,
    /// "5 minutes ago", "Never refreshed".
    pub refreshed_label: String,
    /// Whether the subscription is enabled.
    pub enabled: bool,
}

/// One curated suggestion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestionVm {
    /// Display name (also the name sent when adding).
    pub name: String,
    /// One-line description.
    pub description: String,
    /// `https://` list URL.
    pub url: String,
    /// Wire kind string, for the add request.
    pub kind: &'static str,
    /// Human-readable kind.
    pub kind_label: &'static str,
    /// Wire refresh string, for the add request.
    pub refresh: &'static str,
    /// Human-readable cadence.
    pub schedule_label: &'static str,
    /// Topic word.
    pub topic_label: &'static str,
}

/// One option in a suggestion's refresh-cadence select.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CadenceOption {
    /// Wire value sent when adding.
    pub value: &'static str,
    /// Human-readable cadence.
    pub label: &'static str,
    /// Whether this option is the settings default (pre-selected).
    pub selected: bool,
}

/// Everything the Blocklists screen shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BlocklistsVm {
    /// Subscription rows.
    pub rows: Vec<RowVm>,
    /// Bundled suggestions, never enabled automatically.
    pub suggestions: Vec<SuggestionVm>,
    /// "2 of 3 enabled · 1,234 total entries".
    pub summary: String,
    /// Cadence choices offered when adding a suggested list, with the
    /// settings default pre-selected.
    pub cadence_options: Vec<CadenceOption>,
}

/// Human-readable name of a wire kind string.
#[must_use]
pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        "hosts" => "Hosts",
        "domains" => "Domains",
        "ips" => "IP addresses",
        "nets" => "Networks",
        _ => "Unknown",
    }
}

/// Human-readable name of a wire refresh string.
#[must_use]
pub fn schedule_label(refresh: &str) -> &'static str {
    match refresh {
        "hourly" => "Hourly",
        "daily" => "Daily",
        "weekly" => "Weekly",
        _ => "Unknown",
    }
}

/// Human-readable name of a wire topic string.
#[must_use]
pub fn topic_label(topic: &str) -> &'static str {
    match topic {
        "malware" => "Malware",
        "advertising" => "Advertising",
        "fraud" => "Fraud",
        _ => "Other",
    }
}

/// Decimal number with thousands separators: 1234567 -> "1,234,567".
#[must_use]
pub fn count_label(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// "No entries yet", "1 entry", "1,234 entries".
#[must_use]
pub fn entries_label(entry_count: u32) -> String {
    match entry_count {
        0 => "No entries yet".to_owned(),
        1 => "1 entry".to_owned(),
        n => format!("{} entries", count_label(u64::from(n))),
    }
}

/// How long ago the list was last fetched, relative to `now` (unix seconds).
/// A timestamp at or after `now` (clock skew) reads as "Just now".
#[must_use]
pub fn refreshed_label(last_fetched: Option<i64>, now: i64) -> String {
    let Some(last) = last_fetched else {
        return "Never refreshed".to_owned();
    };
    let ago = now.saturating_sub(last);
    if ago <= 0 {
        return "Just now".to_owned();
    }
    if ago < 60 {
        return "Less than a minute ago".to_owned();
    }
    let minutes = ago / 60;
    if minutes < 60 {
        return ago_label(minutes, "minute");
    }
    let hours = minutes / 60;
    if hours < 24 {
        return ago_label(hours, "hour");
    }
    ago_label(hours / 24, "day")
}

fn ago_label(count: i64, unit: &str) -> String {
    if count == 1 {
        format!("1 {unit} ago")
    } else {
        format!("{count} {unit}s ago")
    }
}

/// The cadence new subscriptions start on, read from snapshot settings.
/// Unknown spellings fall back to daily.
#[must_use]
pub fn default_refresh(settings: &SettingsDto) -> &'static str {
    settings
        .blocklist_refresh
        .parse::<Refresh>()
        .unwrap_or(Refresh::Daily)
        .as_str()
}

/// The three cadence choices, with `default` pre-selected.
fn cadence_options(default: Refresh) -> Vec<CadenceOption> {
    [Refresh::Hourly, Refresh::Daily, Refresh::Weekly]
        .into_iter()
        .map(|refresh| CadenceOption {
            value: refresh.as_str(),
            label: schedule_label(refresh.as_str()),
            selected: refresh == default,
        })
        .collect()
}

/// Derive the whole screen's labels from the agent's reply at `now`.
#[must_use]
pub fn build(dto: &BlocklistsDto, default_refresh: &str, now: i64) -> BlocklistsVm {
    let rows: Vec<RowVm> = dto
        .subscriptions
        .iter()
        .map(|sub| RowVm {
            name: sub.name.clone(),
            url: sub.url.clone(),
            kind_label: kind_label(&sub.kind),
            schedule_label: schedule_label(&sub.refresh),
            entries_label: entries_label(sub.entry_count),
            refreshed_label: refreshed_label(sub.last_fetched, now),
            enabled: sub.enabled,
        })
        .collect();
    let suggestions: Vec<SuggestionVm> = dto
        .suggestions
        .iter()
        .map(|suggestion| SuggestionVm {
            name: suggestion.name.clone(),
            description: suggestion.description.clone(),
            url: suggestion.url.clone(),
            kind: wire_static(&suggestion.kind),
            kind_label: kind_label(&suggestion.kind),
            refresh: wire_static(&suggestion.refresh),
            schedule_label: schedule_label(&suggestion.refresh),
            topic_label: topic_label(&suggestion.topic),
        })
        .collect();
    let enabled = dto.subscriptions.iter().filter(|sub| sub.enabled).count();
    let total_entries: u64 = dto
        .subscriptions
        .iter()
        .map(|sub| u64::from(sub.entry_count))
        .sum();
    let summary = format!(
        "{enabled} of {} {}, {} total {}",
        dto.subscriptions.len(),
        plural(dto.subscriptions.len(), "list", "lists"),
        count_label(total_entries),
        plural_u64(total_entries, "entry", "entries"),
    );
    let default = default_refresh.parse::<Refresh>().unwrap_or(Refresh::Daily);
    BlocklistsVm {
        rows,
        suggestions,
        summary,
        cadence_options: cadence_options(default),
    }
}

const fn plural(count: usize, one: &'static str, many: &'static str) -> &'static str {
    if count == 1 { one } else { many }
}

const fn plural_u64(count: u64, one: &'static str, many: &'static str) -> &'static str {
    if count == 1 { one } else { many }
}

fn wire_static(text: &str) -> &'static str {
    match text {
        "hosts" => "hosts",
        "domains" => "domains",
        "ips" => "ips",
        "nets" => "nets",
        "hourly" => "hourly",
        "daily" => "daily",
        "weekly" => "weekly",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::ipc::{BlocklistDto, BlocklistSuggestionDto};

    #[test]
    fn counts_have_grouping_and_plurals() {
        assert_eq!(count_label(0), "0");
        assert_eq!(count_label(999), "999");
        assert_eq!(count_label(1_000), "1,000");
        assert_eq!(count_label(1_234_567), "1,234,567");
        assert_eq!(entries_label(0), "No entries yet");
        assert_eq!(entries_label(1), "1 entry");
        assert_eq!(entries_label(1234), "1,234 entries");
    }

    #[test]
    fn relative_time_table() {
        let now = 100_000;
        assert_eq!(refreshed_label(None, now), "Never refreshed");
        assert_eq!(refreshed_label(Some(now), now), "Just now");
        assert_eq!(refreshed_label(Some(now + 30), now), "Just now");
        assert_eq!(
            refreshed_label(Some(now - 30), now),
            "Less than a minute ago"
        );
        assert_eq!(refreshed_label(Some(now - 60), now), "1 minute ago");
        assert_eq!(refreshed_label(Some(now - 119), now), "1 minute ago");
        assert_eq!(refreshed_label(Some(now - 120), now), "2 minutes ago");
        assert_eq!(refreshed_label(Some(now - 3600), now), "1 hour ago");
        assert_eq!(refreshed_label(Some(now - 7200), now), "2 hours ago");
        assert_eq!(refreshed_label(Some(now - 86_400), now), "1 day ago");
        assert_eq!(
            refreshed_label(Some(now - 2 * 86_400 - 1), now),
            "2 days ago"
        );
    }

    #[test]
    fn build_formats_rows_suggestions_and_summary() {
        let dto = BlocklistsDto {
            subscriptions: vec![
                BlocklistDto {
                    name: "My-List".into(),
                    url: "https://example.com/list.txt".into(),
                    kind: "hosts".into(),
                    refresh: "daily".into(),
                    last_fetched: Some(900),
                    entry_count: 1234,
                    enabled: true,
                },
                BlocklistDto {
                    name: "Off-List".into(),
                    url: "https://example.com/off.txt".into(),
                    kind: "nets".into(),
                    refresh: "weekly".into(),
                    last_fetched: None,
                    entry_count: 0,
                    enabled: false,
                },
            ],
            suggestions: vec![BlocklistSuggestionDto {
                name: "Suggested".into(),
                url: "https://example.com/s.txt".into(),
                kind: "domains".into(),
                refresh: "hourly".into(),
                description: "Example list".into(),
                topic: "advertising".into(),
                enabled_by_default: false,
            }],
        };
        let vm = build(&dto, "weekly", 1000);
        assert_eq!(vm.summary, "1 of 2 lists, 1,234 total entries");
        assert_eq!(vm.cadence_options.len(), 3);
        assert!(
            vm.cadence_options
                .iter()
                .any(|option| option.value == "weekly" && option.selected)
        );
        assert!(
            vm.cadence_options
                .iter()
                .any(|option| option.value == "hourly" && !option.selected)
        );
        let Some(first) = vm.rows.first() else {
            return;
        };
        assert_eq!(first.kind_label, "Hosts");
        assert_eq!(first.schedule_label, "Daily");
        assert_eq!(first.entries_label, "1,234 entries");
        assert_eq!(first.refreshed_label, "1 minute ago");
        assert!(first.enabled);
        let off = vm.rows.get(1);
        assert!(off.is_some_and(|r| r.kind_label == "Networks"
            && !r.enabled
            && r.refreshed_label == "Never refreshed"));
        let suggestion = vm.suggestions.first();
        assert!(suggestion.is_some_and(|s| s.kind == "domains"
            && s.refresh == "hourly"
            && s.topic_label == "Advertising"
            && s.kind_label == "Domains"));

        let settings = SettingsDto {
            blocklist_refresh: "hourly".into(),
            ..SettingsDto::default()
        };
        assert_eq!(default_refresh(&settings), "hourly");
        let unknown = SettingsDto {
            blocklist_refresh: "often".into(),
            ..SettingsDto::default()
        };
        assert_eq!(default_refresh(&unknown), "daily");
    }
}
