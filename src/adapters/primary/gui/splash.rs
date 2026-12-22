//! The launch splash: a black curtain with the word INFORMANT cut out of it
//! zooms through the O's left stroke until the live monitor UI fills the
//! window.
//!
//! The curtain is one alpha layer: the baked outline path in
//! `assets/splash-curtain.svg` combines a full-bleed rectangle with the glyphs
//! under the even-odd fill rule, so glyph ink is a transparent hole and the
//! counters stay black. It is painted as a single native GPUI path and
//! animated by scaling its geometry around the stroke origin; there is no
//! blending, mask, filter or CPU raster image, so a frame creates no raster
//! cache entry.
//!
//! Sparklemotion classifies CSS transforms as raster work and drops them when
//! the `raster-effects` feature is off, so a CSS-scaled document overlay
//! cannot zoom natively; the shell paints this overlay above the document
//! instead. The decision is pure so each skip condition (reduced motion, the
//! config key, a deep link) is unit-tested without a window.

use std::sync::LazyLock;
use std::time::Duration;

use gpui::{
    Bounds, FillOptions, FillRule, IntoElement, PathBuilder, PathStyle, Pixels, Point, Styled,
    Window, black, canvas, point, px,
};

/// The baked cutout path, with its font and geometry metadata.
const CURTAIN_SVG: &str = include_str!("../../../../assets/splash-curtain.svg");

/// How long the zoom takes.
pub(super) const DURATION: Duration = Duration::from_millis(1100);

/// Extra wait after `DURATION` before the shell removes the overlay. The
/// animation clock starts at the first painted frame, which is later than the
/// shell's splash start, so removing the overlay at exactly `DURATION` could
/// cut the tail of the zoom.
pub(super) const REMOVE_GRACE: Duration = Duration::from_millis(250);

/// Width of the asset's design space; maps onto the window width.
const DESIGN_WIDTH: f32 = 1000.0;
/// Centre of the O's left stroke in design coordinates (asset metadata).
const ORIGIN_X: f32 = 341.79;
/// Vertical offset of that stroke from the window's vertical centre.
const ORIGIN_Y: f32 = -0.13;
/// Half the stroke width at the origin, in design units (asset metadata).
const STROKE_HALF: f32 = 13.195;
/// Margin past the stroke edge so anti-aliasing cannot leave a black corner.
const SCALE_MARGIN: f32 = 1.06;

/// Why the splash might be skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SplashPreference {
    /// The desktop asked for reduced motion (`body.reduce-motion`).
    pub reduced_motion: bool,
    /// The shared `splash` setting (`Settings.splash`) is on.
    pub splash_enabled: bool,
    /// The monitor was opened from a notification or tray deep link.
    pub deep_link: bool,
}

/// Whether a monitor cold start should play the splash.
#[must_use]
pub(super) const fn should_show_splash(preference: SplashPreference) -> bool {
    !preference.reduced_motion && preference.splash_enabled && !preference.deep_link
}

/// The smallest end scale at which the transparent O stroke covers the whole
/// window from the origin, for a viewport of `width` x `height` CSS pixels.
///
/// The stroke grows with the window width (13vw type), while the distance to
/// the farthest corner depends on the aspect ratio, so one fixed scale cannot
/// fit every window shape.
#[must_use]
pub(super) fn required_scale(width: f32, height: f32) -> f32 {
    let width = width.max(1.0);
    let height = height.max(1.0);
    let base = width / DESIGN_WIDTH;
    let origin_x = (ORIGIN_X - DESIGN_WIDTH / 2.0).mul_add(base, width / 2.0);
    let origin_y = ORIGIN_Y.mul_add(base, height / 2.0);
    let dx = (width - origin_x).max(origin_x);
    let dy = (height - origin_y).max(origin_y);
    let distance = dx.hypot(dy);
    let half = STROKE_HALF * base;
    (distance / half * SCALE_MARGIN).ceil().max(2.0)
}

/// CSS `ease-in` (`cubic-bezier(0.42, 0, 1, 1)`): slow start, fast finish.
#[must_use]
pub(super) fn ease_in(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    let mut s = x;
    for _ in 0..12 {
        let error = ease_in_x(s) - x;
        let slope = ease_in_slope(s);
        if slope.abs() < 1e-6 {
            break;
        }
        let next = (s - error / slope).clamp(0.0, 1.0);
        if (next - s).abs() < 1e-6 {
            s = next;
            break;
        }
        s = next;
    }
    ease_in_y(s).clamp(0.0, 1.0)
}

fn ease_in_x(s: f32) -> f32 {
    let u = 1.0 - s;
    let base = (3.0 * u * s).mul_add(s, 3.0 * u * u * s * 0.42);
    (s * s).mul_add(s, base)
}

fn ease_in_y(s: f32) -> f32 {
    let u = 1.0 - s;
    (s * s).mul_add(s, 3.0 * u * s * s)
}

fn ease_in_slope(s: f32) -> f32 {
    let u = 1.0 - s;
    (6.0 * u * s).mul_add(0.58, 3.0 * u * u * 0.42)
}

/// The animated overlay element painted above the monitor document.
pub(super) fn overlay(progress: f32) -> impl IntoElement {
    canvas(
        |_bounds, _window, _cx| {},
        move |bounds, (), window, _cx| paint(window, bounds, progress),
    )
    .size_full()
}

/// A path command in the asset's design coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Cmd {
    /// Start a contour.
    Move(f32, f32),
    /// Draw a line.
    Line(f32, f32),
    /// Draw a quadratic curve with one control point.
    Quad(f32, f32, f32, f32),
    /// Draw a cubic curve with two control points.
    Cubic(f32, f32, f32, f32, f32, f32),
    /// Close the current contour.
    Close,
}

/// Paint the curtain at `progress` (0..=1) of the zoom into `bounds`.
fn paint(window: &mut Window, bounds: Bounds<Pixels>, progress: f32) {
    let Some(commands) = curtain() else {
        return;
    };
    let width = bounds.size.width.as_f32();
    let height = bounds.size.height.as_f32();
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let base = width / DESIGN_WIDTH;
    let center_x = bounds.origin.x.as_f32() + width / 2.0;
    let center_y = bounds.origin.y.as_f32() + height / 2.0;
    let origin_x = (ORIGIN_X - DESIGN_WIDTH / 2.0).mul_add(base, center_x);
    let origin_y = ORIGIN_Y.mul_add(base, center_y);
    let end = required_scale(width, height);
    let zoom = (end - 1.0).mul_add(progress.clamp(0.0, 1.0), 1.0);
    let map = |x: f32, y: f32| -> Point<Pixels> {
        let bx = (x - DESIGN_WIDTH / 2.0).mul_add(base, center_x);
        let by = y.mul_add(base, center_y);
        let wx = (bx - origin_x).mul_add(zoom, origin_x);
        let wy = (by - origin_y).mul_add(zoom, origin_y);
        point(px(wx), px(wy))
    };
    let mut builder = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions {
        fill_rule: FillRule::EvenOdd,
    }));
    for command in commands {
        match *command {
            Cmd::Move(x, y) => builder.move_to(map(x, y)),
            Cmd::Line(x, y) => builder.line_to(map(x, y)),
            Cmd::Quad(cx, cy, x, y) => builder.curve_to(map(x, y), map(cx, cy)),
            Cmd::Cubic(c1x, c1y, c2x, c2y, x, y) => {
                builder.cubic_bezier_to(map(x, y), map(c1x, c1y), map(c2x, c2y));
            }
            Cmd::Close => builder.close(),
        }
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, black());
    }
}

/// The baked path commands, parsed once from the committed asset.
fn curtain() -> Option<&'static [Cmd]> {
    static CURTAIN: LazyLock<Option<Vec<Cmd>>> =
        LazyLock::new(|| parse_path(svg_attr(CURTAIN_SVG, "d")?));
    CURTAIN.as_deref()
}

/// Read one double-quoted attribute from the asset text.
fn svg_attr<'a>(svg: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=\"");
    let start = svg.find(&needle)? + needle.len();
    let rest = svg.get(start..)?;
    let end = rest.find('"')?;
    rest.get(..end)
}

/// Parse the subset of SVG path data the asset uses (absolute `M`, `L`,
/// `Q`, `C`, `Z` commands in whitespace-separated form).
fn parse_path(d: &str) -> Option<Vec<Cmd>> {
    let mut tokens = d.split_ascii_whitespace();
    let mut out = Vec::new();
    while let Some(token) = tokens.next() {
        let command = match token {
            "M" => Cmd::Move(next_number(&mut tokens)?, next_number(&mut tokens)?),
            "L" => Cmd::Line(next_number(&mut tokens)?, next_number(&mut tokens)?),
            "Q" => Cmd::Quad(
                next_number(&mut tokens)?,
                next_number(&mut tokens)?,
                next_number(&mut tokens)?,
                next_number(&mut tokens)?,
            ),
            "C" => Cmd::Cubic(
                next_number(&mut tokens)?,
                next_number(&mut tokens)?,
                next_number(&mut tokens)?,
                next_number(&mut tokens)?,
                next_number(&mut tokens)?,
                next_number(&mut tokens)?,
            ),
            "Z" => Cmd::Close,
            _ => return None,
        };
        out.push(command);
    }
    if out.is_empty() { None } else { Some(out) }
}

fn next_number<'a>(tokens: &mut impl Iterator<Item = &'a str>) -> Option<f32> {
    tokens.next()?.parse::<f32>().ok().filter(|v| v.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splash_shows_only_on_a_plain_cold_start() {
        let base = SplashPreference {
            reduced_motion: false,
            splash_enabled: true,
            deep_link: false,
        };
        assert!(should_show_splash(base));
        assert!(!should_show_splash(SplashPreference {
            reduced_motion: true,
            ..base
        }));
        assert!(!should_show_splash(SplashPreference {
            splash_enabled: false,
            ..base
        }));
        assert!(!should_show_splash(SplashPreference {
            deep_link: true,
            ..base
        }));
    }

    #[test]
    fn asset_is_an_evenodd_cutout_whose_metadata_matches_the_constants() {
        assert!(CURTAIN_SVG.contains("fill-rule=\"evenodd\""));
        assert!(CURTAIN_SVG.contains("Noto Sans Black"));
        assert!(CURTAIN_SVG.contains("Open Font License"));
        assert!(CURTAIN_SVG.contains("Version 1.1"));
        assert!(CURTAIN_SVG.contains("Copyright 2022 The Noto Project Authors"));
        let number = |name: &str| {
            svg_attr(CURTAIN_SVG, name)
                .and_then(|value| value.parse::<f32>().ok())
                .unwrap_or(f32::NAN)
        };
        assert!((number("data-origin-x") - ORIGIN_X).abs() < 0.01);
        assert!((number("data-origin-y") - ORIGIN_Y).abs() < 0.01);
        assert!((number("data-stroke-half") - STROKE_HALF).abs() < 0.01);
        let Some(commands) = curtain() else {
            assert!(curtain().is_some(), "the baked path must parse");
            return;
        };
        assert!(commands.len() > 50, "got {} commands", commands.len());
        assert!(
            matches!(commands.first(), Some(Cmd::Move(x, y)) if x.abs() < 0.01 && (*y + 4000.0).abs() < 0.01),
            "the asset starts with the full-bleed rectangle"
        );
        let contours = commands
            .iter()
            .filter(|command| matches!(command, Cmd::Close))
            .count();
        assert!(
            contours >= 10,
            "rectangle plus nine glyph contours: {contours}"
        );
    }

    #[test]
    fn parser_rejects_garbage() {
        assert!(parse_path("G 1 2").is_none());
        assert!(parse_path("").is_none());
        assert!(parse_path("M 1").is_none());
    }

    #[test]
    fn scale_covers_the_farthest_corner_at_each_aspect() {
        let wide = required_scale(1420.0, 805.0);
        let mid = required_scale(1100.0, 900.0);
        let tall = required_scale(702.0, 805.0);
        assert!(wide < mid && mid <= tall, "{wide} {mid} {tall}");
        assert!((56.0..=60.0).contains(&wide), "wide {wide}");
        assert!((61.0..=65.0).contains(&mid), "mid {mid}");
        assert!((69.0..=73.0).contains(&tall), "tall {tall}");
        for (width, height, scale) in [
            (1420.0_f32, 805.0_f32, wide),
            (1100.0, 900.0, mid),
            (702.0, 805.0, tall),
        ] {
            let base = width / DESIGN_WIDTH;
            let origin_x = (ORIGIN_X - DESIGN_WIDTH / 2.0).mul_add(base, width / 2.0);
            let origin_y = ORIGIN_Y.mul_add(base, height / 2.0);
            let dx = (width - origin_x).max(origin_x);
            let dy = (height - origin_y).max(origin_y);
            let half = STROKE_HALF * base;
            assert!(
                scale * half >= dx.hypot(dy),
                "{width}x{height}: scale {scale} leaves a corner uncovered"
            );
        }
    }

    #[test]
    fn ease_in_starts_slow_ends_at_one_and_never_regresses() {
        assert!(ease_in(0.0).abs() < 1e-5);
        assert!((ease_in(1.0) - 1.0).abs() < 1e-5);
        let mut previous = 0.0_f32;
        for step in 0..=20u8 {
            let value = ease_in(f32::from(step) / 20.0);
            assert!(value >= previous - 1e-5, "{value} < {previous}");
            previous = value;
        }
        assert!(ease_in(0.1) < 0.1, "ease-in should start slow");
    }
}
