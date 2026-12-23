//! Inline allowed/denied activity chart for the monitor: range group, stat
//! tiles, the SVG bars generated from the application view model and the hit
//! columns that drive hover tooltips and drag selection.
//!
//! Pure string building: the caller hands in the loaded view model and gets
//! HTML back. Nothing here reads a clock or touches the document.

use std::fmt::Write as _;

use crate::application::activity_chart::{
    ActivityData, ActivityVm, Bucket, Range, SelectionVm, StatVm, placeholder_stats,
};

use super::html::escape;

/// Stylesheet for the chart section (inlined after the monitor sheet).
pub(super) const CSS: &str = include_str!("../../../../../assets/css/activity.css");

/// Width of the SVG view box; heights share the same logical units.
const VIEW_W: u64 = 1000;
/// Height of the SVG view box.
const VIEW_H: u64 = 112;
/// Y of the baseline: allowed and silent stack above, denied below. The
/// baseline sits low because denials are rare, and the time labels hang
/// right under the plot.
const AXIS_Y: u64 = 84;
/// Tallest the allowed and silent stack may grow above the baseline.
const UP_H: u64 = 80;
/// Tallest the denied bar may grow below the baseline.
const DOWN_H: u64 = 26;
/// Widest a single bar may be drawn, so a week does not become slabs.
const MAX_BAR_W: u64 = 64;

/// What the chart section paints for one render.
#[derive(Debug, Clone, Copy)]
pub(super) struct ActivityRender<'a> {
    /// Loaded chart state.
    pub vm: &'a ActivityVm,
    /// Selected range (the checked range button).
    pub range: Range,
    /// Which stat tiles changed since the last render; only those bump.
    pub bumps: [bool; 4],
    /// Selected bucket span, if any.
    pub span: Option<(usize, usize)>,
}

static LOADING: ActivityVm = ActivityVm::Loading;

/// A render for the initial page and fixtures that need no loaded history.
#[must_use]
pub(super) fn loading_render() -> ActivityRender<'static> {
    ActivityRender {
        vm: &LOADING,
        range: Range::Hour,
        bumps: [false; 4],
        span: None,
    }
}

/// Render the chart section.
#[must_use]
pub(super) fn section(render: &ActivityRender<'_>) -> String {
    let mut out = String::with_capacity(2048);
    let selection = match render.vm {
        ActivityVm::Ready(data) => render
            .span
            .and_then(|(first, last)| data.selection_vm(first, last)),
        _ => None,
    };
    out.push_str(r#"<section class="act" id="activity" aria-label="Connection activity">"#);
    bar(&mut out, render, selection.as_ref());
    stats(&mut out, render);
    match render.vm {
        ActivityVm::Ready(data) => {
            plot(&mut out, data, selection.as_ref());
            axis(&mut out, data);
        }
        ActivityVm::Loading => {
            out.push_str(r#"<p class="act-note">Reading history…</p>"#);
        }
        ActivityVm::Unavailable(reason) => {
            out.push_str(r#"<p class="act-note">"#);
            out.push_str(&escape(reason));
            out.push_str("</p>");
        }
    }
    out.push_str("</section>");
    out
}

fn bar(out: &mut String, render: &ActivityRender<'_>, selection: Option<&SelectionVm>) {
    out.push_str(
        r#"<div class="act-bar"><div class="btn-group act-range" role="group" aria-label="Chart range">"#,
    );
    for range in Range::all() {
        let checked = if range == render.range {
            " checked"
        } else {
            ""
        };
        let _ = write!(
            out,
            r#"<label class="range-opt" data-range="{}"><input type="radio" name="range" value="{}"{checked}>{}</label>"#,
            range.attr(),
            range.attr(),
            range.label(),
        );
    }
    out.push_str("</div>");
    let caption = match render.vm {
        ActivityVm::Ready(_) => selection.map_or_else(
            || "Drag across the chart to focus a span".to_owned(),
            |selection| selection.label.clone(),
        ),
        ActivityVm::Loading => "Reading history…".to_owned(),
        ActivityVm::Unavailable(_) => "History unavailable".to_owned(),
    };
    let _ = write!(
        out,
        r#"<span class="act-span" id="activity-span">{}</span></div>"#,
        escape(&caption)
    );
}

fn stats(out: &mut String, render: &ActivityRender<'_>) {
    out.push_str(r#"<div class="act-stats">"#);
    match render.vm {
        ActivityVm::Ready(data) => stat_row(out, &data.stats, render.bumps),
        _ => stat_row(out, &placeholder_stats(), [false; 4]),
    }
    out.push_str("</div>");
}

fn stat_row(out: &mut String, tiles: &[StatVm; 4], bumps: [bool; 4]) {
    for (index, tile) in tiles.iter().enumerate() {
        let mut class = String::from("stat");
        class.push_str(tile.tone.class());
        if bumps.get(index).copied().unwrap_or(false) {
            class.push_str(" bump");
        }
        let _ = write!(
            out,
            r#"<div class="{}" data-stat="{}"><div class="value" id="stat-{}">{}</div><div class="label">{}</div></div>"#,
            class,
            tile.key,
            tile.key,
            escape(&tile.value_label),
            tile.label,
        );
    }
}

fn slot_x(index: usize, slots: u64) -> u64 {
    u64::try_from(index).unwrap_or(0).saturating_mul(VIEW_W) / slots.max(1)
}

fn scale_h(count: u64, max: u64, cap: u64) -> u64 {
    if count == 0 {
        return 0;
    }
    (count.saturating_mul(cap) / max.max(1)).clamp(1, cap)
}

fn plot(out: &mut String, data: &ActivityData, selection: Option<&SelectionVm>) {
    let count = data.buckets.len();
    if count == 0 {
        return;
    }
    let slots = u64::try_from(count).unwrap_or(1);
    out.push_str(r#"<div class="act-plot" id="activity-plot">"#);
    let _ = write!(
        out,
        r#"<svg class="act-svg" viewBox="0 0 {VIEW_W} {VIEW_H}" preserveAspectRatio="none" role="img" aria-label="Connections per bucket"><line class="axis" x1="0" y1="{AXIS_Y}" x2="{VIEW_W}" y2="{AXIS_Y}"/>"#
    );
    if let Some(selection) = selection {
        let x0 = slot_x(selection.first, slots);
        let x1 = slot_x(selection.last.saturating_add(1), slots);
        let width = x1.saturating_sub(x0);
        let _ = write!(
            out,
            r#"<rect class="sel-span" x="{x0}" y="0" width="{width}" height="{VIEW_H}"/>"#
        );
    }
    for (index, bucket) in data.buckets.iter().enumerate() {
        bars(out, index, slots, bucket, data.max_total);
    }
    out.push_str("</svg>");
    hits(out, data);
    out.push_str("</div>");
}

fn bars(out: &mut String, index: usize, slots: u64, bucket: &Bucket, max_total: u64) {
    let max = max_total.max(1);
    let i = u64::try_from(index).unwrap_or(0);
    let x0 = i.saturating_mul(VIEW_W) / slots.max(1);
    let x1 = i.saturating_add(1).saturating_mul(VIEW_W) / slots.max(1);
    let slot_w = x1.saturating_sub(x0).max(1);
    let raw_w = slot_w.saturating_sub(2).max(1);
    let width = raw_w.min(MAX_BAR_W);
    let x = x0.saturating_add(slot_w.saturating_sub(width) / 2);
    if bucket.allowed > 0 {
        let height = scale_h(bucket.allowed, max, UP_H);
        let y = AXIS_Y.saturating_sub(height);
        let _ = write!(
            out,
            r#"<rect class="bar allow" x="{x}" y="{y}" width="{width}" height="{height}"/>"#
        );
    }
    if bucket.silent > 0 {
        let height = scale_h(bucket.silent, max, UP_H);
        let allow_h = scale_h(bucket.allowed, max, UP_H);
        let y = AXIS_Y.saturating_sub(allow_h).saturating_sub(height);
        let _ = write!(
            out,
            r#"<rect class="bar silent" x="{x}" y="{y}" width="{width}" height="{height}"/>"#
        );
    }
    if bucket.denied > 0 {
        let height = scale_h(bucket.denied, max, DOWN_H);
        let _ = write!(
            out,
            r#"<rect class="bar deny" x="{x}" y="{AXIS_Y}" width="{width}" height="{height}"/>"#
        );
    }
}

fn hits(out: &mut String, data: &ActivityData) {
    out.push_str(r#"<div class="chart-hits">"#);
    for (index, bucket) in data.buckets.iter().enumerate() {
        let _ = write!(
            out,
            r#"<div class="chart-hit" data-index="{index}" draggable="true"><span class="chart-tip">{}</span></div>"#,
            escape(&bucket.tip)
        );
    }
    out.push_str("</div>");
}

fn axis(out: &mut String, data: &ActivityData) {
    let count = data.buckets.len();
    if count == 0 {
        return;
    }
    out.push_str(r#"<div class="chart-axis">"#);
    for tick in &data.axis {
        let permille = (2 * tick.index + 1) * 1000 / (2 * count);
        let whole = permille / 10;
        let frac = permille % 10;
        let mut class = String::from("axis-tick");
        if tick.index == 0 {
            class.push_str(" first");
        }
        if tick.index.saturating_add(1) == count {
            class.push_str(" last");
        }
        let _ = write!(
            out,
            r#"<span class="{class}" style="left:{whole}.{frac}%">{}</span>"#,
            escape(&tick.label)
        );
    }
    out.push_str("</div>");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::activity_chart::{
        ActivityChart, ActivityHistory, ChartEvent, ChartNow, WindowTotals,
    };
    use crate::application::record_event::StoreError;

    type R = Result<(), Box<dyn std::error::Error>>;

    const NOON: i64 = 1_772_971_200;
    const NANOS: i64 = 1_000_000_000;

    #[derive(Debug)]
    struct FakeHistory {
        samples: Vec<ChartEvent>,
        totals: WindowTotals,
    }

    impl ActivityHistory for FakeHistory {
        fn samples(
            &self,
            _since_nanos: i64,
            _until_nanos: i64,
            _step_nanos: i64,
        ) -> Result<Vec<ChartEvent>, StoreError> {
            Ok(self.samples.clone())
        }

        fn totals(&self, _since_nanos: i64, _until_nanos: i64) -> Result<WindowTotals, StoreError> {
            Ok(self.totals)
        }
    }

    fn ready_data(range: Range) -> Result<ActivityData, Box<dyn std::error::Error>> {
        let history = FakeHistory {
            samples: vec![
                ChartEvent {
                    at_nanos: (NOON - 30 * 60) * NANOS,
                    allowed: 2,
                    denied: 0,
                    silent: 1,
                },
                ChartEvent {
                    at_nanos: (NOON - 5 * 60) * NANOS,
                    allowed: 1,
                    denied: 3,
                    silent: 0,
                },
            ],
            totals: WindowTotals {
                connections: 7,
                denied: 3,
                dns: 2,
                rule_hits: 1,
            },
        };
        let now = ChartNow::fixed(NOON * NANOS, 0);
        Ok(ActivityChart::new(history).load(range, &now)?)
    }

    fn render(
        vm: &ActivityVm,
        range: Range,
        bumps: [bool; 4],
        span: Option<(usize, usize)>,
    ) -> String {
        section(&ActivityRender {
            vm,
            range,
            bumps,
            span,
        })
    }

    #[test]
    fn loading_state_shows_controls_tiles_and_note() {
        let html = render(&ActivityVm::Loading, Range::Hour, [false; 4], None);
        assert!(html.contains(r#"class="btn-group act-range""#), "{html}");
        assert!(html.contains(r#"data-range="month""#));
        assert!(
            html.contains(r#"<input type="radio" name="range" value="hour" checked>"#),
            "{html}"
        );
        assert!(html.contains(r#"data-stat="connections""#));
        assert!(html.contains("DNS responses"));
        assert!(html.contains("Reading history"));
        assert!(html.contains("—"));
        assert!(!html.contains("act-svg"));
        assert!(!html.contains("chart-hit"));
    }

    #[test]
    fn unavailable_state_escapes_the_reason() {
        let vm = ActivityVm::Unavailable("no <db> here".to_owned());
        let html = render(&vm, Range::Day, [false; 4], None);
        assert!(html.contains("no &lt;db&gt; here"), "{html}");
        assert!(html.contains("History unavailable"));
        let day = render(&vm, Range::Day, [false; 4], None);
        assert!(day.contains(r#"value="day" checked"#));
    }

    #[test]
    fn ready_state_paints_bars_hits_axis_and_tiles() -> R {
        let data = ready_data(Range::Hour)?;
        let vm = ActivityVm::Ready(Box::new(data));
        let html = render(&vm, Range::Hour, [false; 4], None);
        assert!(html.contains(r#"viewBox="0 0 1000 112""#), "{html}");
        assert!(html.contains(r#"class="axis""#));
        assert!(html.contains(r#"class="bar allow""#), "{html}");
        assert!(html.contains(r#"class="bar deny""#), "{html}");
        assert_eq!(
            html.matches(r#"class="chart-hit""#).count(),
            60,
            "one hit column per bucket"
        );
        assert_eq!(html.matches(r#"draggable="true""#).count(), 60);
        assert!(html.contains(r#"data-index="59""#));
        assert!(html.contains("connections"), "tooltip counts");
        assert!(html.contains("allowed"));
        assert!(html.contains(r#"id="stat-connections">7<"#), "{html}");
        assert!(html.contains(r#"id="stat-denied">3<"#));
        assert!(html.contains(r#"id="stat-dns">2<"#));
        assert!(html.contains(r#"id="stat-rule-hits">1<"#));
        assert!(html.contains(r#"class="axis-tick first""#));
        assert!(html.contains("11:01"));
        assert_eq!(html.matches(r#"class="axis-tick"#).count(), 6);
        assert!(!html.contains("bump"));
        Ok(())
    }

    #[test]
    fn ready_state_folds_week_and_month_into_daily_buckets() -> R {
        let week = ready_data(Range::Week)?;
        let html = render(
            &ActivityVm::Ready(Box::new(week)),
            Range::Week,
            [false; 4],
            None,
        );
        assert_eq!(html.matches(r#"class="chart-hit""#).count(), 7);
        assert_eq!(html.matches(r#"class="axis-tick"#).count(), 7);
        let month = ready_data(Range::Month)?;
        let month_html = render(
            &ActivityVm::Ready(Box::new(month)),
            Range::Month,
            [false; 4],
            None,
        );
        assert_eq!(month_html.matches(r#"class="chart-hit""#).count(), 30);
        assert_eq!(month_html.matches(r#"class="axis-tick"#).count(), 6);
        Ok(())
    }

    #[test]
    fn selection_marks_the_svg_span_and_caption() -> R {
        let data = ready_data(Range::Hour)?;
        let vm = ActivityVm::Ready(Box::new(data));
        let html = render(&vm, Range::Hour, [false; 4], Some((10, 20)));
        assert!(
            html.contains(r#"class="sel-span" x="166" y="0" width="184" height="112""#),
            "{html}"
        );
        assert!(html.contains("11:11 – 11:21"), "{html}");
        assert!(html.contains(r#"id="activity-span""#));
        let clamped = render(&vm, Range::Hour, [false; 4], Some((59, 0)));
        assert!(clamped.contains(r#"class="sel-span""#));
        Ok(())
    }

    #[test]
    fn only_changed_stat_tiles_carry_the_bump_class() -> R {
        let data = ready_data(Range::Hour)?;
        let vm = ActivityVm::Ready(Box::new(data));
        let html = render(&vm, Range::Hour, [false, true, false, false], None);
        assert!(
            html.contains(r#"class="stat deny bump" data-stat="denied""#),
            "{html}"
        );
        assert_eq!(html.matches(" bump").count(), 1);
        let none = render(&vm, Range::Hour, [false; 4], None);
        assert!(!none.contains(" bump"));
        Ok(())
    }

    #[test]
    fn css_stops_the_bump_under_both_reduced_motion_paths() {
        assert!(CSS.contains("@media (prefers-reduced-motion: reduce)"));
        assert!(
            CSS.contains("body.reduce-motion .act-stats .stat.bump .value { animation: none; }")
        );
        assert!(CSS.contains(".act-stats .stat.bump .value { animation: none; }"));
        for banned in [
            "@property",
            "counter(",
            "blur(",
            "backdrop-filter",
            "clip-path",
            "scrollbar-gutter",
        ] {
            assert!(!CSS.contains(banned), "activity.css uses {banned}");
        }
    }
}
