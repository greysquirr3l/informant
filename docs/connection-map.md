# Connection map

The monitor's **Map** tab shows where connections go on a world map drawn
entirely from a bundled offline basemap. It never uses Mapbox, Google, Apple,
Bing or any keyed tile service, and it makes no network requests.

## Data source and licence

- **Source:** [Natural Earth](https://www.naturalearthdata.com/) 1:110m
  Admin 0 Countries, from the public-domain
  [natural-earth-vector](https://github.com/nvkelso/natural-earth-vector)
  repository:
  `https://raw.githubusercontent.com/nvkelso/natural-earth-vector/master/geojson/ne_110m_admin_0_countries.geojson`.
- **Licence:** Natural Earth data is in the public domain (see
  <https://www.naturalearthdata.com/about/terms-of-use/>). No attribution is
  required; the map footer still credits the source.
- **Embedded file:** `assets/map/world_map.txt` — **90,909 bytes** (~88.8 KiB),
  under the 400 KB budget enforced by `BASEMAP_MAX_BYTES` (409,600 bytes) and
  the `bundled_basemap_fits_the_budget_and_parses` test.
- **Contents:** 177 country features and 10,283 points. Two features have no
  ISO alpha-2 code in the source (Northern Cyprus, Somaliland) and carry the
  placeholder code `--`; they are drawn but never matched to traffic.
- **Format:** plain UTF-8 text. Comment lines start with `#` and document the
  source, licence and format. Each data line is `ISO2|Name|ring;ring`; every
  ring is a space-separated list of `lon10 lat10` integer pairs (tenths of a
  degree). Multi-polygon countries keep all rings separated by `;`.
- **Embedding:** `src/application/connection_map.rs` embeds the file with
  `include_str!` and parses it lazily through `bundled_basemap()`
  (`std::sync::LazyLock`), so the monitor pays the parse cost only when the
  Map tab is first opened. No runtime file read, download or cache is
  involved. Country outline paths and label centroids are derived from the
  bundled polygons at parse time.

### No network, no online tiles

The map path contains no HTTP client, tile URL or key. The footer in the tab
states: "Offline basemap: Natural Earth 1:110m Admin 0 Countries (public
domain). The map makes no network requests."

Online OSM raster/vector tiles (opt-in, off by default) are **not
implemented** in this task: no tile-server setting exists, so no code path
can fetch tiles. If online tiles are added later they need an explicit opt-in
setting, the "© OpenStreetMap contributors" attribution, a descriptive
User-Agent, caching and a warning in the UI that the map itself makes
connections.

## What the map shows

- **Placement** uses the existing optional `geoip` country lookup
  (`ConnectionEvent::facts.country` filled by `ConnectionsModel`). Events in
  the current monitor window are aggregated per country by `country_traffic`;
  `Deny` and `Reject` both count as denied. Each destination marker sits at
  the centroid of the country's largest ring in the bundled data and carries a
  label such as `Germany · 1,200`.
- **Without GeoIP** (feature not compiled in, database not configured, or an
  unusable database) the basemap is still painted with a banner that names
  the missing piece and where to fix it: rebuild with the `geoip` feature or
  set the database path in **Settings → GeoIP → Database path**.
- **No located events** shows the basemap, an empty-state message ("No located
  connections yet…") and, when a home pin is absent, the home-location hint
  below.
- **Home pin** comes from the manual settings keys `map.home_lat` and
  `map.home_lon` (see [Settings keys](#settings-keys)); it is never derived
  from an IP lookup. With a home pin, a quadratic arc connects home to each
  destination; the stroke width grows with the destination's connection count
  (1.2–6.0 view-box units, scaled by the square root of `count / max`), and
  arcs and dots are red (`--deny`) when any connection to that destination
  was denied. Allowed arcs use `--accent`; markers use `--allow`.
- **Without a home pin** markers are still placed (radius 3.0–7.0 units) and a
  hint tells the user to set the home location in **Settings → Map**; no arcs
  are drawn.
- **Unplaced connections** — a GeoIP country code with no basemap shape (such as
  the pseudo-codes `A1`, `A2`, `O1`, `AP`, `EU` or `ZZ`) is never invented as
  a marker. Those connections are excluded from the located tally, and when
  any exist the map footer states how many could not be placed and why: "N
  connections could not be placed: unknown or unmapped country (no basemap
  shape for the GeoIP code)."

### Projection and arc geometry

- Equirectangular projection in `src/application/connection_map.rs`:
  longitude -180…180 maps to x 0…1000 and latitude 90…-90 maps to y 0…500,
  clamped to the view box. The SVG view box is `0 0 1000 500`.
- Arcs are quadratic Béziers from the projected home point to the destination
  centroid. The control point sits above the chord midpoint by
  `ARC_CURVATURE × chord length` (0.22), clamped to y ≥ 0, so arcs bow
  northward.

### Countries, labels and controls

- Land is painted as plain SVG `<path>` elements (177 paths), arcs as
  `<path>`, markers and the home pin as `<circle>`. No raster images, masks,
  blend modes, filters or animation are used.
- Country labels and the "Home" label are plain HTML spans overlaid on the
  canvas and positioned by percentage; labels near the right edge flip to the
  left of their marker. HTML text is escaped.
- **No interactive controls were added:** there is no zoom, pan, hover
  tooltip, click/selection, or legend toggle. A static legend below the map
  names **Allowed** and **Denied** in text, with swatches using the same
  `--accent` and `--deny` tokens as the arcs, so the distinction is not
  colour-only. The map is display-only and every element is
  pointer-transparent except the normal tab/page scroll.

## Settings keys

The manual home pin is stored in `config.toml` under a new `[map]` table:

```toml
[map]
home_lat = 52.5
home_lon = 13.5
```

- `map.home_lat` — latitude in degrees, finite, -90..=90.
- `map.home_lon` — longitude in degrees, finite, -180..=180.
- Both keys must be set together; either key alone, a non-finite value or an
  out-of-range value is rejected/ignored and the home pin stays unset. Both
  are **unset by default**.
- They follow the full T33 settings registration path:
  `Settings`/`SettingsPatch` (`src/application/settings.rs`) →
  `SettingsDto`/`SettingsUpdateDto` with `#[serde(default)]`
  (`src/application/ipc.rs`) → `parse_settings_patch`
  (`src/application/ipc_parse.rs`) → `MapIn`/`load_settings_checked`/
  `save_settings` in `src/adapters/secondary/config_file/mod.rs` (sibling keys
  in `[map]` are preserved; the table is written only while both coordinates
  are set) → `Control::MapHomeLat`/`Control::MapHomeLon`, `Control::ALL`,
  `key()`, `SettingsFields` and the drift guard in
  `src/application/settings_view.rs` → the **Map** card in
  `src/adapters/primary/gui/settings/view.rs` with handlers in `window.rs`
  and selectors in `settings/tests.rs`.
- Because coordinates are `f64`, `Settings`, `SettingsPatch`, `SettingsDto`,
  `SettingsUpdateDto`, `Request`, `Response`, `SnapshotDto`, `Command` and
  `Lookup` keep `PartialEq` but no longer derive `Eq`.
- The monitor reads the home pin from the startup snapshot settings
  (`ShellState::apply_initial`) and reuses it for every map render while the
  window is open; edits made in the Settings window apply at the next monitor
  open (same startup-read behavior as `geoip.database`).

The drift guard enforces 15 config keys (`Control::ALL` has 15 entries):
`mode`, `resume_filtering_at`, `geoip.database`, `map.home_lat`,
`map.home_lon`, `splash`, `theme`, `reduce_motion`, `prompt_timeout_secs`,
`history_max_rows`, `history_max_age_days`, `blocklist.refresh`,
`sound_alerts`, `sound_events`, `sound_tone`.

## Cost control and measurements

Cost is paid only when the Map tab is opened:

- The basemap is parsed lazily on the first Map render (`LazyLock`).
- `assets/css/map.css` is inlined into the monitor document only when the
  Map tab is the active tab (`html::document`); other tabs do not ship the
  map stylesheet.
- The map view model and map section are built only while `ShellState.tab ==
  Tab::Map`; other tabs never aggregate map data or emit the 177 land paths.
- While a non-Connections tab is active, live event batches update the header
  summary in place and skip the throttled full-document re-render that only
  the Connections activity chart needs. The map therefore rebuilds when the
  tab is opened, when a tab switch occurs, or when the daemon state changes —
  not once per second under live traffic. `switch_tab` always re-renders
  with the current event window.
- Plain vector paths only: no blend modes, masks, filters, raster images or
  animations in `map.css`.

### Measurement probe

```bash
CARGO_TARGET_DIR=/home/ncampbell/memtest/target-t33 \
  cargo test --all-features map_tab_cost_probe -- --ignored --nocapture
```

The probe (`src/adapters/primary/gui/monitor/map.rs`, Linux-only because RSS
comes from `/proc/self/status`) renders a baseline Connections document and
the Map document in a 1100×900 headless window. Ranges below are across three
probe runs on the same machine with the **debug profile** and the **headless
software renderer** (timings vary with background load):

| Metric | Baseline Connections tab | Map tab | Difference |
| --- | --- | --- | --- |
| Embedded basemap | — | 90,909 bytes (177 countries, 10,283 points) | — |
| Monitor HTML bytes | 40,183 | 185,152 | +144,969 |
| Document build average (20 runs) | 0.016–0.021 ms | 0.045–0.068 ms | ~+0.03–0.05 ms |
| HTML parse (debug, headless) | 470–1,102 ms (`HtmlDocument::new`) | 366–505 ms (`set_html`) | map is not slower than baseline |
| Refresh frame average (30 frames) | 8.5–10.0 ms | 15.5–33.2 ms | +7–24 ms |
| Process RSS at start | 24.3–24.6 MB | — | — |
| RSS after basemap parse | — | 31.0–32.2 MB | +6.7–7.9 MB (allocator-retained parse scratch) |
| RSS after paint | 349.7–351.4 MB | 359.4–361.0 MB | +9.6–9.8 MB |

Caveats:

- These are debug-build, headless-renderer numbers: HTML parse and the
  software renderer dominate the baseline, and the 24 MB → 350 MB paint growth
  is the headless harness, not the map. The meaningful map deltas are the
  +145 KB of document HTML, ~+0.03–0.05 ms document build, +7–24 ms per
  headless frame, and +9.6–9.8 MB RSS after switching a painted document to
  the Map tab (including the parsed basemap). A release build and a live GPU
  window were not measured.
- The map does not add a per-frame animation or blend/mask raster cache; a
  frame is static SVG paths plus HTML labels.

## Tests

- `src/application/connection_map.rs`: known-point projection tests (including
  London), arc geometry and endpoints, width/radius monotonic scaling, basemap
  size budget (≤ 400 KB), parse validity and centroids, malformed-line errors,
  traffic aggregation with denied counts, view-model states (ready, with and
  without home, denied red arcs, empty, GeoIP unavailable, loading), the
  empty-state home hint appearing without a home pin and not with one, and
  unmapped GeoIP pseudo-codes counted with a footer note.
- `src/adapters/primary/gui/monitor/map.rs`: map section markup (177 land
  paths, arcs by width and deny class, markers, home pin, escaped labels, left
  edge flip, tally, footer), unavailable/empty states, markers without home
  drawing no arcs, the static Allowed/Denied legend markup, the unplaced
  connections footer note, and a headless paint test that opens the Map
  document in a 1100×900 window and asserts the painted labels and tally.
- `src/adapters/primary/gui/monitor/html.rs`: `Tab::Map` round trip, Map nav
  button, map section on the Map tab and map stylesheet inlined only there.
- `src/adapters/primary/gui/monitor/shell.rs`: home coordinate pairing and
  range validation.
- Settings path: settings/config/IPC/drift-guard tests updated with the two
  `map.home_*` keys (including a config round-trip that preserves sibling
  `[map]` keys and ignores invalid coordinate pairs, and Settings GUI selector
  and painted-label coverage).

## Known limitations

- Online OSM tiles are not implemented (no network, no tile setting).
- No zoom, pan, hover, tooltip, selection or label collision avoidance.
- Country coordinates are country centroids of the largest ring, not
  city-level locations; an island nation's largest ring may sit away from its
  capital, and no city GeoIP database is used.
- Connections whose GeoIP country code has no basemap shape are not placed on
  the map; they are excluded from the located tally and reported in the map
  footer instead.
- While the Map tab is open, new live events do not redraw the map until the
  tab is reopened or a daemon-state/redraw render occurs; events already in the
  monitor window are always included when the map renders.
- The home pin is read from the snapshot at monitor startup; changing it in
  Settings takes effect on the next monitor open.
- Performance figures come from the ignored headless debug probe above, not a
  live Wayland window or a release build.
