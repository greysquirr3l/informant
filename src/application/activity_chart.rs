//! Allowed, denied and silent activity buckets over the connection history.
//!
//! Pure application code: the anchor instant and the local UTC offset arrive
//! as arguments, nothing here reads a clock or touches I/O, and the history is
//! reached only through the narrow history port declared below.

use std::fmt::Write as _;

use crate::application::connections_vm::count_label;
use crate::application::ipc::EventDto;
use crate::application::record_event::StoreError;
use crate::domain::search::{DecidedBy, Query, Term};
use crate::domain::value::Verdict;

/// Length of one second in unix nanoseconds.
const NANOS: i64 = 1_000_000_000;
/// Seconds in one UTC day.
const DAY_SECS: i64 = 86_400;
/// Seconds in one hour.
const HOUR_SECS: i64 = 3_600;
/// Seconds in one minute.
const MINUTE_SECS: i64 = 60;
/// Port number of plain DNS.
const DNS_PORT: u16 = 53;
/// Granularity of Day, Week and Month history samples in seconds.
const SAMPLE_SECS_DAILY: i64 = 900;

/// Time span the chart covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    /// Rolling hour in one-minute buckets.
    Hour,
    /// Rolling day in one-hour buckets.
    Day,
    /// Seven local days in one-day buckets.
    Week,
    /// Thirty local days in one-day buckets.
    Month,
}

impl Range {
    /// Every range in display order.
    #[must_use]
    pub const fn all() -> [Self; 4] {
        [Self::Hour, Self::Day, Self::Week, Self::Month]
    }

    /// Stable attribute value used by the range buttons.
    #[must_use]
    pub const fn attr(self) -> &'static str {
        match self {
            Self::Hour => "hour",
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
        }
    }

    /// Parse a range button attribute.
    #[must_use]
    pub fn from_attr(text: &str) -> Option<Self> {
        match text {
            "hour" => Some(Self::Hour),
            "day" => Some(Self::Day),
            "week" => Some(Self::Week),
            "month" => Some(Self::Month),
            _ => None,
        }
    }

    /// Button label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hour => "Hour",
            Self::Day => "Day",
            Self::Week => "Week",
            Self::Month => "Month",
        }
    }

    /// Number of buckets in one window.
    #[must_use]
    pub const fn bucket_count(self) -> usize {
        match self {
            Self::Hour => 60,
            Self::Day => 24,
            Self::Week => 7,
            Self::Month => 30,
        }
    }

    /// How far the window may drift before the history is read again.
    #[must_use]
    pub const fn reanchor_nanos(self) -> i64 {
        match self {
            Self::Hour => 5 * MINUTE_SECS * NANOS,
            Self::Day => 30 * MINUTE_SECS * NANOS,
            Self::Week => 6 * HOUR_SECS * NANOS,
            Self::Month => 12 * HOUR_SECS * NANOS,
        }
    }

    /// Granularity at which history samples fold into the buckets.
    ///
    /// Hour buckets are whole minutes, so minute samples fold exactly. Day,
    /// Week and Month buckets can shift by a local offset change; 15-minute
    /// samples keep every local day boundary on a sample boundary.
    #[must_use]
    pub const fn sample_step_secs(self) -> i64 {
        match self {
            Self::Hour => MINUTE_SECS,
            Self::Day | Self::Week | Self::Month => SAMPLE_SECS_DAILY,
        }
    }

    /// Whether bucket boundaries follow local days instead of a rolling step.
    const fn is_daily(self) -> bool {
        matches!(self, Self::Week | Self::Month)
    }
}

/// Which chart segment one event belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    /// Allowed without silent mode.
    Allowed,
    /// Denied or rejected without silent mode.
    Denied,
    /// Answered by silent mode, whatever the verdict.
    Silent,
}

/// Classify one event into a chart segment. The segments are disjoint.
#[must_use]
pub const fn category(verdict: Verdict, decided_by: DecidedBy) -> Category {
    if matches!(decided_by, DecidedBy::Silent) {
        return Category::Silent;
    }
    match verdict {
        Verdict::Allow => Category::Allowed,
        Verdict::Deny | Verdict::Reject => Category::Denied,
    }
}

/// Local UTC offset source.
#[derive(Clone, Copy)]
enum Offset<'a> {
    /// One fixed offset for the whole window.
    Fixed(i32),
    /// A zone whose offset in seconds depends on the instant.
    Zone(&'a dyn Fn(i64) -> i32),
}

/// The instant a chart is anchored to, with the local UTC offset at any time.
#[derive(Clone, Copy)]
pub struct ChartNow<'a> {
    /// Anchor instant in unix nanoseconds.
    pub nanos: i64,
    offset: Offset<'a>,
}

impl std::fmt::Debug for ChartNow<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChartNow")
            .field("nanos", &self.nanos)
            .finish_non_exhaustive()
    }
}

impl<'a> ChartNow<'a> {
    /// Anchor at a fixed UTC offset in seconds (the default UTC offset).
    #[must_use]
    pub const fn fixed(nanos: i64, offset_secs: i32) -> Self {
        Self {
            nanos,
            offset: Offset::Fixed(offset_secs),
        }
    }

    /// Anchor at a zone whose UTC offset in seconds depends on the instant.
    #[must_use]
    pub fn zone(nanos: i64, offset: &'a dyn Fn(i64) -> i32) -> Self {
        Self {
            nanos,
            offset: Offset::Zone(offset),
        }
    }

    /// UTC offset in seconds at an instant.
    fn offset_at(&self, secs: i64) -> i32 {
        match &self.offset {
            Offset::Fixed(value) => *value,
            Offset::Zone(zone) => zone(secs),
        }
    }

    /// Local day number since 1970-01-01 for an instant.
    fn local_day(&self, secs: i64) -> i64 {
        secs.saturating_add(i64::from(self.offset_at(secs)))
            .div_euclid(DAY_SECS)
    }
}

/// Bucket boundaries for one chart window, in unix nanoseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    /// First instant counted.
    pub since_nanos: i64,
    /// End of counted events (the anchor instant plus one nanosecond, capped
    /// at the aligned window end).
    pub until_nanos: i64,
    /// Bucket start instants; length is the bucket count plus one.
    pub starts_nanos: Vec<i64>,
}

/// First unix second whose local day is at least day: the local midnight
/// starting that day, found by binary search so offset changes are honoured.
fn local_day_start(day: i64, now: &ChartNow<'_>) -> i64 {
    let target = day.saturating_mul(DAY_SECS);
    let base = target.saturating_sub(i64::from(now.offset_at(target)));
    let mut lo = base.saturating_sub(2 * DAY_SECS);
    let mut hi = base.saturating_add(2 * DAY_SECS);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if now.local_day(mid) >= day {
            hi = mid;
        } else {
            lo = mid.saturating_add(1);
        }
    }
    lo
}

/// The bucket boundaries of one range anchored at now.
#[must_use]
pub fn window(range: Range, now: &ChartNow<'_>) -> Window {
    let count = range.bucket_count();
    let slots = i64::try_from(count).unwrap_or(1);
    let now_secs = now.nanos.div_euclid(NANOS);
    let mut starts_nanos = Vec::with_capacity(count + 1);
    if range.is_daily() {
        let today = now.local_day(now_secs);
        let first = today.saturating_sub(slots.saturating_sub(1));
        for step in 0..=count {
            let day = first.saturating_add(i64::try_from(step).unwrap_or(0));
            starts_nanos.push(local_day_start(day, now).saturating_mul(NANOS));
        }
    } else {
        let step_secs = match range {
            Range::Hour => MINUTE_SECS,
            _ => HOUR_SECS,
        };
        let end_secs = now_secs
            .div_euclid(step_secs)
            .saturating_add(1)
            .saturating_mul(step_secs);
        let start_secs = end_secs.saturating_sub(slots.saturating_mul(step_secs));
        for index in 0..=count {
            let offset = i64::try_from(index).unwrap_or(0).saturating_mul(step_secs);
            starts_nanos.push(start_secs.saturating_add(offset).saturating_mul(NANOS));
        }
    }
    let since_nanos = starts_nanos.first().copied().unwrap_or(0);
    let aligned_end = starts_nanos.last().copied().unwrap_or(now.nanos);
    let until_nanos = now.nanos.saturating_add(1).min(aligned_end);
    Window {
        since_nanos,
        until_nanos,
        starts_nanos,
    }
}

/// One timestamped count sample of activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChartEvent {
    /// Sample instant in unix nanoseconds.
    pub at_nanos: i64,
    /// Allowed connections.
    pub allowed: u64,
    /// Denied or rejected connections that were not silent.
    pub denied: u64,
    /// Silent-mode connections.
    pub silent: u64,
}

/// One bucket of the chart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bucket {
    /// Allowed connections in the bucket.
    pub allowed: u64,
    /// Denied or rejected connections in the bucket.
    pub denied: u64,
    /// Silent-mode connections in the bucket.
    pub silent: u64,
    /// Bucket start label (time, hour or date).
    pub label: String,
    /// Hover text with the bucket counts.
    pub tip: String,
}

impl Bucket {
    /// Total connections in the bucket.
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.allowed
            .saturating_add(self.denied)
            .saturating_add(self.silent)
    }
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn plural(count: u64, singular: &'static str, plural: &'static str) -> String {
    format!(
        "{} {}",
        count_label(count),
        if count == 1 { singular } else { plural }
    )
}

fn bucket_tip(label: &str, allowed: u64, denied: u64, silent: u64) -> String {
    let total = allowed.saturating_add(denied).saturating_add(silent);
    let mut tip = format!(
        "{label} · {} · {allowed} allowed · {denied} denied",
        plural(total, "connection", "connections")
    );
    if silent > 0 {
        let _ = write!(tip, " · {silent} silent");
    }
    tip
}

/// Civil (year, month, day) for a day number since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe
        .saturating_sub(doe / 1_460)
        .saturating_add(doe / 36_524)
        .saturating_sub(doe / 146_096))
        / 365;
    let year0 = yoe.saturating_add(era.saturating_mul(400));
    let doy = doe.saturating_sub(365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year0 + 1 } else { year0 };
    (
        year,
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

fn hh_mm(secs: i64, offset: i32) -> String {
    let local = secs.saturating_add(i64::from(offset)).rem_euclid(DAY_SECS);
    let hours = local / HOUR_SECS;
    let minutes = local.rem_euclid(HOUR_SECS) / MINUTE_SECS;
    format!("{hours:02}:{minutes:02}")
}

fn bucket_label(range: Range, start_nanos: i64, now: &ChartNow<'_>) -> String {
    let secs = start_nanos.div_euclid(NANOS);
    let offset = now.offset_at(secs);
    match range {
        Range::Hour => hh_mm(secs, offset),
        Range::Day => {
            let local = secs.saturating_add(i64::from(offset)).rem_euclid(DAY_SECS);
            let hours = local / HOUR_SECS;
            format!("{hours:02}:00")
        }
        Range::Week => {
            let day = secs.saturating_add(i64::from(offset)).div_euclid(DAY_SECS);
            let weekday = usize::try_from(day.saturating_add(4).rem_euclid(7)).unwrap_or(0);
            let (_, _, dom) = civil_from_days(day);
            let name = WEEKDAYS.get(weekday).copied().unwrap_or("");
            format!("{name} {dom}")
        }
        Range::Month => {
            let day = secs.saturating_add(i64::from(offset)).div_euclid(DAY_SECS);
            let (_, month, dom) = civil_from_days(day);
            let name = usize::try_from(month.saturating_sub(1))
                .ok()
                .and_then(|index| MONTHS.get(index))
                .copied()
                .unwrap_or("");
            format!("{name} {dom}")
        }
    }
}

/// Bucketed activity for one range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bucketed {
    /// Window boundaries and bucket starts.
    pub window: Window,
    /// One bucket per slot, always the range's bucket count entries.
    pub buckets: Vec<Bucket>,
    /// Largest bucket total; zero when every bucket is empty.
    pub max_total: u64,
}

/// Fold timestamped count samples into the buckets of a range.
///
/// Samples outside the window and in the future are ignored; an empty sample
/// list still yields one empty bucket per slot.
#[must_use]
pub fn buckets(samples: &[ChartEvent], range: Range, now: &ChartNow<'_>) -> Bucketed {
    let count = range.bucket_count();
    let win = window(range, now);
    let mut allowed = vec![0_u64; count];
    let mut denied = vec![0_u64; count];
    let mut silent = vec![0_u64; count];
    let last = count.saturating_sub(1);
    for sample in samples {
        let at = sample.at_nanos;
        if at < win.since_nanos || at > now.nanos {
            continue;
        }
        let slot = win
            .starts_nanos
            .partition_point(|start| *start <= at)
            .saturating_sub(1)
            .min(last);
        if let Some(cell) = allowed.get_mut(slot) {
            *cell = cell.saturating_add(sample.allowed);
        }
        if let Some(cell) = denied.get_mut(slot) {
            *cell = cell.saturating_add(sample.denied);
        }
        if let Some(cell) = silent.get_mut(slot) {
            *cell = cell.saturating_add(sample.silent);
        }
    }
    let mut out = Vec::with_capacity(count);
    let mut max_total = 0_u64;
    for index in 0..count {
        let start = win.starts_nanos.get(index).copied().unwrap_or(0);
        let label = bucket_label(range, start, now);
        let allowed_count = allowed.get(index).copied().unwrap_or(0);
        let denied_count = denied.get(index).copied().unwrap_or(0);
        let silent_count = silent.get(index).copied().unwrap_or(0);
        let tip = bucket_tip(&label, allowed_count, denied_count, silent_count);
        let total = allowed_count
            .saturating_add(denied_count)
            .saturating_add(silent_count);
        if total > max_total {
            max_total = total;
        }
        out.push(Bucket {
            allowed: allowed_count,
            denied: denied_count,
            silent: silent_count,
            label,
            tip,
        });
    }
    Bucketed {
        window: win,
        buckets: out,
        max_total,
    }
}

/// Totals over the chart window shown in the stat tiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WindowTotals {
    /// Every connection in the window.
    pub connections: u64,
    /// Connections denied or rejected, including silent denials.
    pub denied: u64,
    /// Connections to port 53 (DNS responses).
    pub dns: u64,
    /// Connections that matched or created a rule.
    pub rule_hits: u64,
}

/// Colour tone of a stat tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatTone {
    /// Default surface.
    Neutral,
    /// Red denied surface.
    Deny,
}

impl StatTone {
    /// CSS class suffix, empty for the neutral tone.
    #[must_use]
    pub const fn class(self) -> &'static str {
        match self {
            Self::Neutral => "",
            Self::Deny => " deny",
        }
    }
}

/// One stat tile above the chart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatVm {
    /// Stable key used by data attributes and the live text patch.
    pub key: &'static str,
    /// Tile label.
    pub label: &'static str,
    /// Raw value.
    pub value: u64,
    /// Formatted value with thousands separators.
    pub value_label: String,
    /// Colour tone.
    pub tone: StatTone,
}

fn stat_tile(key: &'static str, label: &'static str, value: u64, tone: StatTone) -> StatVm {
    StatVm {
        key,
        label,
        value,
        value_label: count_label(value),
        tone,
    }
}

/// The four stat tiles in display order.
#[must_use]
pub fn stat_tiles(totals: &WindowTotals) -> [StatVm; 4] {
    [
        stat_tile(
            "connections",
            "Connections",
            totals.connections,
            StatTone::Neutral,
        ),
        stat_tile("denied", "Denied", totals.denied, StatTone::Deny),
        stat_tile("dns", "DNS responses", totals.dns, StatTone::Neutral),
        stat_tile(
            "rule-hits",
            "Rule hits",
            totals.rule_hits,
            StatTone::Neutral,
        ),
    ]
}

/// Placeholder tiles shown before the history has been read.
#[must_use]
pub fn placeholder_stats() -> [StatVm; 4] {
    stat_tiles(&WindowTotals::default()).map(|mut tile| {
        "—".clone_into(&mut tile.value_label);
        tile
    })
}

/// Values of the four stat tiles in display order.
#[must_use]
pub fn stat_values(stats: &[StatVm; 4]) -> [u64; 4] {
    stats.each_ref().map(|stat| stat.value)
}

/// Which tiles changed between two value snapshots.
#[must_use]
pub fn changed_stats(previous: &[u64; 4], next: &[u64; 4]) -> [bool; 4] {
    core::array::from_fn(|index| previous.get(index) != next.get(index))
}

/// One label under the chart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AxisTickVm {
    /// Bucket index the tick names.
    pub index: usize,
    /// Pre-formatted label.
    pub label: String,
}

const fn axis_stride(range: Range) -> usize {
    match range {
        Range::Hour => 10,
        Range::Day => 6,
        Range::Week => 1,
        Range::Month => 5,
    }
}

fn axis_ticks(range: Range, buckets: &[Bucket]) -> Vec<AxisTickVm> {
    let stride = axis_stride(range).max(1);
    buckets
        .iter()
        .enumerate()
        .filter(|(index, _)| index.is_multiple_of(stride))
        .map(|(index, bucket)| AxisTickVm {
            index,
            label: bucket.label.clone(),
        })
        .collect()
}

/// A selected bucket span and the search tokens that focus it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionVm {
    /// First selected bucket index.
    pub first: usize,
    /// Last selected bucket index.
    pub last: usize,
    /// First and last bucket labels joined with a dash.
    pub span_label: String,
    /// Counts over the selected buckets.
    pub summary: String,
    /// Full caption shown above the chart.
    pub label: String,
    /// Since token text, when the span starts before the anchor.
    pub since_token: Option<String>,
    /// Until token text, when the span ends before the anchor.
    pub until_token: Option<String>,
}

const fn ceil_div(value: i64, unit: i64) -> i64 {
    value.saturating_add(unit - 1).div_euclid(unit)
}

fn age_since(age_secs: i64) -> Option<String> {
    if age_secs <= 0 {
        return None;
    }
    let spec = if age_secs >= DAY_SECS {
        format!("{}d", ceil_div(age_secs, DAY_SECS))
    } else if age_secs >= HOUR_SECS {
        format!("{}h", ceil_div(age_secs, HOUR_SECS))
    } else if age_secs >= MINUTE_SECS {
        format!("{}m", ceil_div(age_secs, MINUTE_SECS))
    } else {
        "1m".to_owned()
    };
    Some(format!("since:{spec}"))
}

fn age_until(age_secs: i64) -> Option<String> {
    if age_secs <= 0 {
        return None;
    }
    let spec = if age_secs >= DAY_SECS {
        let days = age_secs / DAY_SECS;
        (days > 0).then(|| format!("{days}d"))?
    } else if age_secs >= HOUR_SECS {
        let hours = age_secs / HOUR_SECS;
        (hours > 0).then(|| format!("{hours}h"))?
    } else {
        let minutes = age_secs / MINUTE_SECS;
        (minutes > 0).then(|| format!("{minutes}m"))?
    };
    Some(format!("until:{spec}"))
}

/// Loaded chart data for one range and anchor instant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityData {
    /// Range the buckets cover.
    pub range: Range,
    /// Anchor instant the window was built at, in unix nanoseconds.
    pub now_nanos: i64,
    /// First instant counted.
    pub since_nanos: i64,
    /// End of counted events.
    pub until_nanos: i64,
    /// Bucket start instants; length is the bucket count plus one.
    pub starts_nanos: Vec<i64>,
    /// One bucket per slot.
    pub buckets: Vec<Bucket>,
    /// Largest bucket total; zero when every bucket is empty.
    pub max_total: u64,
    /// Labels drawn under the plot.
    pub axis: Vec<AxisTickVm>,
    /// Window totals for the stat tiles.
    pub totals: WindowTotals,
    /// Stat tiles in display order.
    pub stats: [StatVm; 4],
}

impl ActivityData {
    /// Build the selection view model for two bucket indices, clamped and ordered.
    #[must_use]
    pub fn selection_vm(&self, first: usize, last: usize) -> Option<SelectionVm> {
        let count = self.buckets.len();
        if count == 0 {
            return None;
        }
        let max = count - 1;
        let lo = first.min(last).min(max);
        let hi = first.max(last).min(max);
        let first_bucket = self.buckets.get(lo)?;
        let last_bucket = self.buckets.get(hi)?;
        let span_label = if lo == hi {
            first_bucket.label.clone()
        } else {
            format!("{} – {}", first_bucket.label, last_bucket.label)
        };
        let mut allowed = 0_u64;
        let mut denied = 0_u64;
        let mut silent = 0_u64;
        for bucket in self.buckets.get(lo..=hi)? {
            allowed = allowed.saturating_add(bucket.allowed);
            denied = denied.saturating_add(bucket.denied);
            silent = silent.saturating_add(bucket.silent);
        }
        let total = allowed.saturating_add(denied).saturating_add(silent);
        let mut summary = format!(
            "{} · {allowed} allowed · {denied} denied",
            plural(total, "connection", "connections")
        );
        if silent > 0 {
            let _ = write!(summary, " · {silent} silent");
        }
        let label = format!("{span_label} · {summary}");
        let now_secs = self.now_nanos.div_euclid(NANOS);
        let start_secs = self
            .starts_nanos
            .get(lo)
            .copied()
            .unwrap_or(0)
            .div_euclid(NANOS);
        let end_secs = self
            .starts_nanos
            .get(hi + 1)
            .copied()
            .unwrap_or(self.now_nanos)
            .div_euclid(NANOS);
        let since_token = age_since(now_secs.saturating_sub(start_secs));
        let until_token = age_until(now_secs.saturating_sub(end_secs));
        Some(SelectionVm {
            first: lo,
            last: hi,
            span_label,
            summary,
            label,
            since_token,
            until_token,
        })
    }

    /// Fold live events into the buckets without reading history again.
    ///
    /// Returns true when at least one event landed inside the window. Events
    /// older than the window are ignored, events after the anchor instant are
    /// ignored, and events past the aligned window end land in the last
    /// bucket because the clock moved on since the window was built.
    pub fn ingest_live(&mut self, events: &[LiveEvent], now_nanos: i64) -> bool {
        let count = self.buckets.len();
        if count == 0 {
            return false;
        }
        let last = count - 1;
        let window_end = self.starts_nanos.last().copied().unwrap_or(i64::MAX);
        let mut changed = false;
        for event in events {
            if event.at_nanos < self.since_nanos || event.at_nanos > now_nanos {
                continue;
            }
            let slot = if event.at_nanos >= window_end {
                last
            } else {
                self.starts_nanos
                    .partition_point(|start| *start <= event.at_nanos)
                    .saturating_sub(1)
                    .min(last)
            };
            let Some(bucket) = self.buckets.get_mut(slot) else {
                continue;
            };
            match category(event.verdict, event.decided_by) {
                Category::Allowed => bucket.allowed = bucket.allowed.saturating_add(1),
                Category::Denied => bucket.denied = bucket.denied.saturating_add(1),
                Category::Silent => bucket.silent = bucket.silent.saturating_add(1),
            }
            bucket.tip = bucket_tip(&bucket.label, bucket.allowed, bucket.denied, bucket.silent);
            let total = bucket.total();
            if total > self.max_total {
                self.max_total = total;
            }
            self.totals.connections = self.totals.connections.saturating_add(1);
            if matches!(event.verdict, Verdict::Deny | Verdict::Reject) {
                self.totals.denied = self.totals.denied.saturating_add(1);
            }
            if event.port == DNS_PORT {
                self.totals.dns = self.totals.dns.saturating_add(1);
            }
            if event.has_rule {
                self.totals.rule_hits = self.totals.rule_hits.saturating_add(1);
            }
            changed = true;
        }
        if changed {
            self.stats = stat_tiles(&self.totals);
        }
        changed
    }
}

/// One parsed live event, ready to fold into the buckets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveEvent {
    /// Event instant in unix nanoseconds.
    pub at_nanos: i64,
    /// Verdict on the connection.
    pub verdict: Verdict,
    /// Who produced the verdict.
    pub decided_by: DecidedBy,
    /// Destination port.
    pub port: u16,
    /// Whether a rule matched or was created.
    pub has_rule: bool,
}

/// Parse live event wire DTOs into chart live events, skipping malformed ones.
#[must_use]
pub fn live_events(dtos: &[EventDto]) -> Vec<LiveEvent> {
    let mut out = Vec::with_capacity(dtos.len());
    for dto in dtos {
        let Ok(verdict) = dto.verdict.parse::<Verdict>() else {
            continue;
        };
        let has_rule = dto.rule.as_deref().is_some_and(|name| !name.is_empty());
        let decided_by = if has_rule {
            DecidedBy::Rule
        } else {
            DecidedBy::Default
        };
        out.push(LiveEvent {
            at_nanos: dto.time_nanos,
            verdict,
            decided_by,
            port: dto.port,
            has_rule,
        });
    }
    out
}

/// Drop any since or until tokens from a query, keeping every other filter.
#[must_use]
pub fn without_span(query: &Query) -> Query {
    let tokens = query
        .tokens
        .iter()
        .filter(|token| !matches!(token.term, Term::Since(_) | Term::Until(_)))
        .cloned()
        .collect();
    Query { tokens }
}

/// Replace the search span with the selected buckets.
///
/// Existing since and until tokens are removed first, so applying the same
/// selection twice leaves the query unchanged.
#[must_use]
pub fn with_span(query: &Query, selection: Option<&SelectionVm>) -> Query {
    let mut next = without_span(query);
    if let Some(selection) = selection {
        let mut text = String::new();
        if let Some(since) = &selection.since_token {
            text.push_str(since);
        }
        if let Some(until) = &selection.until_token {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(until);
        }
        if !text.is_empty() {
            next.tokens.extend(Query::parse(&text).tokens);
        }
    }
    next
}

/// Whether the query still carries exactly the selection's span tokens.
#[must_use]
pub fn query_has_span(query: &Query, selection: &SelectionVm) -> bool {
    let expected = with_span(&Query::default(), Some(selection));
    let mut actual = query
        .tokens
        .iter()
        .filter(|token| matches!(token.term, Term::Since(_) | Term::Until(_)));
    let mut wanted = expected.tokens.iter();
    loop {
        match (actual.next(), wanted.next()) {
            (None, None) => return true,
            (Some(found), Some(expect)) if found == expect => {}
            _ => return false,
        }
    }
}

/// History the chart reads: timestamped counts and window totals.
pub trait ActivityHistory {
    /// Aggregate counts into samples of at most the given step starting at
    /// the window start, for events at or after it and before the window end.
    ///
    /// # Errors
    ///
    /// Returns the store's error when the history cannot be read.
    fn samples(
        &self,
        since_nanos: i64,
        until_nanos: i64,
        step_nanos: i64,
    ) -> Result<Vec<ChartEvent>, StoreError>;

    /// Totals over the whole window for the stat tiles.
    ///
    /// # Errors
    ///
    /// Returns the store's error when the history cannot be read.
    fn totals(&self, since_nanos: i64, until_nanos: i64) -> Result<WindowTotals, StoreError>;
}

/// Loads the chart for one range and anchor instant.
#[derive(Debug)]
pub struct ActivityChart<H: ActivityHistory> {
    history: H,
}

impl<H: ActivityHistory> ActivityChart<H> {
    /// Wrap a history source.
    pub const fn new(history: H) -> Self {
        Self { history }
    }

    /// Read the window, bucket it and build the view data.
    ///
    /// # Errors
    ///
    /// Returns the history port's error when the window cannot be read.
    pub fn load(&self, range: Range, now: &ChartNow<'_>) -> Result<ActivityData, StoreError> {
        let win = window(range, now);
        let step_nanos = range.sample_step_secs().saturating_mul(NANOS);
        let samples = self
            .history
            .samples(win.since_nanos, win.until_nanos, step_nanos)?;
        let bucketed = buckets(&samples, range, now);
        let totals = self
            .history
            .totals(bucketed.window.since_nanos, bucketed.window.until_nanos)?;
        let axis = axis_ticks(range, &bucketed.buckets);
        let stats = stat_tiles(&totals);
        Ok(ActivityData {
            range,
            now_nanos: now.nanos,
            since_nanos: bucketed.window.since_nanos,
            until_nanos: bucketed.window.until_nanos,
            starts_nanos: bucketed.window.starts_nanos,
            buckets: bucketed.buckets,
            max_total: bucketed.max_total,
            axis,
            totals,
            stats,
        })
    }
}

/// What the chart area shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivityVm {
    /// History has not been read yet.
    Loading,
    /// History could not be read; the text says why.
    Unavailable(String),
    /// Chart data was loaded.
    Ready(Box<ActivityData>),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::connection::EventRow;
    use crate::domain::search::{RowFacts, matches};
    use crate::domain::value::{Port, Protocol};

    type R = Result<(), Box<dyn std::error::Error>>;

    /// 2026-03-08 12:00:00 UTC.
    const NOON: i64 = 1_772_971_200;
    /// 2026-03-09 04:00:00 UTC (2026-03-09 00:00 EDT).
    const SPRING_MONDAY: i64 = 1_773_028_800;
    /// 2026-03-08 05:00:00 UTC (2026-03-08 00:00 EST).
    const SPRING_SUNDAY: i64 = 1_772_946_000;
    /// 2026-03-08 07:00:00 UTC (spring-forward transition).
    const SPRING_SHIFT: i64 = 1_772_953_200;
    /// 2026-11-01 04:00:00 UTC (2026-11-01 00:00 EDT).
    const FALL_SUNDAY: i64 = 1_793_505_600;
    /// 2026-11-01 06:00:00 UTC (fall-back transition).
    const FALL_SHIFT: i64 = 1_793_512_800;
    /// 2026-11-02 05:00:00 UTC (2026-11-02 00:00 EST).
    const FALL_MONDAY: i64 = 1_793_595_600;

    /// US Eastern offset for 2026: -4h during daylight time, -5h otherwise.
    fn eastern(secs: i64) -> i32 {
        if (SPRING_SHIFT..FALL_SHIFT).contains(&secs) {
            -4 * 3_600
        } else {
            -5 * 3_600
        }
    }

    fn sample(at_secs: i64, allowed: u64, denied: u64, silent: u64) -> ChartEvent {
        ChartEvent {
            at_nanos: at_secs.saturating_mul(NANOS),
            allowed,
            denied,
            silent,
        }
    }

    fn fixed(secs: i64) -> ChartNow<'static> {
        ChartNow::fixed(secs.saturating_mul(NANOS), 0)
    }

    fn data(range: Range, now: &ChartNow<'_>) -> ActivityData {
        let totals = WindowTotals {
            connections: 7,
            denied: 2,
            dns: 1,
            rule_hits: 3,
        };
        let bucketed = buckets(&[], range, now);
        let axis = axis_ticks(range, &bucketed.buckets);
        let stats = stat_tiles(&totals);
        ActivityData {
            range,
            now_nanos: now.nanos,
            since_nanos: bucketed.window.since_nanos,
            until_nanos: bucketed.window.until_nanos,
            starts_nanos: bucketed.window.starts_nanos,
            buckets: bucketed.buckets,
            max_total: bucketed.max_total,
            axis,
            totals,
            stats,
        }
    }

    #[test]
    fn range_attrs_and_counts_round_trip() {
        assert_eq!(Range::all().len(), 4);
        for range in Range::all() {
            assert_eq!(Range::from_attr(range.attr()), Some(range));
            assert_ne!(range.label(), "");
            assert!(range.reanchor_nanos() > 0);
            assert!(range.sample_step_secs() > 0);
        }
        assert!(Range::from_attr("year").is_none());
        assert_eq!(Range::Week.bucket_count(), 7);
        assert_eq!(Range::Month.bucket_count(), 30);
    }

    #[test]
    fn empty_samples_yield_one_empty_bucket_per_slot() {
        let now = fixed(NOON);
        for range in Range::all() {
            let folded = buckets(&[], range, &now);
            assert_eq!(folded.buckets.len(), range.bucket_count());
            assert_eq!(folded.window.starts_nanos.len(), range.bucket_count() + 1);
            assert_eq!(folded.max_total, 0);
            for bucket in &folded.buckets {
                assert_eq!(bucket.total(), 0);
                assert_ne!(bucket.label, "");
                assert!(bucket.tip.contains("0 connections"));
            }
        }
    }

    #[test]
    fn category_segments_are_disjoint() {
        assert_eq!(category(Verdict::Allow, DecidedBy::Rule), Category::Allowed);
        assert_eq!(category(Verdict::Allow, DecidedBy::User), Category::Allowed);
        assert_eq!(
            category(Verdict::Allow, DecidedBy::Default),
            Category::Allowed
        );
        assert_eq!(category(Verdict::Deny, DecidedBy::Rule), Category::Denied);
        assert_eq!(category(Verdict::Reject, DecidedBy::User), Category::Denied);
        assert_eq!(
            category(Verdict::Allow, DecidedBy::Silent),
            Category::Silent
        );
        assert_eq!(category(Verdict::Deny, DecidedBy::Silent), Category::Silent);
        assert_eq!(
            category(Verdict::Reject, DecidedBy::Silent),
            Category::Silent
        );
    }

    #[test]
    fn hour_buckets_fold_samples_and_ignore_outside_events() -> R {
        let now = fixed(NOON);
        let samples = vec![
            sample(NOON - 4_000, 9, 0, 0),
            sample(NOON - 3_540, 1, 2, 3),
            sample(NOON - 3_541, 5, 5, 5),
            sample(NOON, 4, 0, 0),
            sample(NOON + 1, 8, 8, 8),
            sample(NOON - 10_000, 7, 7, 7),
        ];
        let folded = buckets(&samples, Range::Hour, &now);
        assert_eq!(folded.window.since_nanos, (NOON - 3_540) * NANOS);
        assert_eq!(folded.max_total, 6);
        let first = folded.buckets.first().ok_or("first bucket")?;
        assert_eq!(first.label, "11:01");
        assert_eq!((first.allowed, first.denied, first.silent), (1, 2, 3));
        let last = folded.buckets.last().ok_or("last bucket")?;
        assert_eq!(last.label, "12:00");
        assert_eq!((last.allowed, last.denied, last.silent), (4, 0, 0));
        let sum: u64 = folded.buckets.iter().map(Bucket::total).sum();
        assert_eq!(sum, 6 + 4);
        Ok(())
    }

    #[test]
    fn day_buckets_are_hourly_and_aligned_to_the_clock() -> R {
        let now = fixed(NOON);
        let samples = vec![sample(NOON, 2, 0, 0), sample(NOON - HOUR_SECS, 1, 0, 0)];
        let folded = buckets(&samples, Range::Day, &now);
        assert_eq!(folded.buckets.len(), 24);
        let first = folded.buckets.first().ok_or("first bucket")?;
        assert_eq!(first.label, "13:00");
        let last = folded.buckets.last().ok_or("last bucket")?;
        assert_eq!(last.label, "12:00");
        assert_eq!(last.allowed, 2);
        let previous = folded.buckets.get(22).ok_or("previous bucket")?;
        assert_eq!(previous.label, "11:00");
        assert_eq!(previous.allowed, 1);
        Ok(())
    }

    #[test]
    fn week_buckets_span_a_spring_forward_day() -> R {
        let now = ChartNow::zone(SPRING_MONDAY * NANOS, &eastern);
        let starts: Vec<i64> = buckets(&[], Range::Week, &now)
            .window
            .starts_nanos
            .iter()
            .map(|value| value.div_euclid(NANOS))
            .collect();
        assert_eq!(starts.len(), 8);
        assert_eq!(starts.first().copied(), Some(1_772_514_000));
        assert_eq!(starts.get(5).copied(), Some(SPRING_SUNDAY));
        assert_eq!(starts.get(6).copied(), Some(SPRING_MONDAY));
        assert_eq!(
            starts.get(6).copied().unwrap_or(0) - starts.get(5).copied().unwrap_or(0),
            23 * HOUR_SECS
        );
        let samples = vec![
            sample(SPRING_SUNDAY - 1, 0, 1, 0),
            sample(SPRING_SUNDAY, 1, 0, 0),
            sample(SPRING_SHIFT + 60, 1, 0, 0),
            sample(SPRING_MONDAY - 1, 1, 0, 0),
            sample(SPRING_MONDAY, 4, 0, 0),
        ];
        let folded = buckets(&samples, Range::Week, &now);
        assert_eq!(folded.buckets.len(), 7);
        let labels: Vec<&str> = folded.buckets.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(labels.first().copied(), Some("Tue 3"));
        assert_eq!(labels.get(4).copied(), Some("Sat 7"));
        assert_eq!(labels.get(5).copied(), Some("Sun 8"));
        assert_eq!(labels.get(6).copied(), Some("Mon 9"));
        let saturday = folded.buckets.get(4).ok_or("saturday bucket")?;
        assert_eq!(saturday.denied, 1);
        let sunday = folded.buckets.get(5).ok_or("sunday bucket")?;
        assert_eq!(sunday.allowed, 3);
        let monday = folded.buckets.get(6).ok_or("monday bucket")?;
        assert_eq!(monday.allowed, 4);
        Ok(())
    }

    #[test]
    fn week_buckets_span_a_fall_back_day() -> R {
        let now = ChartNow::zone(FALL_MONDAY * NANOS, &eastern);
        let starts: Vec<i64> = buckets(&[], Range::Week, &now)
            .window
            .starts_nanos
            .iter()
            .map(|value| value.div_euclid(NANOS))
            .collect();
        assert_eq!(starts.get(5).copied(), Some(FALL_SUNDAY));
        assert_eq!(starts.get(6).copied(), Some(FALL_MONDAY));
        assert_eq!(
            starts.get(6).copied().unwrap_or(0) - starts.get(5).copied().unwrap_or(0),
            25 * HOUR_SECS
        );
        let samples = vec![
            sample(FALL_SUNDAY + 1_800, 1, 0, 0),
            sample(FALL_SHIFT + 1_800, 1, 0, 0),
            sample(FALL_MONDAY - 1, 0, 0, 1),
        ];
        let folded = buckets(&samples, Range::Week, &now);
        let labels: Vec<&str> = folded.buckets.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(labels.first().copied(), Some("Tue 27"));
        assert_eq!(labels.get(5).copied(), Some("Sun 1"));
        assert_eq!(labels.get(6).copied(), Some("Mon 2"));
        let sunday = folded.buckets.get(5).ok_or("sunday bucket")?;
        assert_eq!(sunday.allowed, 2);
        assert_eq!(sunday.silent, 1);
        let monday = folded.buckets.get(6).ok_or("monday bucket")?;
        assert_eq!(monday.total(), 0);
        Ok(())
    }

    #[test]
    fn month_buckets_cover_thirty_local_days() -> R {
        let now = fixed(NOON);
        let folded = buckets(&[], Range::Month, &now);
        assert_eq!(folded.buckets.len(), 30);
        let labels: Vec<&str> = folded.buckets.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(labels.first().copied(), Some("Feb 7"));
        assert_eq!(labels.last().copied(), Some("Mar 8"));
        let first_start = folded
            .window
            .starts_nanos
            .first()
            .copied()
            .ok_or("first start")?
            .div_euclid(NANOS);
        let noon_secs = NOON.rem_euclid(DAY_SECS);
        assert_eq!(first_start, NOON - noon_secs - 29 * DAY_SECS);
        let ticks = axis_ticks(Range::Month, &folded.buckets);
        let tick_labels: Vec<&str> = ticks.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(
            tick_labels,
            ["Feb 7", "Feb 12", "Feb 17", "Feb 22", "Feb 27", "Mar 4"]
        );
        Ok(())
    }

    #[test]
    fn span_selection_replaces_tokens_and_is_idempotent() -> R {
        let now = fixed(NOON);
        let chart = data(Range::Hour, &now);
        let selection = chart.selection_vm(20, 10).ok_or("selection")?;
        assert_eq!((selection.first, selection.last), (10, 20));
        assert_eq!(selection.span_label, "11:11 – 11:21");
        assert_eq!(selection.since_token.as_deref(), Some("since:49m"));
        assert_eq!(selection.until_token.as_deref(), Some("until:38m"));
        assert!(selection.label.contains("connection"));
        let base = Query::parse("port:443 denied");
        let once = with_span(&base, Some(&selection));
        let twice = with_span(&once, Some(&selection));
        assert_eq!(once, twice);
        let text = once.to_string();
        assert_eq!(text.matches("since:").count(), 1, "{text}");
        assert_eq!(text.matches("until:").count(), 1, "{text}");
        assert!(text.contains("port:443"));
        assert!(text.contains("denied"));
        let other = chart.selection_vm(0, 0).ok_or("first bucket")?;
        assert_eq!(other.since_token.as_deref(), Some("since:59m"));
        assert_eq!(other.until_token.as_deref(), Some("until:58m"));
        let replaced = with_span(&once, Some(&other));
        let replaced_text = replaced.to_string();
        assert_eq!(
            replaced_text.matches("since:").count(),
            1,
            "{replaced_text}"
        );
        assert!(replaced_text.contains("since:59m"), "{replaced_text}");
        assert!(!replaced_text.contains("since:49m"), "{replaced_text}");
        assert_eq!(with_span(&replaced, None), base);
        assert!(query_has_span(&once, &selection));
        assert!(!query_has_span(&replaced, &selection));
        assert!(!query_has_span(&base, &selection));
        Ok(())
    }

    #[test]
    fn span_tokens_filter_rows_through_domain_search() -> R {
        let now = fixed(NOON);
        let chart = data(Range::Hour, &now);
        let selection = chart.selection_vm(10, 20).ok_or("selection")?;
        let query = with_span(&Query::parse(""), Some(&selection));
        let facts = RowFacts {
            decided_by: DecidedBy::Rule,
            incoming: false,
            country: None,
        };
        let row = |secs: i64| -> Result<EventRow, Box<dyn std::error::Error>> {
            Ok(EventRow {
                process: Some("/usr/bin/curl".parse()?),
                host: Some("example.com".parse()?),
                ip: "93.184.216.34".parse()?,
                port: Port(443),
                protocol: Protocol::Tcp,
                verdict: Verdict::Allow,
                timestamp_nanos: secs.saturating_mul(NANOS),
            })
        };
        let inside = row(NOON - 45 * MINUTE_SECS)?;
        let before = row(NOON - 55 * MINUTE_SECS)?;
        let after = row(NOON)?;
        assert!(matches(&query, &inside, &facts, NOON * NANOS, 0));
        assert!(!matches(&query, &before, &facts, NOON * NANOS, 0));
        assert!(!matches(&query, &after, &facts, NOON * NANOS, 0));
        Ok(())
    }

    #[test]
    fn last_bucket_omits_tokens_that_would_be_past_the_anchor() -> R {
        let now = fixed(NOON);
        let chart = data(Range::Hour, &now);
        let last = chart.selection_vm(59, 59).ok_or("last bucket")?;
        assert_eq!(last.since_token, None);
        assert_eq!(last.until_token, None);
        let previous = chart.selection_vm(58, 58).ok_or("previous bucket")?;
        assert_eq!(previous.since_token.as_deref(), Some("since:1m"));
        assert_eq!(previous.until_token, None);
        assert_eq!(
            chart.selection_vm(999, 999).map(|s| s.first),
            Some(59),
            "out of range indices clamp"
        );
        let empty_now = fixed(NOON);
        let mut empty = buckets(&[], Range::Hour, &empty_now);
        empty.buckets.clear();
        let empty_data = ActivityData {
            range: Range::Hour,
            now_nanos: empty_now.nanos,
            since_nanos: empty.window.since_nanos,
            until_nanos: empty.window.until_nanos,
            starts_nanos: empty.window.starts_nanos,
            buckets: empty.buckets,
            max_total: 0,
            axis: Vec::new(),
            totals: WindowTotals::default(),
            stats: stat_tiles(&WindowTotals::default()),
        };
        assert!(empty_data.selection_vm(0, 0).is_none());
        Ok(())
    }

    #[test]
    fn live_events_fold_into_buckets_and_tiles_without_a_rebuild() -> R {
        let now = fixed(NOON);
        let mut chart = data(Range::Hour, &now);
        let anchor_nanos = chart.now_nanos;
        let ignored = [
            LiveEvent {
                at_nanos: anchor_nanos - 2 * HOUR_SECS * NANOS,
                verdict: Verdict::Deny,
                decided_by: DecidedBy::Rule,
                port: 53,
                has_rule: true,
            },
            LiveEvent {
                at_nanos: anchor_nanos + 10 * MINUTE_SECS * NANOS,
                verdict: Verdict::Allow,
                decided_by: DecidedBy::Default,
                port: 443,
                has_rule: false,
            },
        ];
        assert!(!chart.ingest_live(&ignored, anchor_nanos));
        let live = [
            LiveEvent {
                at_nanos: anchor_nanos + 30 * NANOS,
                verdict: Verdict::Allow,
                decided_by: DecidedBy::Default,
                port: 443,
                has_rule: false,
            },
            LiveEvent {
                at_nanos: anchor_nanos + 2 * MINUTE_SECS * NANOS,
                verdict: Verdict::Deny,
                decided_by: DecidedBy::Silent,
                port: 53,
                has_rule: false,
            },
            LiveEvent {
                at_nanos: anchor_nanos - 30 * MINUTE_SECS * NANOS,
                verdict: Verdict::Deny,
                decided_by: DecidedBy::Rule,
                port: 53,
                has_rule: true,
            },
        ];
        let later = anchor_nanos + 2 * MINUTE_SECS * NANOS;
        assert!(chart.ingest_live(&live, later));
        let last = chart.buckets.last().ok_or("last bucket")?;
        assert_eq!(last.allowed, 1);
        assert_eq!(last.silent, 1);
        let earlier = chart.buckets.get(29).ok_or("earlier bucket")?;
        assert_eq!(earlier.denied, 1);
        assert_eq!(chart.totals.connections, 10);
        assert_eq!(chart.totals.denied, 4);
        assert_eq!(chart.totals.dns, 3);
        assert_eq!(chart.totals.rule_hits, 4);
        assert_eq!(chart.stats.first().map(|s| s.value), Some(10));
        assert_eq!(
            chart.stats.get(2).map(|s| s.value_label.as_str()),
            Some("3")
        );
        assert_eq!(chart.max_total, 2);
        Ok(())
    }

    #[test]
    fn live_events_parse_dtos_and_skip_malformed() -> R {
        let dto = |verdict: &str, rule: Option<&str>| EventDto {
            time_nanos: NOON * NANOS,
            process: "/usr/bin/curl".into(),
            destination: "example.com".into(),
            port: 53,
            protocol: "tcp".into(),
            verdict: verdict.into(),
            rule: rule.map(str::to_owned),
        };
        let events = live_events(&[
            dto("allow", None),
            dto("deny", Some("block-dns")),
            dto("maybe", None),
        ]);
        assert_eq!(events.len(), 2);
        let first = events.first().copied().ok_or("first event")?;
        assert_eq!(first.verdict, Verdict::Allow);
        assert_eq!(first.decided_by, DecidedBy::Default);
        assert!(!first.has_rule);
        assert_eq!(first.port, DNS_PORT);
        let second = events.get(1).copied().ok_or("second event")?;
        assert_eq!(second.verdict, Verdict::Deny);
        assert_eq!(second.decided_by, DecidedBy::Rule);
        assert!(second.has_rule);
        Ok(())
    }

    #[test]
    fn stat_tiles_format_values_and_track_changes() {
        let totals = WindowTotals {
            connections: 1_234,
            denied: 12,
            dns: 3,
            rule_hits: 1_200,
        };
        let tiles = stat_tiles(&totals);
        let labels: Vec<&str> = tiles.iter().map(|t| t.label).collect();
        assert_eq!(
            labels,
            ["Connections", "Denied", "DNS responses", "Rule hits"]
        );
        let values: Vec<&str> = tiles.iter().map(|t| t.value_label.as_str()).collect();
        assert_eq!(values, ["1,234", "12", "3", "1,200"]);
        assert_eq!(
            tiles.iter().map(|t| t.tone).collect::<Vec<_>>(),
            [
                StatTone::Neutral,
                StatTone::Deny,
                StatTone::Neutral,
                StatTone::Neutral
            ]
        );
        let before = stat_values(&tiles);
        let mut after = before;
        if let Some(slot) = after.get_mut(1) {
            *slot = 13;
        }
        let changed = changed_stats(&before, &after);
        assert_eq!(changed, [false, true, false, false]);
        let placeholders = placeholder_stats();
        assert!(placeholders.iter().all(|t| t.value_label == "—"));
    }

    #[test]
    fn view_states_and_tone_classes_are_distinct() {
        assert_eq!(StatTone::Neutral.class(), "");
        assert_eq!(StatTone::Deny.class(), " deny");
        let loading = ActivityVm::Loading;
        let unavailable = ActivityVm::Unavailable("why".to_owned());
        let ready = ActivityVm::Ready(Box::new(data(Range::Hour, &fixed(NOON))));
        assert_ne!(loading, ready);
        assert_ne!(unavailable, ready);
        assert!(format!("{ready:?}").contains("ActivityData"));
        assert!(matches!(loading, ActivityVm::Loading));
    }

    #[test]
    fn span_queries_drop_only_span_tokens() {
        let base = Query::parse("port:443 since:2h host:example.com until:10m denied");
        let stripped = without_span(&base);
        assert_eq!(stripped.to_string(), "port:443 host:example.com denied");
        assert_eq!(without_span(&stripped), stripped);
    }
}
