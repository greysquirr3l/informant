//! Bundled world basemap and the pure connection-map view model.
//!
//! The basemap is Natural Earth 1:110m Admin 0 Countries (public domain),
//! simplified into tenths-of-a-degree rings and embedded in the binary as
//! `assets/map/world_map.txt` (see docs/connection-map.md). Nothing in this
//! module fetches anything: the map never makes a network request.
//!
//! The module is pure: coordinates are projected with a fixed equirectangular
//! projection, country centroids are derived from the bundled polygons, and the
//! view model turns the monitor's connection events into destination markers
//! and home-to-destination arcs. It never reads a clock or touches I/O.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::LazyLock;

use thiserror::Error;

use crate::application::connections_vm::{ConnectionEvent, count_label};
use crate::application::country_lookup::{CountryAvailability, CountryUnavailable};
use crate::domain::value::Verdict;

/// Width of the map SVG view box in logical units.
pub const MAP_WIDTH: f64 = 1000.0;
/// Height of the map SVG view box in logical units.
pub const MAP_HEIGHT: f64 = 500.0;
/// Largest allowed embedded basemap in bytes (400 KB).
pub const BASEMAP_MAX_BYTES: usize = 400 * 1024;
/// The embedded Natural Earth basemap text.
pub const BASEMAP_DATA: &str = include_str!("../../assets/map/world_map.txt");
/// Curvature of the quadratic Bezier arcs, as a fraction of the chord length.
pub const ARC_CURVATURE: f64 = 0.22;
/// Smallest arc stroke width in logical units.
pub const ARC_MIN_WIDTH: f64 = 1.2;
/// Largest arc stroke width in logical units.
pub const ARC_MAX_WIDTH: f64 = 6.0;
/// Smallest destination marker radius in logical units.
pub const MARKER_MIN_RADIUS: f64 = 3.0;
/// Largest destination marker radius in logical units.
pub const MARKER_MAX_RADIUS: f64 = 7.0;
/// Arc hint shown when the user has not set a home location.
pub const HOME_HINT: &str = "Set a home location in Settings (Map: Home latitude and Home longitude) to draw arcs from home.";

/// A validated geographic point in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeoPoint {
    /// Latitude in degrees, between -90 and 90.
    pub lat: f64,
    /// Longitude in degrees, between -180 and 180.
    pub lon: f64,
}

impl GeoPoint {
    /// Build a point when both coordinates are finite and in range.
    #[must_use]
    pub fn new(lat: f64, lon: f64) -> Option<Self> {
        let lat_ok = lat.is_finite() && (-90.0..=90.0).contains(&lat);
        let lon_ok = lon.is_finite() && (-180.0..=180.0).contains(&lon);
        (lat_ok && lon_ok).then_some(Self { lat, lon })
    }
}

/// A point in map view-box coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MapPoint {
    /// Horizontal coordinate, 0 to [`MAP_WIDTH`].
    pub x: f64,
    /// Vertical coordinate, 0 to [`MAP_HEIGHT`].
    pub y: f64,
}

/// Project latitude and longitude in degrees to the equirectangular map.
///
/// The projection maps longitude -180..180 to x 0..1000 and latitude 90..-90
/// to y 0..500, clamping the result to the view box.
#[must_use]
pub fn project(lat: f64, lon: f64) -> MapPoint {
    let x = (lon + 180.0) / 360.0 * MAP_WIDTH;
    let y = (90.0 - lat) / 180.0 * MAP_HEIGHT;
    MapPoint {
        x: x.clamp(0.0, MAP_WIDTH),
        y: y.clamp(0.0, MAP_HEIGHT),
    }
}

/// Why the embedded basemap text could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MapDataError {
    /// A data line did not match the `ISO2|Name|rings` shape.
    #[error("basemap line {line}: {reason}")]
    Malformed {
        /// One-based line number in the basemap text.
        line: usize,
        /// What was wrong with the line.
        reason: &'static str,
    },
    /// A ring coordinate pair was not an integer in tenths of a degree.
    #[error("basemap line {line}: invalid coordinate {text:?}")]
    Coordinate {
        /// One-based line number in the basemap text.
        line: usize,
        /// The token that failed to parse.
        text: String,
    },
}

/// One country polygon set from the bundled basemap.
#[derive(Debug, Clone, PartialEq)]
pub struct CountryShape {
    /// Upper-case ISO 3166-1 alpha-2 code, or `--` when Natural Earth has none.
    pub code: [u8; 2],
    /// Natural Earth short name.
    pub name: String,
    /// SVG path data projected into the 1000x500 view box.
    pub path: String,
    /// Centroid of the largest ring, in degrees.
    pub centroid: GeoPoint,
}

/// Parsed world basemap: country shapes and a code lookup.
#[derive(Debug, Clone, Default)]
pub struct Basemap {
    countries: Vec<CountryShape>,
    lookup: HashMap<[u8; 2], usize>,
}

impl Basemap {
    /// Every country shape, in file order.
    #[must_use]
    pub fn countries(&self) -> &[CountryShape] {
        &self.countries
    }

    /// Number of country shapes.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.countries.len()
    }

    /// Whether the basemap has no country shapes.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.countries.is_empty()
    }

    /// The shape for an ISO code, if the bundled data has one.
    #[must_use]
    pub fn find(&self, code: [u8; 2]) -> Option<&CountryShape> {
        self.lookup
            .get(&code)
            .and_then(|index| self.countries.get(*index))
    }
}

/// Parse basemap text into country shapes.
///
/// # Errors
///
/// Fails with [`MapDataError`] when a non-comment line lacks the three
/// pipe-separated fields, a country code is not two characters, or a ring
/// coordinate is not an integer.
pub fn parse_basemap(text: &str) -> Result<Basemap, MapDataError> {
    let mut countries = Vec::new();
    let mut lookup = HashMap::new();
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut fields = trimmed.splitn(3, '|');
        let code_text = fields.next().ok_or(MapDataError::Malformed {
            line,
            reason: "missing country code",
        })?;
        let name = fields.next().ok_or(MapDataError::Malformed {
            line,
            reason: "missing country name",
        })?;
        let rings_text = fields.next().ok_or(MapDataError::Malformed {
            line,
            reason: "missing rings",
        })?;
        let code = iso_code(code_text).ok_or(MapDataError::Malformed {
            line,
            reason: "country code must be two ASCII characters",
        })?;
        if name.is_empty() {
            return Err(MapDataError::Malformed {
                line,
                reason: "empty country name",
            });
        }
        let rings = parse_rings(rings_text, line)?;
        if rings.is_empty() {
            return Err(MapDataError::Malformed {
                line,
                reason: "country has no rings",
            });
        }
        let centroid = centroid_of_largest(&rings);
        let path = rings_to_path(&rings);
        lookup.entry(code).or_insert_with(|| countries.len());
        countries.push(CountryShape {
            code,
            name: name.to_owned(),
            path,
            centroid,
        });
    }
    Ok(Basemap { countries, lookup })
}

/// The parsed bundled basemap, initialised the first time the map is opened.
///
/// Parsing is lazy so the monitor pays the basemap cost only when its Map tab
/// is visited.
#[must_use]
pub fn bundled_basemap() -> &'static Basemap {
    static BASEMAP: LazyLock<Basemap> = LazyLock::new(|| match parse_basemap(BASEMAP_DATA) {
        Ok(basemap) => basemap,
        Err(error) => {
            tracing::error!(%error, "bundled basemap failed to parse");
            Basemap::default()
        }
    });
    &BASEMAP
}

fn iso_code(text: &str) -> Option<[u8; 2]> {
    let mut chars = text.chars();
    let first = chars.next()?;
    let second = chars.next()?;
    if chars.next().is_some() || !first.is_ascii() || !second.is_ascii() {
        return None;
    }
    let first = u8::try_from(u32::from(first)).ok()?;
    let second = u8::try_from(u32::from(second)).ok()?;
    Some([first, second])
}

fn parse_rings(text: &str, line: usize) -> Result<Vec<Vec<GeoPoint>>, MapDataError> {
    let mut rings = Vec::new();
    for raw_ring in text.split(';') {
        let mut tokens = raw_ring.split_whitespace();
        let mut ring = Vec::new();
        while let Some(x_text) = tokens.next() {
            let y_text = tokens.next().ok_or_else(|| MapDataError::Coordinate {
                line,
                text: x_text.to_owned(),
            })?;
            let x = x_text
                .parse::<i32>()
                .map_err(|_| MapDataError::Coordinate {
                    line,
                    text: x_text.to_owned(),
                })?;
            let y = y_text
                .parse::<i32>()
                .map_err(|_| MapDataError::Coordinate {
                    line,
                    text: y_text.to_owned(),
                })?;
            let lon = f64::from(x) / 10.0;
            let lat = f64::from(y) / 10.0;
            if let Some(point) = GeoPoint::new(lat, lon) {
                ring.push(point);
            }
        }
        if ring.len() >= 3 {
            rings.push(ring);
        }
    }
    Ok(rings)
}

fn centroid_of_largest(rings: &[Vec<GeoPoint>]) -> GeoPoint {
    let mut best: Option<(f64, GeoPoint)> = None;
    for ring in rings {
        let (area, lat, lon) = ring_centroid(ring);
        if best.as_ref().is_none_or(|(best_area, _)| area > *best_area) {
            best = Some((area, GeoPoint { lat, lon }));
        }
    }
    best.map_or(GeoPoint { lat: 0.0, lon: 0.0 }, |(_, point)| {
        GeoPoint::new(point.lat, point.lon).unwrap_or(GeoPoint { lat: 0.0, lon: 0.0 })
    })
}

fn ring_centroid(ring: &[GeoPoint]) -> (f64, f64, f64) {
    let mut iter = ring.iter();
    let Some(first) = iter.next() else {
        return (0.0, 0.0, 0.0);
    };
    let mut prev = *first;
    let mut area = 0.0;
    let mut cx = 0.0;
    let mut cy = 0.0;
    for point in iter.chain(std::iter::once(first)) {
        let cross = prev.lon.mul_add(point.lat, -(point.lon * prev.lat));
        area += cross;
        cx = (prev.lon + point.lon).mul_add(cross, cx);
        cy = (prev.lat + point.lat).mul_add(cross, cy);
        prev = *point;
    }
    let signed = area / 2.0;
    if signed.abs() < 1e-9 {
        let count = ring.len().max(1);
        let count_f = f64::from(u32::try_from(count).unwrap_or(u32::MAX));
        let lon = ring.iter().map(|p| p.lon).sum::<f64>() / count_f;
        let lat = ring.iter().map(|p| p.lat).sum::<f64>() / count_f;
        return (0.0, lat, lon);
    }
    let lat = cy / (6.0 * signed);
    let lon = cx / (6.0 * signed);
    (signed.abs(), lat, lon)
}

fn rings_to_path(rings: &[Vec<GeoPoint>]) -> String {
    let mut path = String::new();
    for ring in rings {
        let mut previous_lon: Option<f64> = None;
        for point in ring {
            let wrap = previous_lon.is_some_and(|previous| (point.lon - previous).abs() > 180.0);
            let projected = project(point.lat, point.lon);
            if previous_lon.is_none() || wrap {
                let _ = write!(path, "M {:.1} {:.1}", projected.x, projected.y);
            } else {
                let _ = write!(path, " L {:.1} {:.1}", projected.x, projected.y);
            }
            previous_lon = Some(point.lon);
        }
        path.push('Z');
    }
    path
}

/// Control point of a quadratic arc that bows toward the top of the map.
#[must_use]
pub fn arc_control(from: MapPoint, to: MapPoint, curvature: f64) -> MapPoint {
    let distance = (to.x - from.x).hypot(to.y - from.y);
    MapPoint {
        x: from.x.midpoint(to.x),
        y: curvature.mul_add(-distance, from.y.midpoint(to.y)).max(0.0),
    }
}

/// SVG path data for a quadratic arc from `from` to `to`, bowing northward.
#[must_use]
pub fn arc_path(from: MapPoint, to: MapPoint) -> String {
    let control = arc_control(from, to, ARC_CURVATURE);
    format!(
        "M {:.1} {:.1} Q {:.1} {:.1} {:.1} {:.1}",
        from.x, from.y, control.x, control.y, to.x, to.y
    )
}

/// Arc stroke width scaled from a connection count relative to the busiest
/// destination.
#[must_use]
pub fn arc_width(total: u64, max_total: u64) -> f64 {
    let ratio = count_f64(total) / count_f64(max_total.max(1));
    (ARC_MAX_WIDTH - ARC_MIN_WIDTH).mul_add(ratio.clamp(0.0, 1.0).sqrt(), ARC_MIN_WIDTH)
}

/// Marker radius scaled from a connection count relative to the busiest
/// destination.
#[must_use]
pub fn marker_radius(total: u64, max_total: u64) -> f64 {
    let ratio = count_f64(total) / count_f64(max_total.max(1));
    (MARKER_MAX_RADIUS - MARKER_MIN_RADIUS).mul_add(ratio.clamp(0.0, 1.0).sqrt(), MARKER_MIN_RADIUS)
}

fn count_f64(value: u64) -> f64 {
    f64::from(u32::try_from(value).unwrap_or(u32::MAX))
}

/// Connection counts for one destination country.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CountryTraffic {
    /// Upper-case ISO 3166-1 alpha-2 code.
    pub code: [u8; 2],
    /// Total connections to the country.
    pub total: u64,
    /// Denied or rejected connections to the country.
    pub denied: u64,
}

/// Aggregate the events that carry a country code by country, busiest first.
///
/// Local and unresolved destinations (no country code) are skipped.
#[must_use]
pub fn country_traffic(events: &[ConnectionEvent]) -> Vec<CountryTraffic> {
    let mut totals: BTreeMap<[u8; 2], (u64, u64)> = BTreeMap::new();
    for event in events {
        let Some(code) = event.facts.country else {
            continue;
        };
        let entry = totals.entry(code).or_default();
        entry.0 = entry.0.saturating_add(1);
        if matches!(event.row.verdict, Verdict::Deny | Verdict::Reject) {
            entry.1 = entry.1.saturating_add(1);
        }
    }
    let mut out: Vec<CountryTraffic> = totals
        .into_iter()
        .map(|(code, (total, denied))| CountryTraffic {
            code,
            total,
            denied,
        })
        .collect();
    out.sort_by(|a, b| b.total.cmp(&a.total).then_with(|| a.code.cmp(&b.code)));
    out
}

/// What the map paints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MapStatus {
    /// Connections have not loaded yet.
    Loading,
    /// The country lookup is off; the basemap is shown with the reason.
    CountryUnavailable(String),
    /// The lookup is on but no connection in the window has a country.
    Empty,
    /// At least one destination marker is placed.
    Ready,
}

/// One destination marker on the map.
#[derive(Debug, Clone, PartialEq)]
pub struct MapDestinationVm {
    /// Upper-case ISO 3166-1 alpha-2 code.
    pub code: String,
    /// Country name from the bundled basemap.
    pub name: String,
    /// Label text painted beside the marker.
    pub label: String,
    /// Projected centroid x.
    pub x: f64,
    /// Projected centroid y.
    pub y: f64,
    /// Total connections to the country.
    pub total: u64,
    /// Denied or rejected connections to the country.
    pub denied: u64,
    /// Marker radius in view-box units.
    pub radius: f64,
}

/// One home-to-destination arc.
#[derive(Debug, Clone, PartialEq)]
pub struct MapArcVm {
    /// Destination country code.
    pub code: String,
    /// SVG path data of the quadratic arc.
    pub path: String,
    /// Stroke width in view-box units.
    pub width: f64,
    /// Whether any connection to this destination was denied.
    pub denied: bool,
}

/// The projected home pin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MapHomeVm {
    /// Projected home x.
    pub x: f64,
    /// Projected home y.
    pub y: f64,
}

/// The pure view model of the Map tab.
#[derive(Debug, Clone, PartialEq)]
pub struct MapVm {
    /// Loading / unavailable / empty / ready.
    pub status: MapStatus,
    /// Home pin, when the user has set a location in Settings.
    pub home: Option<MapHomeVm>,
    /// Destination markers in busiest-first order.
    pub destinations: Vec<MapDestinationVm>,
    /// Home-to-destination arcs in the same order as the destinations.
    pub arcs: Vec<MapArcVm>,
    /// Total located connections shown.
    pub total_located: u64,
    /// Denied or rejected located connections shown.
    pub denied_located: u64,
    /// Connections whose `GeoIP` country code has no basemap shape (unknown or
    /// unmapped country); excluded from `total_located`.
    pub unmapped: u64,
    /// Hint explaining how to draw arcs when no home location is set.
    pub arcs_hint: Option<String>,
}

impl MapVm {
    /// The empty loading placeholder.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            status: MapStatus::Loading,
            home: None,
            destinations: Vec::new(),
            arcs: Vec::new(),
            total_located: 0,
            denied_located: 0,
            unmapped: 0,
            arcs_hint: None,
        }
    }

    /// The message banner for the current status, if any.
    #[must_use]
    pub fn banner(&self) -> Option<String> {
        match &self.status {
            MapStatus::Loading => Some("Loading connections…".to_owned()),
            MapStatus::CountryUnavailable(reason) => Some(reason.clone()),
            MapStatus::Empty => Some(
                "No located connections yet. Destinations with a public GeoIP country appear here."
                    .to_owned(),
            ),
            MapStatus::Ready => None,
        }
    }

    /// Footer note explaining connections whose country could not be placed on
    /// the map, when there are any.
    #[must_use]
    pub fn unmapped_note(&self) -> Option<String> {
        (self.unmapped > 0).then(|| {
            let noun = if self.unmapped == 1 {
                "connection"
            } else {
                "connections"
            };
            format!(
                "{} {noun} could not be placed: unknown or unmapped country (no basemap shape for the GeoIP code).",
                count_label(self.unmapped)
            )
        })
    }
}

impl Default for MapVm {
    fn default() -> Self {
        Self::empty()
    }
}

fn map_unavailable_reason(reason: &CountryUnavailable) -> String {
    match reason {
        CountryUnavailable::FeatureDisabled => {
            "Map markers need GeoIP support. Rebuild informant with the `geoip` feature and set the database path in Settings."
                .to_owned()
        }
        CountryUnavailable::NotConfigured => {
            "Map markers need a GeoIP country database. Set the database path in Settings (GeoIP: Database path)."
                .to_owned()
        }
        CountryUnavailable::Path(detail) => format!(
            "Map markers need a usable GeoIP database: {detail}. Fix the path in Settings (GeoIP: Database path)."
        ),
        CountryUnavailable::Database(detail) => format!(
            "Map markers need a valid GeoIP database: {detail}. Fix the path in Settings (GeoIP: Database path)."
        ),
    }
}

/// Build the map view model from the monitor's events and settings.
///
/// `home` is the manual home location from Settings, never an IP lookup.
#[must_use]
pub fn build_map(
    events: &[ConnectionEvent],
    basemap: &Basemap,
    country: &CountryAvailability,
    home: Option<GeoPoint>,
    loading: bool,
) -> MapVm {
    let home_marker = home
        .and_then(|point| GeoPoint::new(point.lat, point.lon))
        .map(|point| {
            let projected = project(point.lat, point.lon);
            MapHomeVm {
                x: projected.x,
                y: projected.y,
            }
        });
    if loading {
        return MapVm {
            home: home_marker,
            ..MapVm::empty()
        };
    }
    if let CountryAvailability::Disabled(reason) = country {
        return MapVm {
            status: MapStatus::CountryUnavailable(map_unavailable_reason(reason)),
            home: home_marker,
            ..MapVm::empty()
        };
    }
    let traffic = country_traffic(events);
    let max_total = traffic.iter().map(|item| item.total).max().unwrap_or(1);
    let mut destinations = Vec::new();
    let mut arcs = Vec::new();
    let mut total_located = 0_u64;
    let mut denied_located = 0_u64;
    let mut unmapped = 0_u64;
    for item in traffic {
        let Some(shape) = basemap.find(item.code) else {
            unmapped = unmapped.saturating_add(item.total);
            continue;
        };
        let projected = project(shape.centroid.lat, shape.centroid.lon);
        let name = shape.name.clone();
        destinations.push(MapDestinationVm {
            code: code_text(item.code),
            name: name.clone(),
            label: format!("{name} · {}", count_label(item.total)),
            x: projected.x,
            y: projected.y,
            total: item.total,
            denied: item.denied,
            radius: marker_radius(item.total, max_total),
        });
        total_located = total_located.saturating_add(item.total);
        denied_located = denied_located.saturating_add(item.denied);
        if let Some(home) = home_marker {
            let from = MapPoint {
                x: home.x,
                y: home.y,
            };
            arcs.push(MapArcVm {
                code: code_text(item.code),
                path: arc_path(from, projected),
                width: arc_width(item.total, max_total),
                denied: item.denied > 0,
            });
        }
    }
    let status = if destinations.is_empty() {
        MapStatus::Empty
    } else {
        MapStatus::Ready
    };
    let arcs_hint = home_marker.is_none().then(|| HOME_HINT.to_owned());
    MapVm {
        status,
        home: home_marker,
        destinations,
        arcs,
        total_located,
        denied_located,
        unmapped,
        arcs_hint,
    }
}

/// Two-letter ASCII text of a country code.
#[must_use]
pub fn code_text(code: [u8; 2]) -> String {
    let [first, second] = code;
    let mut out = String::with_capacity(2);
    out.push(char::from(first));
    out.push(char::from(second));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::connections_vm::ConnectionEvent;
    use crate::domain::connection::EventRow;
    use crate::domain::search::{DecidedBy, RowFacts};
    use crate::domain::value::{Port, Protocol};

    type R<T = ()> = Result<T, Box<dyn std::error::Error>>;

    #[test]
    fn projected_known_points_land_on_the_equirectangular_grid() {
        assert_eq!(project(0.0, 0.0), MapPoint { x: 500.0, y: 250.0 });
        assert_eq!(project(90.0, -180.0), MapPoint { x: 0.0, y: 0.0 });
        assert_eq!(
            project(-90.0, 180.0),
            MapPoint {
                x: 1000.0,
                y: 500.0
            }
        );
        let london = project(51.5, -0.1);
        assert!((london.x - 499.72).abs() < 0.02, "{}", london.x);
        assert!((london.y - 106.94).abs() < 0.02, "{}", london.y);
        let clamped = project(120.0, 200.0);
        assert_eq!(clamped, MapPoint { x: 1000.0, y: 0.0 });
    }

    #[test]
    fn bundled_basemap_fits_the_budget_and_parses() -> R {
        assert!(
            BASEMAP_DATA.len() <= BASEMAP_MAX_BYTES,
            "basemap is {} bytes, over the {} byte budget",
            BASEMAP_DATA.len(),
            BASEMAP_MAX_BYTES
        );
        let basemap = bundled_basemap();
        assert!(basemap.len() >= 170, "{} countries", basemap.len());
        let germany = basemap.find(*b"DE").ok_or("no Germany")?;
        assert_eq!(germany.name, "Germany");
        assert!((germany.centroid.lat - 51.13).abs() < 0.5);
        assert!((germany.centroid.lon - 10.29).abs() < 0.5);
        assert!(germany.path.starts_with('M'));
        assert!(germany.path.ends_with('Z'));
        let fibonacci = basemap.find(*b"ZZ");
        assert!(fibonacci.is_none());
        Ok(())
    }

    #[test]
    fn malformed_basemap_lines_are_reported() {
        assert!(matches!(
            parse_basemap("DE|Germany\n"),
            Err(MapDataError::Malformed { line: 1, .. })
        ));
        assert!(matches!(
            parse_basemap("DEU|Germany|0 0 10 0 0 10"),
            Err(MapDataError::Malformed { line: 1, .. })
        ));
        assert!(matches!(
            parse_basemap("DE|Germany|0 0 x 10 0 10"),
            Err(MapDataError::Coordinate { line: 1, .. })
        ));
        let parsed = parse_basemap("# comment\nDE|Germany|0 0 10 0 0 10\n");
        assert!(parsed.as_ref().is_ok_and(|b| b.len() == 1));
    }

    #[test]
    fn arc_geometry_bows_north_and_keeps_its_endpoints() {
        let from = MapPoint { x: 100.0, y: 200.0 };
        let to = MapPoint { x: 300.0, y: 200.0 };
        let control = arc_control(from, to, ARC_CURVATURE);
        assert!((control.x - 200.0).abs() < 1e-6);
        assert!(control.y < 200.0, "arc bows toward the top");
        assert!(control.y >= 0.0);
        let path = arc_path(from, to);
        assert!(path.starts_with("M 100.0 200.0 Q 200.0 "));
        assert!(path.ends_with(" 300.0 200.0"));
        let same = arc_path(from, from);
        assert!(same.starts_with("M 100.0 200.0 Q"));
        assert!(!same.contains("NaN"));
    }

    #[test]
    fn widths_and_radii_grow_with_connection_count() {
        let low = arc_width(1, 100);
        let high = arc_width(100, 100);
        assert!(low >= ARC_MIN_WIDTH);
        assert!((high - ARC_MAX_WIDTH).abs() < 1e-9);
        assert!(high > low);
        assert!(arc_width(0, 0) >= ARC_MIN_WIDTH);
        assert!(marker_radius(100, 100) > marker_radius(1, 100));
        assert!(marker_radius(100, 100) <= MARKER_MAX_RADIUS);
    }

    fn event(code: Option<[u8; 2]>, verdict: Verdict) -> R<ConnectionEvent> {
        Ok(ConnectionEvent {
            seq: 1,
            row: EventRow {
                process: None,
                host: None,
                ip: "93.184.216.34".parse()?,
                port: Port(443),
                protocol: Protocol::Tcp,
                verdict,
                timestamp_nanos: 0,
            },
            facts: RowFacts {
                decided_by: DecidedBy::Rule,
                incoming: false,
                country: code,
            },
            rule: None,
        })
    }

    #[test]
    fn traffic_aggregates_by_country_and_marks_denied() -> R {
        let events = vec![
            event(Some(*b"DE"), Verdict::Allow)?,
            event(Some(*b"DE"), Verdict::Deny)?,
            event(Some(*b"US"), Verdict::Allow)?,
            event(Some(*b"US"), Verdict::Allow)?,
            event(Some(*b"US"), Verdict::Allow)?,
            event(None, Verdict::Allow)?,
        ];
        let traffic = country_traffic(&events);
        assert_eq!(
            traffic,
            vec![
                CountryTraffic {
                    code: *b"US",
                    total: 3,
                    denied: 0
                },
                CountryTraffic {
                    code: *b"DE",
                    total: 2,
                    denied: 1
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn view_model_places_markers_and_draws_red_arcs_for_denied() -> R {
        let basemap = bundled_basemap();
        let events = vec![
            event(Some(*b"DE"), Verdict::Allow)?,
            event(Some(*b"DE"), Verdict::Deny)?,
            event(Some(*b"US"), Verdict::Allow)?,
        ];
        let home = GeoPoint::new(52.5, 13.5);
        let vm = build_map(
            &events,
            basemap,
            &CountryAvailability::Available,
            home,
            false,
        );
        assert_eq!(vm.status, MapStatus::Ready);
        assert_eq!(vm.destinations.len(), 2);
        assert_eq!(vm.total_located, 3);
        assert_eq!(vm.denied_located, 1);
        assert_eq!(vm.arcs.len(), 2);
        assert!(vm.home.is_some());
        assert!(vm.arcs_hint.is_none());
        assert!(vm.unmapped_note().is_none());
        let germany = vm
            .destinations
            .iter()
            .find(|d| d.code == "DE")
            .ok_or("Germany marker")?;
        assert_eq!(germany.name, "Germany");
        assert_eq!(germany.label, "Germany · 2");
        assert!(germany.radius > 0.0);
        let german_arc = vm.arcs.iter().find(|a| a.code == "DE").ok_or("arc")?;
        assert!(german_arc.denied, "denied connections paint red");
        let us_arc = vm.arcs.iter().find(|a| a.code == "US").ok_or("arc")?;
        assert!(!us_arc.denied);
        Ok(())
    }

    #[test]
    fn view_model_without_home_has_markers_and_a_hint() -> R {
        let basemap = bundled_basemap();
        let events = vec![event(Some(*b"FR"), Verdict::Allow)?];
        let vm = build_map(
            &events,
            basemap,
            &CountryAvailability::Available,
            None,
            false,
        );
        assert_eq!(vm.status, MapStatus::Ready);
        assert_eq!(vm.destinations.len(), 1);
        assert_eq!(vm.arcs.len(), 0);
        assert_eq!(vm.arcs_hint.as_deref(), Some(HOME_HINT));
        Ok(())
    }

    #[test]
    fn view_model_explains_missing_geoip_and_empty_data() -> R {
        let basemap = bundled_basemap();
        let events = vec![event(Some(*b"DE"), Verdict::Allow)?];
        let unavailable = build_map(
            &events,
            basemap,
            &CountryAvailability::Disabled(CountryUnavailable::FeatureDisabled),
            None,
            false,
        );
        assert!(matches!(
            unavailable.status,
            MapStatus::CountryUnavailable(_)
        ));
        assert!(
            unavailable
                .banner()
                .is_some_and(|text| text.contains("geoip"))
        );
        assert_eq!(unavailable.destinations.len(), 0);
        let not_configured = build_map(
            &events,
            basemap,
            &CountryAvailability::Disabled(CountryUnavailable::NotConfigured),
            None,
            false,
        );
        assert!(
            not_configured
                .banner()
                .is_some_and(|text| text.contains("Settings")),
            "the message says where to fix the database path"
        );
        let empty = build_map(&[], basemap, &CountryAvailability::Available, None, false);
        assert_eq!(empty.status, MapStatus::Empty);
        assert!(empty.banner().is_some());
        assert_eq!(
            empty.arcs_hint.as_deref(),
            Some(HOME_HINT),
            "empty state still hints how to set a home location"
        );
        let home = GeoPoint::new(52.5, 13.5);
        let empty_with_home = build_map(&[], basemap, &CountryAvailability::Available, home, false);
        assert_eq!(empty_with_home.status, MapStatus::Empty);
        assert!(
            empty_with_home.arcs_hint.is_none(),
            "no home hint once a home pin is set"
        );
        let loading = build_map(&[], basemap, &CountryAvailability::Available, None, true);
        assert_eq!(loading.status, MapStatus::Loading);
        Ok(())
    }

    #[test]
    fn unmapped_country_codes_are_counted_and_noted() -> R {
        let basemap = bundled_basemap();
        let events = vec![
            event(Some(*b"DE"), Verdict::Allow)?,
            event(Some(*b"ZZ"), Verdict::Allow)?,
            event(Some(*b"A1"), Verdict::Deny)?,
        ];
        let vm = build_map(
            &events,
            basemap,
            &CountryAvailability::Available,
            None,
            false,
        );
        assert_eq!(vm.status, MapStatus::Ready);
        assert_eq!(vm.destinations.len(), 1);
        assert_eq!(vm.total_located, 1, "only placed connections are located");
        assert_eq!(vm.unmapped, 2, "pseudo-codes with no basemap shape");
        assert_eq!(
            vm.unmapped_note().as_deref(),
            Some(
                "2 connections could not be placed: unknown or unmapped country (no basemap shape for the GeoIP code)."
            )
        );
        let only_unmapped = build_map(
            &[event(Some(*b"ZZ"), Verdict::Allow)?],
            basemap,
            &CountryAvailability::Available,
            None,
            false,
        );
        assert_eq!(only_unmapped.status, MapStatus::Empty);
        assert_eq!(only_unmapped.unmapped, 1);
        assert!(
            only_unmapped
                .unmapped_note()
                .as_deref()
                .is_some_and(|note| note.starts_with("1 connection could not be placed"))
        );
        Ok(())
    }
}
