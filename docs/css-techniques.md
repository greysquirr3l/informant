# CSS techniques verified in sparklemotion document mode (T03)

Method: every fixture under `docs/css-spike/` was rendered offscreen by sparklemotion (`HtmlDocument`, features `document` + `raster-effects`, gpui-pre 0.3.15, wgpu headless renderer, injected clock) via the scratch crate `/home/ncampbell/memtest/css_spike` (`examples/shot.rs`: `shot <html> <WxH> <prefix> [--times ms,..] [--act ..] [--css sel@prop] [--bench N --remove SEL]`). Verdicts come from the PNGs and computed styles, not from the walkthroughs. Source walkthroughs are in `~/Projects/other/ania-kubow-walkthroughs/walkthroughs/`. Every animated fixture carries a `prefers-reduced-motion` block.

## Cross-cutting findings

- **`prefers-reduced-motion` never matches in a real window.** `document/media.rs` builds `MediaFeatures` with `..default()`, so motion is always `no-preference`. Informant must detect the preference itself and add a class (`body.reduce-motion`) with mirrored CSS. Verified: `13-hygiene-reduce.png` (class path works; the `@media` path is kept only as documentation).
- `scrollbar-gutter` is dropped by the parser (computed value empty; no gutter in `13-hygiene.png`). Not supported.
- Popover state, `:focus-visible`, `:focus-within` work through the shim (set via `set_state` in the harness; not exercised with a real keyboard in this spike).
- Spread-only `box-shadow` rings on a circle are drawn as rounded squares (see 08).
- CSS counters and `mask-size` animation do not work (see 11, splash).

## Technique table

| # | Technique (walkthrough) | The one allowed Informant location | Verdict | Evidence | Fallback chosen |
|---|---|---|---|---|---|
| 01 | M3 connected button group (2026-11-23) | Mode switcher Alert/Silent/Deny; group-by App/Domain/Country | VERIFIED | `css-spike/01-connected-button-group.png` (`:has(:checked)`, per-corner radii) | none needed |
| 02 | M3 split button + popover + anchor (2026-10-28) | Prompt "Allow v" / "Deny v" duration menu | VERIFIED | `02-split-open-0500ms.png`; computed `.menu` top 230px / left 280.5px = anchor(bottom)/anchor(left); chevron rotated via `:has(+ :popover-open)`. Opened via API `show_popover`; the real `popovertarget` click path was NOT exercised | if a click path fails: absolutely positioned menu or native GPUI deferred+anchored menu (not tested) |
| 03 | M3 toggle switch with `:has()` (2026-11-10) | Rule enabled toggle | VERIFIED | `03-toggle-has.png` | none |
| 04 | SVG-dash checkbox (2026-11-25) | Multi-select in rules list | VERIFIED (static states; dash animation not frame-inspected) | `04-svg-dash-checkbox.png` | none |
| 05 | Floating label + focus underline (2026-11-17) | Rule editor fields and search box | VERIFIED (focused preview state) | `05-floating-label-input.png`; focus-within in `13-hygiene.png` | none |
| 06 | Layered lighting shadows (2026-10-14) | The two primary prompt buttons only | VERIFIED | `06-layered-shadow-buttons.png` | none |
| 07 | FAB menu, `@starting-style` + allow-discrete (2026-10-27) | Rules view "New rule / Import / New blocklist" | VERIFIED | `07-fab-dynamic-0120ms.png` (staggered fade mid-flight), `-0800ms.png` (settled), class added dynamically | none |
| 08 | Pulsing dot (2026-08-27) | Live daemon-connection badge | VERIFIED-WITH-FALLBACK | `08-pulsing-dot-0700ms.png` shows the spread ring as a rounded square (defect); `08b-pulse-0500ms.png`: variant F (`::after`, scale + opacity) is a correct circle; E (blur+spread) acceptable | use variant F |
| 09 | Gemini thinking bar (2026-11-04) | "Connecting to daemon" bar | VERIFIED | `09-thinking-bar-*ms.png` gradient moves | none |
| 10 | Shimmer skeleton (2026-08-21) | First load of the connection list | VERIFIED | `10-shimmer-skeleton-*ms.png` | none |
| 11 | `@property` number counter (2026-08-06) | Stats tiles | NOT-SUPPORTED | `11-property-counter-*ms.png`: only "%" renders, `counter()` content is empty (matrix: CSS counters parsed-but-ignored) | write the number as text from Rust (`set_text`), optionally tween from Rust; no CSS counter |
| 12 | `color-mix()` tints (2026-12-16 / 2026-07-21) | Theme tints (allow green / deny red from one accent) | VERIFIED | `12-color-mix-a.png`, `12-color-mix-b.png` | none |
| 13a | `accent-color` | Native-looking checkbox/radio everywhere | VERIFIED (checkbox, radio; range slider stays blue) | `13-hygiene.png` | none |
| 13b | `:focus-visible` / `:focus-within` | Everywhere (hygiene) | VERIFIED via shim | `13-hygiene.png` | none |
| 13c | `scrollbar-gutter` | Everywhere (hygiene) | NOT-SUPPORTED | computed value empty; `13-hygiene.png` no reserved gutter | fixed `padding-inline-end` on scrollers |
| 13d | `prefers-reduced-motion` | Everywhere (hygiene) | VERIFIED-WITH-FALLBACK | `@media` never matches in a window; class fallback in `13-hygiene-reduce.png` | `body.reduce-motion` class set by Informant |
| 14-17 | Splash zoom (2026-12-15) | Monitor cold start only | SHIPPED as alpha cutout with hold-then-zoom reveal (T19, 2026-12-21) | `assets/splash-curtain.svg` (Noto Sans Black, OFL 1.1) + native GPUI path in `src/adapters/primary/gui/splash.rs`; `raster-effects` off; see "Splash decision" | none |

## NOT USED (keep the UI restrained)

Holographic foil, metaballs, 3D carousel ring, confetti, neon glow, aurora text, parallax sparkles, ambient glow (Spotify-style), cinematic clip-path reveals, backdrop-filter blur (Android-style), any scroll-driven decoration, and every effect not in the table above. Any new technique needs a row here first.

## Splash decision

T03 fixtures: `14-splash-rung1-multiply.html` (rung 1: `mix-blend-mode: multiply`, isolated stage, `scale` 1 -> 60 over 1.1 s ease-in), `15-splash-rung2-mask.html` (rung 2: luminance `mask-image`, same scale), `17-splash-rung2b-mask-size.html` (rung 2 variant: animate `mask-size` instead of transform), `16-mask-probe.html` (mask capability probe). Underlay is a monitor-like app UI inside the stage.

T03 findings (kept for the record):

- **transform-origin must lie in a letter stroke, not in a counter.** Multiply makes the letters holes; the counter of the "O" stays black, so zooming into it fills the screen with black. Origin used: the O's left stroke (36.56 % / 49.9 % rung 1; 33.95 % rung 2 outline). The shipped cutout uses the O's left stroke centre (design `(341.79, -0.13)`, half-stroke `13.195` design units; 34.18 % of window width).
- The stage needs its own background: the page background is not part of the isolated group, so multiply against it gives white letters. (Irrelevant to the shipped cutout, which has no stage/background dependency.)
- SVG `<text>` inside a mask draws nothing (`16-mask-probe.png` c); glyph outlines as `<path>` work (a, b). Luminance and alpha masks work at scale 1.
- Rung 1 pixels correct at every sampled time (`css-spike/s1-0000ms.png` kept; letters are holes onto the UI; frames at 200-1100 ms were inspected and the final frame shows the full UI, then deleted to keep the directory small).
- Rung 2 with `scale`: correct only until about scale 4 (at 1280x800, between 192 and 208 ms), then the whole sheet becomes solid black (raster refused for exceeding the pixel cap, painter falls back to an unmasked sheet). Animating `mask-size` (17) does not animate at all.

Measurements (headless, CPU only: wall time of `window.refresh()` + `run_until_parked()` per 16.7 ms-stepped frame, 80 frames, release build; RSS from `/proc/self/smaps_rollup`; GPU upload and compositor not included):

| Rung | Resolution | p50 ms | p95 ms | max ms | RSS delta after 80 frames | RSS delta after sheet removed (+2 s) | Pixels |
|---|---|---|---|---|---|---|---|
| 1 multiply | 1280x800 | 14.6 | 15.8 | 16.6 | +98 MB | +100 MB (raster cache keeps 16 entries / 62 MiB) | correct |
| 1 multiply | 2560x1440 | 43.9 | 47.9 | 51.5 | +137 MB | +139 MB (56 MiB cached) | correct |
| 2 mask + scale | 1280x800 | 0.33 (refused, plain black sheet) | 78.8 | 230 | +93 MB, peak +195 MB | +93 MB | WRONG after scale ~4 |
| 2 mask + scale | 2560x1440 | 0.41 (refused) | 94.4 | 285 | +94 MB, peak +255 MB | +94 MB | WRONG after scale ~4 (earlier, by pixel count) |
| control (no sheet) | both | 0.24 / 0.35 | 0.31 / 0.43 | - | ~0 | ~0 | - |

Not done: a live Wayland measurement (my `hyprctl` dispatch calls failed because this Hyprland 0.57 uses Lua dispatch syntax; the `live` binary in the scratch crate is ready). The headless numbers exclude GPU texture upload of a full-window raster each frame, so real cost is at least these figures. The sparklemotion `raster_layer_ms` counter read about twice the wall time and is not used.

**T03 decision (dated history): REMOVE the splash.** Rung 1 is correct and just inside 16 ms at 1280x800 (p95 15.8) but costs 44 ms at 2560x1440, and the painter keeps a ~60 MiB raster cache (RSS +100 MB) after the sheet leaves the DOM, which violates "no RSS growth after removal". Rung 2 is broken (black sheet beyond 4x, 80-290 ms spikes). Per the product decision, no substitute animation. Reopen only if sparklemotion gains (a) a raster cache release hook and (b) a GPU blend path, or if the splash can run in its own throwaway `HtmlDocument`/window whose painter is dropped afterwards (untested).

### T19: live failure of blend/zoom and the shipped alpha cutout

Live measurement of the blend/zoom overlay on the shared Wayland session (old rung 1, instrumented release binary, window tiled by Hyprland to 952x805 logical at scale factor 2 = 1904x1610 physical): 8 animation frames over ~1.22 s, render interval p50 **170.3 ms**, p95 181.4 ms, max 218.3 ms (~6 fps); raster cache **61.3 MB** (9 images, 5 entries, 0 hits); per-frame black coverage **75.2 -> 39.3 -> 50.9 -> 28.2 -> 13.4 -> 0 -> 0 -> 0 %** (non-monotonic re-darkening at 341 -> 512 ms); dismissal timer fired at 1416.7 ms. The flicker was dropped ~6 fps frames and abrupt sparse zoom, not a compositing failure: each frame was fully blended, but sparklemotion CPU-rasterises the full-window blend+transform group on every frame. Headless old blend: 1100x900 sf=1 p50 34.4-35.9 ms, p95 44.2-46.9 ms, cached max 60.4 MiB, RSS +93-97 MB kept after removal; physical 2880x1920 (1440x960 sf=2) p50 220 ms, cached 63.3 MiB, RSS +151 MB. The RSS is not freeable through the public API: `RasterCache` (64 MiB / 512 entries) has no drop hook calling `window.drop_image` for cached entries.

**Shipped technique (T19):** one alpha-cutout layer, no blending, no raster effects.

- `assets/splash-curtain.svg` (4.8 KB; generated from **Noto Sans Black** v2.015, Copyright 2022 The Noto Project Authors, **SIL Open Font License 1.1**, licence text in `assets/splash-curtain.OFL.txt`). The single path combines a full-bleed black rectangle with the "INFORMANT" glyph outlines under `fill-rule="evenodd"`: glyph ink (outer contours minus counters by parity) is transparent, so the live monitor UI shows through the letters, and the counters stay black. Design coordinates: x 0..1000 maps to window width, y 0 is vertical centre, 130 design units = 13vw type.
- `src/adapters/primary/gui/splash.rs` paints that path as one native GPUI path (`PathBuilder` + `Window::paint_path`, even-odd fill) and applies a plain scale around the O's left stroke. `required_scale(width, height)` keeps the end scale resolution-independent (1.06 margin; 58 at 1420x805, 63 at 1100x900, 71 at 702x805). The overlay is painted from the very first frame at scale 1 (the full curtain with the word cut out; no app flash precedes it) and held there while startup settles: the hold clock starts on the first `cx.on_next_frame` after the first render, and ends when the shell's first data load has finished (history page loaded or an error state reached) after a 300 ms minimum floor, or at a 2500 ms maximum cap, or immediately on a click or key. The zoom then runs for 1.1 s from scale 1 to `required_scale` with CSS ease-in `cubic-bezier(0.42, 0, 1, 1)`; its clock starts when the hold ends. The overlay is removed only when the zoom reaches its end scale, or when a click or key during the zoom jumps straight to the end. Both clocks are wall-clock elapsed time driven by per-frame invalidation (`cx.notify` from the next-frame callback); there is no `with_animation` animation and no construction-time timer. The decision stays one boolean: `should_show_splash(SplashPreference { reduced_motion, splash_enabled, deep_link })` in `monitor/mod.rs::run_monitor_at`. `splash_enabled` is the shared T33 setting: `monitor/mod.rs::splash_enabled` resolves `config_file::default_path`, builds `ConfigFile::new(path)`, calls the shared `ConfigFile::load_settings()` (`SettingsStore`) and reads `Settings.splash`; there is no private splash config reader, and `reduce_motion` comes from the same shared settings path via `detect_reduced_motion`.
- **Why native GPUI and not an HTML/CSS overlay:** sparklemotion classifies every non-identity stacking-context transform as `Raster` (`domain/classifier.rs`); with `raster-effects` disabled the painter approximates by dropping the transform (no zoom at all), and with it enabled the CPU raster group and retained cache return. The cutout therefore lives in the shell render tree, and the monitor document is unchanged. `raster-effects` is not enabled in `Cargo.toml` (sparklemotion features = `["document"]`); no crate in Informant needed it. `rayon` and `tiny-skia` still appear transitively through `document`'s `resvg`/`usvg` inline-SVG stack, unchanged from the base tree; the splash path uses none of them and creates no raster cache entry.
- No `mix-blend-mode`, mask, filter, backdrop-filter, shadow, rounded/path clip or raster image is involved.

Cutout measurements (headless, **debug (unoptimized) test build**, 66 frames at 16.667 ms step, scale factor 1 unless noted; wall = `window.refresh()` + `run_until_parked()`; RSS and thread count from `/proc/self/smaps_rollup` and `/proc/self/status` of the test process at start / peak / after the post-removal frame):

| Viewport | SF | Splash | Frames | Wall p50 / p95 / max (ms) | Black coverage | RSS start -> peak -> end (kB) | Threads |
|---|---|---|---|---|---|---|---|
| 1100x900 | 1 | on | 66 | 10.32 / 13.45 / 14.62 | 94.352 -> 94.025 -> 90.018 -> 82.470 -> 69.609 -> 60.866 -> 50.684 -> 47.451 -> 27.137 -> 14.928 -> 1.278 -> 0.000 % | 351,760 -> 358,980 -> 359,364 | 11 -> 11 |
| 952x805 | 2 | on | 66 | 21.76 / 30.22 / 48.90 | 94.580 -> 94.310 -> 90.430 -> 83.182 -> 70.689 -> 62.199 -> 49.974 -> 47.381 -> 27.063 -> 14.857 -> 1.254 -> 0.000 % | 350,380 -> 365,804 -> 366,112 | 11 -> 11 |
| 1100x900 | 1 | off (baseline) | 4 | 11.75 / 13.97 / 13.97 | 0.000 % | 351,300 -> 358,532 -> 358,916 | 11 -> 11 |

All frames in all runs: `raster_us = 0`, `cached_bytes = 0`, `cached_rasters = 0`, `raster_images = 0`, `raster_hits = 0` (no raster cache entry is created). The debug-build wall figures are unoptimized and are a pessimistic CPU-path bound, not a release or live measurement; the 1100x900 run is inside a 16.67 ms frame, the 952x805 @2x run is not (48.9 ms max in debug). RSS is whole-process test RSS (includes the headless wgpu harness ~351 MB); start -> end rises by ~7.6 MB at 1100x900 and ~15.7 MB at 952x805, with no raster cache bytes retained; threads stay at 11. These timings and coverage captures predate the hold-then-zoom reveal and remain debug-build, headless figures; the reveal itself has since been measured live in a release build (see **Live status** below and `docs/performance.md`).

Frame evidence (headless debug-build captures, not committed to the repository): the very first rendered frame already shows the curtain (black 94.35 %, UI visible only through the letter holes; no UI-only frame precedes it). Black coverage falls monotonically: 94.35 -> 94.03 -> 90.02 -> 82.47 -> 69.61 -> 60.87 -> 50.68 -> 47.45 -> 27.14 -> 14.93 -> 1.28 -> 0.00 % by 1067 ms; 952x805 sf=2 follows the same curve (94.58 -> ... -> 0.00 %). No frame shows an unblended/half-composited sheet, and the post-removal frame equals a `--no-splash` baseline (RGB difference confined to the 10x10 px live-dot pulse, max channel delta 4/255; 0 everywhere else). Painter raster counters stay 0 bytes, 0 rasters, 0 raster images, 0 hits across every frame.

**Live status:** the headless captures above are debug-build and predate the reveal, and no release-build headless timing was obtained (the release LTO test link was canceled under machine load), so the cutout flicker claim still rests on those captures: a curtain frame from the first refresh, monotonic coverage through the zoom, zero raster work, and a post-removal frame equal to the no-splash baseline. The earlier live blend/zoom run (~18:20) predates the cutout and is superseded. The hold-then-zoom reveal has since been measured live: a release build (`lto = "fat"`, `opt-level = 3`, `codegen-units = 1`) traced its own per-frame events in a real Hyprland window tiled at 749x805 on eDP-1 2880x1920 at 120 Hz, scale 2, with no agent running and no synthetic input. Over 3 splash runs the overlay painted on every frame it was active (40 of 40, 39 of 39, 40 of 40), the curtain was on screen 17.0-42.4 ms before the recorder observed the window in `hyprctl clients`, the hold ended at its 300 ms floor (325.6-376.3 ms, because the first data load settled within 28.3-110.7 ms of the first on-screen frame), and the zoom ran 1065.7-1093.0 ms against the designed 1.1 s. Frame pacing is unchanged by the reveal: zoom intervals p50 36.7-37.4 ms against 36.5-36.6 ms in the two no-splash baselines, and every interval in every run exceeded both 16.7 ms and 8.4 ms, so the 120 Hz / 8.3 ms budget is not claimed. Full conditions, the per-run table and the limits of this run are in `docs/performance.md`.

Sparklemotion patch proposal (not applied; sparklemotion checkout untouched):

1. **Native transforms without CPU raster:** handle a non-identity `PushStackingContext` transform natively in the painter (scale/translate the already-transformed path/quad geometry or use a GPU layer transform) instead of `RasterReason::Transform`; without a raster port the painter currently ignores the transform (`paint/painter.rs` PushStackingContext branch). That would let a vector cutout scale in HTML/CSS with no raster cache.
2. **Raster cache release hook:** expose `HtmlDocument::clear_raster_cache(&mut Window)` (or release on document replacement/drop) calling `window.drop_image` for cached and retired `RasterCache` entries; today `begin_frame` only retires images and the cache retains up to 64 MiB / 512 entries after a document changes or is dropped.
3. Optional: a `DocumentEvent::AnimationFinished` (or `animationend` dispatch) so a shell can remove an animated element without a timer + grace.

## Hybrid list (native `uniform_list` in a `<gpui-view>`)

NOT RUN in this spike. Evidence from sparklemotion's own tests only (`slots_*` in `document/slots_tests.rs`: slot laid out by CSS grid, same-frame resize, click/focus reach the view, not the document; `docs/architecture.md` "Native views in slots"). A 50k-row `uniform_list` inside a slot has not been executed by Informant. Recommendation until tested: native list in a slot, with the T-list task owning a small test (scroll wheel, click focus, resize) before committing.

## Headless harness (from sparklemotion's `tests/document_idle.rs`; compiled pattern, not re-run as a separate Informant test)

Dev-dependencies: `gpui = { package = "gpui-pre", version = "=0.3.15", features = ["test-support"] }`, `gpui_platform = { package = "gpui-pre-platform", version = "=0.3.15", features = ["font-kit","wayland","test-support"] }`, `gpui_wgpu = { package = "gpui-pre-wgpu", version = "=0.3.15" }`, `image` (png). The same stack compiles and renders PNGs in the scratch crate (`examples/shot.rs`, run successfully: `smoke.png`).

```rust
let text: Arc<dyn gpui::PlatformTextSystem> = Arc::new(gpui_wgpu::CosmicTextSystem::new("IBM Plex Sans"));
let mut cx = HeadlessAppContext::with_platform(text, Arc::new(()), gpui_platform::current_headless_renderer);
let page = cx.update(|cx| HtmlDocument::new(HTML, CSS, cx)).unwrap();
let page = cx.update(|cx| cx.new(|_| page));
let window = cx.open_window(size(px(800.), px(600.)), move |_, cx| cx.new(|_| Shell { page })).unwrap();
let h: AnyWindowHandle = window.into();
cx.simulate_window_scale_factor_change(h, 1.0);
cx.update_window(h, |_, w, _| w.refresh()).unwrap();
cx.run_until_parked();
cx.advance_clock(Duration::from_millis(16));          // animations
let img = cx.capture_screenshot(h).unwrap();          // RgbaImage; assert on pixels
```

Asserting on painted TEXT as glyphs was not done: the working approach in this spike asserts on pixels (`capture_screenshot`) and on computed style / DOM text through `DocumentHandle::read(..)`.

## Addendum: search, filtering, paging controls (fixtures 20-22)

Rendered with the same `shot` harness. File numbers 20-22 (17 is already the splash mask-size variant). No decorative effects; transitions limited to width and colour, with `body.reduce-motion` and `@media` blocks in every fixture.

| Family | Only allowed location | Verdict | Evidence | Rust-driven (class/attr) vs pure CSS |
|---|---|---|---|---|
| Compact search (36 px bar, icon, token chips, clear button, focus ring, suggestions, icon-only expand) | Monitor header | VERIFIED-WITH-FALLBACK | `css-spike/20-search-default.png`, `20-search-focus.png`, `20-search-suggest-0300ms.png`, `20-search-collapsed-focus-0400ms.png` | Clear (x) via `:has(.chip)` works in pure CSS; for typed text without chips Rust must set `.has-text` (`:placeholder-shown` is unsupported). `:focus-within` ring and width expansion on focus are pure CSS (shim). Chips and suggestions are rendered by Rust. |
| Filter chips, select-style menu, quick filters, active-filter summary | Connections view and Rules view | VERIFIED-WITH-FALLBACK | `21-filters-default.png`, `21-filters-menu-0300ms.png` | Selected state is `aria-pressed` toggled by Rust; count badges are text. Menu is popover + anchor (as technique 02), opened by `popovertarget` or `show_popover`. Edge fade via `mask-image: linear-gradient` works. |
| Pager (first/prev/next/last, numbered pages with ellipsis, page-size, summary, load-more, section tabs) | History and Rules tables | VERIFIED-WITH-FALLBACK | `22-pager-800.png`, `22-pager-400.png` | `@media (max-width: 520px)` works against the window width (computed `display` flips flex -> none at 400 px), so wide/narrow needs no Rust class. Disabled ends use the `disabled` attribute (Rust). Numbered pages and "Page N of M" are text from Rust. |

Defects found that shape the fallbacks:
- `anchor-name` must be unique per anchor: two elements sharing a name anchored the menu to the last one (menu appeared under the wrong field).
- `scrollbar-width: none` is ignored. An `overflow-x: auto` row shows an overlay scrollbar drawn over the chips, and over an open popover too (see `20-search-suggest-0300ms.png`, `21-filters-default.png`). Fallback: `overflow: hidden` on the chip row and let Rust collapse extra chips into a "+N" chip; for quick filters use `overflow: hidden` plus the fade mask and Rust-driven scroll buttons, or accept the scrollbar.
- Not built or not verified: a gliding tab pill (tabs use a static selected style; gliding via anchor positioning untested), a real `<select>` element for page size (use the verified popover menu instead), keyboard Tab order and Enter/Space activation (headless harness has no key simulation here), and the `popovertarget` click path.

Recommended HTML (small, semantic):

```html
<search class="sb"><svg><use href="#mg"/></svg>
  <div class="chips"><span class="chip">app:firefox<button aria-label="Remove app:firefox">x</button></span></div>
  <input type="text" placeholder="Search connections"><button class="clear" aria-label="Clear">x</button></search>

<div role="group" aria-label="Filter connections">
  <button aria-pressed="true">All <span class="n">4,812</span></button>
  <button aria-pressed="false">Denied <span class="n">212</span></button></div>

<nav aria-label="Pagination">
  <button aria-label="Previous page" disabled>&lt;</button>
  <button aria-current="page">3</button> <span>Page 3 of 48</span>
  <button aria-label="Next page">&gt;</button></nav>
```

Keyboard: all controls are real `<button>`/`<input>`, so they sit in natural tab order; `:focus-visible` rings verified via the shim. Enter/Space/Escape (close popover) behaviour is sparklemotion's and was not re-tested. Never add glow, blur or motion beyond width/colour transitions to these controls (see NOT USED).

## Settings window (T33)

`assets/css/settings.css` introduces no new technique: it only lays out the verified families from rows 01 (connected button group for Mode/Theme/Reduced motion/Blocklist cadence), 03 (toggle switch for the splash), 05 (floating-label field for the GeoIP path and numeric limits) and 13a/b (accent colour and focus ring), plus the existing `.btn` actions. No animations or transitions are added there, so the shared reduced-motion rules in `components.css` stay sufficient.
