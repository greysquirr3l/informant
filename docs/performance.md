# Performance, memory and startup report (T26)

Base: commit `32116d9` in `/home/ncampbell/memtest/informant-t26` (T23 is not merged in this copy).
Host: CachyOS, Linux 7.3.9-2-cachyos x86_64, Hyprland/Wayland on eDP-1 2880x1920 at scale 2, 24 logical CPUs. Toolchain: rustc/cargo 1.100.1.
Final release profile: `opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `debug = "line-tables-only"`, default features `gui` + `tray`.
Final binary: `/home/ncampbell/memtest/target-t26/t26-probe/bin/informant-final` (sha256 `fd7c29d0db1d901a727964a2e2bb57668e679a58e45105e803a0eba1e4e78e56`), identical to `bin/informant-fat`.

All RSS figures are the `Rss:` line from `/proc/<pid>/smaps_rollup` (1 kB = 1 KiB). The MB column divides kB by 1000, matching the budget statement (15 MB = 15,000 kB, 25 MB = 25,000 kB, 110 MB = 110,000 kB). No debug-build number is quoted.

## Method and probe rig

The measurement scripts live outside the repo, in `/home/ncampbell/memtest/target-t26/t26-probe/`:

| Script | What it does |
|---|---|
| `agent_idle.py` | Starts a private `dbus-daemon` session bus, a fake notification daemon and `informant agent --socket <tmp>` in private `XDG_*` directories. Samples smaps_rollup, thread names, fds, per-mapping RSS and `/proc/<pid>/maps` GPU/Wayland libraries after a 10 s wait, then SIGTERMs the agent. |
| `ask_latency_run.py` | Sends N sequential `AskRule` gRPC calls over a private unix socket. The fake `org.freedesktop.Notifications` service records `NOTIFY <monotonic_ns>` when `Notify` is called and, after a configurable delay (10 ms here), emits `ActionInvoked` so the RPC completes. `visible_*` is send time to `Notify` receipt; `rpc_*` includes the fake 10 ms action delay. |
| `monitor_measure.py` | Seeds `history.sqlite3` with `make_history.py` (500 or 50,000 rows), starts the probe agent, launches `informant monitor --socket <ipc>` in the same private env plus the real Wayland display, and matches `hyprctl clients -j` by `pid` and app_id class `io.github.greysquirr3l.informant.monitor`. `mapped_ms` is launch to the window appearing in Hyprland (a first-paint proxy, not a pixel-commit probe). Samples smaps_rollup, thread names and fds every 2 s for 10 s, then every 5 s. |
| `close_return.py` | Opens the monitor the same way, records monitor and agent RSS/fds, closes the window through Hyprland (`closewindow`), then checks the monitor process exit code, `/proc` removal, leftover processes and the agent's RSS/fd delta. |
| `long_run.py` | Drives the agent for 1,950 s (32.5 min): Ping at 10 Hz with 20 synthetic events each (~200 events/s), AskRule at 5 Hz, and an IPC connection every 1.5 s that sends `subscribe_events`, `snapshot` and `list_rules`. Samples RSS/Pss/Anonymous/fds/threads and error counters every 30 s. |
| `make_history.py` | Creates a history SQLite database with the agent's schema and N seeded event rows over a time span. |
| `fake_notify.py` | Minimal D-Bus notification server that records `NOTIFY` timestamps and optionally invokes an action. |

Machine sharing caveat: the GUI polish worker was compiling/launching windows in a separate copy during part of the session. Measurements taken under load are flagged; the final numbers below were taken in a quiet window after the long runs ended. Window geometry is recorded because Hyprland tiling/scale changes the monitor's render-target and buffer footprint.

## Budget scorecard

| Budget | Target | Measured | Verdict |
|---|---|---|---|
| Agent idle RSS | <= 15 MB (15,000 kB) | 18,476 kB (18.5 MB) in the fresh quiet run; 19,288 kB (19.3 MB) when all binary pages were resident | **MISS** |
| Agent RSS after 24 h with history at cap | <= 25 MB | 24 h not run. Proxy: 18,476 kB (18.5 MB) idle with 500,000-row history; 32.5 min synthetic load peaked at 24,524 kB (VmHWM during warm-up), stayed flat, and finished at 11,928 kB after host page reclaim, with dhat live allocations flat | **NOT VERIFIED** (proxies pass under 25,000 kB) |
| AskRule to notification visible | <= 100 ms | 500 requests: visible cold 1.54 ms, warm p50 0.41 ms / p95 0.68 ms / p99 0.77 ms / max 0.86 ms | **PASS** (more than 100x margin) |
| Monitor cold start to first paint (no splash in the measured base; see the splash note below) | <= 400 ms | 500 rows: 322.3 / 328.9 / 481.5 ms (median 328.9; the cold run misses); 50k rows: 486.4 / 493.7 / 500.6 ms (median 493.7); churn runs 322-706 ms and one close-probe run 685 ms (500 rows); earlier 1414x805 run 366.3 ms (500 rows) / 667.2 ms (50k) | **MISS at 50k; borderline at 500** |
| Monitor RSS with 50k events | <= 110 MB (110,000 kB) | 702x805 geometry: 124,132 kB median with 50k (range 123,820-127,900), 120,296 kB median with 500 (119,200-120,408). Earlier 1414x805 geometry: 139,664 kB (50k) and 136,616 kB (500). Real-session run 305-313 MB | **MISS** |
| Window processes return all memory on close | all | Compositor close (`hl.dsp.window.close`) exits the monitor with code 0, `/proc` entry gone, no leftovers; 8 churn cycles all exit 0, agent fds delta 0, agent RSS +384 kB after cycle 0 then flat | **PASS** |
| Agent maps no libvulkan/libLLVM/libwayland | none | `gpu_wayland_libs: []` on idle and live long-run `/proc/<pid>/maps` | **PASS** |
| opensnitch-ui comparison | record both | opensnitch-ui baseline 192 MB (task baseline); Informant monitor 120.3-124.1 MB at 702x805 and 136.6-139.7 MB at 1414x805 in the probe rig, 305-313 MB in a real GPU session | recorded |

## Agent idle memory and the 15 MB gap

Fresh quiet-window measurement (`idle-final/result.json`) next to the earlier full-resident measurement (`idle-fat/result.json`; the difference is clean binary pages reclaimed after an earlier compile on the same host):

| Quantity | Fresh quiet run | Full-resident run |
|---|---|---|
| RSS | 18,476 kB (18.5 MB) | 19,288 kB (19.3 MB) |
| Pss | 13,860 kB | 15,995 kB |
| Anonymous | 2,172 kB | 2,176 kB |
| Threads | 4 | 4 |
| fds | 18 | 18 |
| Binary mapping RSS (282,174,440-byte file) | 14,024 kB | 14,880 kB |
| Shared library RSS | 3,680 kB | 3,632 kB (`libc` 1,860; `libfreetype` 152; `libfontconfig` 172; `libz` 168; `libpng` 144; `libm` 148; `libexpat` 112; `libxkbcommon` 96; `libgcc_s` 104; loader/others) |
| Anon + heap + stack | 740 kB (`[anon]` 348, `[heap]` 288, `[stack]` 88) | 744 kB (`[anon]` 352, `[heap]` 284, `[stack]` 92) |
| Other file | 32 kB (`ld.so.cache`) | 32 kB (`ld.so.cache`) |

Binary segments for the fat build: text `r-xp` 10,472 kB resident of 33,632 kB virtual; rodata/relro `r--p` 4,568 kB of 9,872 kB; data `rw-p` 40 kB. The binary's resident pages are 14,024-14,880 kB; with the shared libraries the floor is 18.5-19.3 MB before the agent allocates anything on the heap. That is why the 15,000 kB idle budget cannot be met by the current single binary.

With the history at its cap (500,000 seeded rows) the idle agent measured 18,476 kB RSS (18.5 MB), Pss 13,727 kB, Anonymous 2,172 kB, binary 14,040 kB, shared libs 3,664 kB, 4 threads, 18 fds; an earlier 500k run measured 18,724 kB. The RSS difference from an empty history is zero to within measurement noise; SQLite uses a 2 MB fixed page cache (`sqlite/mod.rs:109`).

Under synthetic load (32.5 min, `long-final-35m`) RSS rose to 24,524 kB (24.5 MB) during the first 120 s (Anonymous 5,128 kB, Pss 21,241-21,256 kB, 5 threads), held that value through t=630 s, then ran lower after host page reclaim returned the binary's clean pages; the last 420 s held 11,928 kB with Anonymous 4,108 kB. The ~1.9-3.0 MB of extra anon over idle is per-thread stacks, SQLite writer batch/cache and in-flight event/notification buffers. Details in "Long-run stability" below.

What the 15 MB budget would require: the static binary contribution (text + rodata) is ~14.0-15.0 MB resident because the single binary carries the GUI and agent code paths together; `lto = "fat"` already shrank `.text` from 37.36 MB to 34.43 MB and removed 696 kB of agent RSS. Rejected alternatives are listed below: mimalloc made RSS worse (+6.6 MB), `panic = "abort"` reached 17.7 MB and is still over 15 MB while removing unwinding. Reaching 15 MB needs either a decision to change the single-binary/one-crate constraint (for example dynamic loading of the GUI stack), a size-oriented opt-level (forbidden by project rules), or accepting a revised agent budget. That is a follow-up decision, not an implementation that T26 can make inside its scope.

### Thread inventory (agent)

- Idle final: 4 threads: `informant` (main), `blocking-1` (async `blocking` crate), `async-io`, `zbus::Connectio`. The agent runtime is `new_current_thread()` (`src/adapters/primary/agent/runtime.rs:125`).
- Under load: 5 threads; the fifth is `tokio-rt-worker`, the current-thread runtime's single blocking-pool thread used by SQLite/history `spawn_blocking` work (tokio's default thread name). It is not a multi-thread runtime.
- No `libvulkan`, `libLLVM`, `libwayland`, `libEGL`, `libGL` or `libgallium` entries in `/proc/<pid>/maps` on idle or long-run agents.

## Build-profile experiments

Each change was applied by itself to the same source tree, built in release, and reverted afterwards; the adopted combination is `zbus`/`ksni` `async-io` + `lto = "fat"`.

| Variant | LTO | Allocator | Panic | Agent idle RSS (kB) | Binary RSS (kB) | AskRule cold / p50 / p95 / p99 (us) | Monitor threads (tokio / total) | Outcome |
|---|---|---|---|---|---|---|---|---|
| Baseline old + zbus/ksni `tokio` | thin | system | unwind | 19,324 | 15,044 | 610 / 281 / 462 / 535 | 24 / 68 | Rejected (window tokio violation) |
| `zbus`/`ksni` `async-io`, thin | thin | system | unwind | 19,984 | 15,520 | 576 / 304 / 559 / 751 | 0 / 44 | Intermediate; fixes the violation, costs ~0.7 MB |
| Fat LTO + `async-io` | fat | system | unwind | 19,288 | 14,880 | 578 / 288 / 528 / 629 | 0 / 44 | **Adopted** |
| Fat + mimalloc | fat | mimalloc | unwind | 25,864 | 14,016 (+`anon:mimalloc` 7,628) | 1,082 / 292 / 422 / 613 | — | Rejected (+6,576 kB RSS; AnonHugePages 6,144 kB) |
| Fat + `panic = "abort"` | fat | system | abort | 17,708 | 13,276 | 801 / 480 / 664 / 750 (loaded machine) | — | Not adopted: still >15,000 kB; behavior change needs evaluator sign-off |

Notes:

- The zbus/ksni change is a required fix, not just a profile choice. With `zbus` 5 and `ksni` 0.3 enabling `tokio`, the window process (which has no active tokio runtime) hit zbus's `utils::block_on` `#[cfg(feature = "tokio")]` path, which builds a static `new_multi_thread()` runtime inside the monitor. On a 24-core host that created 24 `tokio-rt-worker` threads per window process. With `async-io` only, zbus uses `async_io::block_on` and the window process has zero `tokio-rt-worker` threads. `gpui-pre-linux` already pulls zbus 5 in `async-io` mode; our direct dependency was the only thing unifying the `tokio` feature on. The fix lives in `Cargo.toml`; no GUI source was touched.
- Final `zbus`/`ksni` entries: `zbus = { version = "5", default-features = false, features = ["async-io"] }`, `ksni = { version = "0.3.9", default-features = false, features = ["async-io"], optional = true }`.
- The thin-to-fat change reduced the agent's binary mapping from 15,520 kB to 14,880 kB and `.text` from 37.36 MB to 34.43 MB. Section sizes for fat: `.text` 34,433,209; `.rodata` 3,273,381; `.eh_frame` 2,451,116; `.gcc_except_table` 1,233,352; `.rela.dyn` 1,580,712. For the rejected abort build: `.text` 31,390,137; `.eh_frame` 1,946,788; `.gcc_except_table` 8,268.
- The mimalloc and abort experiments were temporary builds; the final tree has no `mimalloc` dependency, no `#[global_allocator]`, and no dhat profiling hook in `src/` or `Cargo.toml` (the pre-existing dev-dependency `dhat = "0.3"` in `Cargo.toml` was already in the base tree and remains for tests).
- The panic=abort latency figures were measured while another worker was compiling/launching windows; treat the differences as noise. Its RSS saving (~1.6 MB) is real but insufficient and the behavior change is out of scope for a performance task.

## AskRule to notification visible

Final quiet-window run (`ask-final-quiet/result.json`, N=500 requests, 10 ms fake action delay):

| Metric | Value |
|---|---|
| Requests / notifications received | 500 / 500 |
| Visible cold (first notification) | 1,540 us (1.54 ms) |
| Visible warm p50 / p95 / p99 / max | 411 / 679 / 772 / 855 us (0.41 / 0.68 / 0.77 / 0.86 ms) |
| RPC cold / warm p50 / warm p99 | 13,488 / 11,615 / 13,106 us, including the 10 ms fake action delay |

An earlier run before the host's page reclaim (N=200) measured visible cold 0.578 ms, warm p50 0.288 ms / p95 0.528 ms / p99 0.629 ms. The budget is 100 ms; both runs are far inside it, and the difference between runs is sub-millisecond noise.

## Monitor startup and memory

Probe rig (`monitor_measure.py`, private D-Bus, seeded history, real Wayland display, app_id matched by PID):

| Seeded rows | Window (app_id / title / xwayland) | Geometry | Launch to window mapped (`mapped_ms`), 3 runs | Steady RSS (median, range) | Threads / fds |
|---|---|---|---|---|---|
| 500 | `io.github.greysquirr3l.informant.monitor` / `Informant` / false | 702x805 | 322.3 / 328.9 / 481.5 (median 328.9) | 120,296 kB (120.3 MB), 119,200-120,408; Anonymous 34,008-34,896 kB | 44 / 39 |
| 50,000 | same | 702x805 | 486.4 / 493.7 / 500.6 (median 493.7) | 124,132 kB (124.1 MB), 123,820-127,900; Anonymous 38,436-42,088 kB | 44 / 39 |
| 500 (earlier geometry) | same | 1414x805 | 366.3 (single run) | 136,616 kB (136.6 MB), Anonymous 45,600 kB | 44 / 39 |
| 50,000 (earlier geometry) | same | 1414x805 | 667.2 (single run) | 139,664 kB (139.7 MB), Anonymous 49,192 kB | 44 / 39 |

Startup time varies run to run: the 500-row churn probe saw 321.9-705.7 ms across 8 cycles, and the close probe saw 684.8 ms once. The 50k rows were consistently 486-501 ms in the quiet runs and 667 ms in the earlier geometry run. The 702x805 window is what Hyprland's tiling gave the monitor when no other test window was open; at 1414x805 the render targets are about twice as wide and RSS is 16-18 MB higher. Both geometries exceed the 110 MB budget at 50k rows, and the 702x805 geometry already exceeds it with 500 rows.

Idle growth check: a 120 s run at 50k rows (`m120/result.json`, geometry 702x805, mapped 711.7 ms) did not exit (`exited_early: false`, exit stayed null) and held RSS at exactly 122,304 kB and Anonymous at 36,884 kB from t=2.0 s through t=115.6 s (27 samples, 44 threads, 39 fds after the first sample). That contradicts the earlier ~3 MB/s growth observation and matches the flat 120 s run seen after the fix (131.1 MB while the window was tiled at 731x1285 beside another window). The only repeated failure in the probe was our own long socket directory name for this run (`mon-final-50k-120s` made the agent's `.tmp.<pid>` socket path exceed `SUN_LEN`; the agent reported `path must be shorter than SUN_LEN` and exited). Re-running with a shorter directory (`m120`) worked; note that a deeply nested `XDG_RUNTIME_DIR` could hit the same limit.

Close and churn check: closing the monitor through Hyprland 0.57.2's Lua dispatcher (`hl.dsp.window.close` with the window selector) exits the process with code 0; `/proc/<pid>` disappears, no leftover process remains, and the probe agent's fds do not change (delta 0) while its RSS changes by +384-388 kB once after the first window session and then stays at 18,944 kB across all 8 churn cycles (Anonymous 2,156 -> 2,168 kB). The earlier SIGTERM fallback (exit -15) in our first close attempt was a probe bug: Hyprland 0.57.2 rejects the unquoted `closewindow address:...` selector; it is not an app defect. Each of the 8 churn windows exited with code 0 through the compositor close.

Additional monitor observations:

- 50k events cost about 3.8 MB over 500 rows at 702x805 (124,132 vs 120,296 kB median; 3.0 MB at 1414x805, 139,664 vs 136,616 kB). The base window footprint dominates the 110 MB budget, not the history window: the `ConnectionsModel` caps at 50,000 events (`application/connections_vm.rs:21`), but the painter/raster and GPU allocations are present with 500 rows already.
- Monitor thread list (post-fix): 44 threads, including 24 `Worker-0..23` (Rayon global pool used by Stylo/Blitz layout), 3 `zbus::Connectio` (async-io executor threads opened by gpui-pre-linux's own zbus consumers), 2 `informant`, 3 `informa:disk$0`, plus timer/smol/blocking/async-io/GL/disk helper threads. There are zero `tokio-rt-worker` threads after the `async-io` fix. The 3 `zbus::Connectio` threads are not ours to remove without an upstream `gpui-pre` change (or a GUI-source override, which T26 must not touch).
- Real-session ad-hoc run (true session environment, no probe agent, geometry not captured): 312.91 MB RSS on the post-fix binary versus 313.24 MB on the pre-fix binary. Mapping breakdown: anonymous 218 MB (three large buffers, about 63.8 + 59.2 + 51.4 MB), `libLLVM` 20.6 + 7.7 MB, `libvulkan_radeon` ~10 MB, `libgallium` ~9 MB, informant binary ~33 MB, heap 32 MB, plus `libEGL`/`libGL`/`libwayland`. This is the expected window GPU stack and is environment/geometry dependent; it explains why the real desktop footprint is far above the probe rig figure and above opensnitch-ui's measured 192 MB. The probe rig number (136.6-139.7 MB) is the reproducible budget measurement.
- Window processes return all memory on close: process exit code 0 on compositor close, `/proc` entry gone, no leftovers; 8/8 churn cycles exit 0, agent fds delta 0 and agent RSS +384 kB once then flat.
- CSS effects: `mask-image` appears only in `assets/css/components.css:336-337` (`.fade-row`) and `assets/css/components.css:396-397` (`.thinking`), used only by `assets/html/gallery.html`. `mix-blend-mode`, `backdrop-filter` and `filter` have no matches in `assets/css` or `assets/html` for the monitor. The monitor does not use mask/blend effects. The T19 launch splash is not CSS either: it paints a baked alpha-cutout SVG path natively on the GPUI shell layer (`src/adapters/primary/gui/splash.rs`), so it creates no painter raster-cache entries (headless debug-build capture: 0 cached bytes across every frame; RSS +7.6 MB ≈ the no-splash baseline). The splash now uses a hold-then-zoom reveal (curtain held at scale 1 while startup settles or until the user clicks, then the zoom); that reveal has since been measured live in a release build (see the live hold-then-zoom reveal section below): the overlay painted on every frame it was active, added no per-frame cost over the no-splash baseline, and every frame interval in every run exceeded 16.7 ms, so the 120 Hz / 8.3 ms budget stays unclaimed.
- First paint: `mapped_ms` is Hyprland's window-map time, the measurement method named in the task; pixel-level first-frame commit was not instrumented. The measured base predates the T19 splash, so these `mapped_ms` figures do not include it. The splash now ships (T19): all splash timings are headless, debug-build (1100x900 sf=1 p95 13.45 ms; 952x805 sf=2 max 48.9 ms, which exceeds a 16.67 ms frame; RSS +7.6 MB ≈ the no-splash baseline with no raster cache retained); the hold-then-zoom reveal added after those captures has since been measured live in a release build (see the live hold-then-zoom reveal section below): 3 splash runs and 2 no-splash baselines in a 749x805 window on a 120 Hz output, overlay painted on every frame, hold 325.6-376.3 ms (floor-limited), zoom 1065.7-1093.0 ms, and no per-frame cost over the baseline. Every interval in every run exceeded both 16.7 ms and 8.4 ms, so the 120 Hz / 8.3 ms budget remains unclaimed and 60 Hz is not met either.

### Live hold-then-zoom reveal (T19)

Measured 2026-12-22 with an instrumented release build (`lto = "fat"`, `opt-level = 3`, `codegen-units = 1`; the measurement tree's two tray files match repo HEAD `daf04d7`). Method: the binary appends its own per-frame splash events (`start`, `render`, `paint`, `hold`, `ready`, `zoom`, `removed`, `post`) to a trace file, so no screen grabber runs during a launch; the recorder only polls `hyprctl clients -j` every 10 ms for the window and samples `/proc` every 20 ms. No synthetic input: 0 `activate` events in all five runs.

Conditions: Hyprland on eDP-1 2880x1920 at 120 Hz, scale 2; the window tiled at 4121,559 749x805 logical (1498x1610 physical) in all five runs; AMD Ryzen AI 9 HX 370, 24 logical CPUs, load average 1.80-2.69 across the runs, with `libredefender scheduler` holding about 60 % of one core for the whole session; no `informant agent` running, so the default IPC socket `/tmp/osui.sock` was absent and the snapshot/rules fetch failed, while the history database `~/.local/state/informant/history.sqlite3` (49,152 bytes) was read; `opensnitchd` was running but had no UI socket to dial; initial tab Connections in every run.

| Run | Mode | Launch -> mapped (ms) | First render / first on-screen frame (ms after start) | Hold (ms) | Ready -> zoom (ms) | Zoom (ms) | On-screen -> removed (ms) | Overlay frames painted | Hold p50 / p95 / max (ms) | Zoom p50 / p95 / max (ms) | Post p50 / p95 / max (ms) | Main-thread CPU hold / zoom / post (%) | RSS mapped / peak on screen / at removal (kB) |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| rel-splash-1 | splash | 928.4 | 36.1 / 76.0 | 376.3 | 309.2 | 1065.7 | 1442.0 | 40 of 40 | 41.4 / 58.6 / 67.2 (n=8) | 36.7 / 41.7 / 43.5 (n=31) | 36.6 / 41.9 / 43.9 (n=180) | 33.1 / 2.8 / 4.1 | 305,832 / 314,336 / 314,336 |
| rel-splash-2 | splash | 1128.0 | 63.9 / 134.7 | 358.9 | 248.2 | 1093.0 | 1451.9 | 39 of 39 | 41.6 / 92.1 / 110.8 (n=7) | 37.4 / 41.7 / 42.1 (n=31) | 36.6 / 41.8 / 44.6 (n=180) | 36.7 / 3.7 / 5.9 | 305,708 / 314,188 / 314,188 |
| rel-splash-3 | splash | 709.8 | 22.4 / 49.9 | 325.6 | 297.3 | 1082.1 | 1407.6 | 40 of 40 | 41.1 / 44.0 / 45.1 (n=8) | 36.7 / 41.9 / 46.1 (n=31) | 36.6 / 41.9 / 47.4 (n=180) | 22.2 / 3.6 / 4.7 | 307,416 / 314,336 / 314,336 |
| rel-nosplash-1 | no splash | 546.7 | 27.4 / - | - | - | - | - | 0 | - | - | 36.5 / 41.8 / 45.5 (n=239) | - | 307,264 / - / - (314,156 at post end) |
| rel-nosplash-2 | no splash | 702.3 | 27.5 / - | - | - | - | - | 0 | - | - | 36.6 / 42.0 / 46.9 (n=239) | - | 302,644 / - / - (314,276 at post end) |

What the runs show:

- The reveal costs nothing measurable per frame. Zoom intervals (p50 36.7-37.4 ms, max 42.1-46.1 ms) match the frames after the overlay is gone (p50 36.6 ms) and the two no-splash baselines (p50 36.5-36.6 ms, max 45.5-46.9 ms).
- Every frame interval in every phase of every run exceeded both 16.7 ms and 8.4 ms (219 of 219, 218 of 218 and 219 of 219 intervals in the splash runs; 239 of 239 in both baselines), so the 120 Hz / 8.3 ms budget is not claimed and 60 Hz is not met either; the cadence is about 27 frames per second. The measurement chain invalidates every frame, so these are continuous-repaint costs, not idle-window costs, and the baseline is the same chain with the overlay off.
- The overlay painted on every frame it was active: 40 of 40, 39 of 39 and 40 of 40.
- The curtain is on screen before the recorder saw the window: the first on-screen frame preceded the `hyprctl clients` observation by 20.8, 42.4 and 17.0 ms (first paint by 23.9, 47.2 and 18.9 ms). The no-splash control shows the same ordering (first render 58.2 and 35.3 ms before the observation), so this is startup ordering, not a splash effect.
- The hold was floor-limited, not data-limited: `ready` arrived 67.1, 110.7 and 28.3 ms after the first on-screen frame, and the zoom started 325.6-376.3 ms after it (the 300 ms minimum plus at most one frame). The 2500 ms cap and the hold-while-a-slow-history-page-loads path were not exercised; with 50k rows the hold would be data-limited and is still unmeasured.
- The zoom length matches the design: 1065.7-1093.0 ms against the 1.1 s curve, with the overlay removed at the first frame at or after the end scale.
- Hold frames are slower and spikier (p50 41.1-41.6 ms; first interval 67.2, 110.8 and 45.1 ms) because the shell's first layout and data load are still running. The no-splash runs have no equivalent phase (their ticks start after the first render), so this data does not isolate the overlay's share of that cost.
- Memory: the process reaches about 314 MB in both modes (302.6-307.4 MB at map, 314.2-314.4 MB at the end of the post phase). RSS at the first on-screen frame was 300.9-301.7 MB and peaked at 314.2-314.3 MB while the reveal was still on screen, the same rise the no-splash runs show from map to post end, so no separate splash allocation is visible.
- Sampled CPU sat entirely on the main thread in every phase (total % equals main-thread % in all samples): 22.2-36.7 % during the hold, 2.8-3.7 % during the zoom, 4.1-5.9 % after it.
- Launch to mapped was 709.8-1128.0 ms with the splash and 546.7-702.3 ms without. Three runs against two cannot separate that from this window's known run-to-run spread (321.9-705.7 ms at 500 rows), so no attribution is made.

## Long-run stability (32.5 minutes)

Both runs were started at 12:36:45 and completed at about 13:09 (1,950 s): the final binary without instrumentation and a temporary dhat-instrumented build under the same synthetic load (10 Hz Ping x 20 events, 5 Hz AskRule, IPC connect/subscribe/snapshot/list_rules every 1.5 s).

### Final binary (`long-final-35m`)

RSS climbed from 20,920 kB at t=0 through 23,008 / 23,724 / 24,440 kB at 30 / 60 / 90 s to 24,524 kB at t=120 s (Anonymous 2,208 -> 5,128 kB, VmHWM 24,524 kB), then held constant. At t=660 s the host reclaimed the binary's clean pages while a compile was running in the shared target directory, dropping RSS to 11,752 kB (11,992 kB from t=690 s); an allocator page release at t=870 s then took Anonymous from 5,124 to 3,624 kB without changing dhat's live set (478-493 kB), so it is freed heap returned to the OS, not a change in retained state.

| Segment | Samples | RSS min-max (kB) | Pss (kB) | Anonymous (kB) | Threads | fds |
|---|---|---|---|---|---|---|
| Warm steady, t=120-630 s | 18 | 24,524-24,524 | 12,260-21,256 (21,200-21,256 from t=150 s) | 5,128 | 5 | 19-20 |
| Post-reclaim, t=660-1410 s | 26 | 10,492-11,996 | 5,540-9,007 | 3,624-5,128 | 5 | 19-20 |
| Post-timeout, t=1500-1920 s | 15 | 11,928-11,928 | 8,922-8,933 | 4,108 | 5 | 19-20 |

The run served 19,113 pings, 382,260 events, 9,049 successful AskRule calls and 956 IPC connections with 0 ping errors, 0 IPC errors and 4 AskRule timeouts (below); threads stayed at 5 and fds at 19-20 in every sample; VmHWM never exceeded the 24,524 kB warm peak; SIGTERM exited 0. Successful AskRule RPC latency over the run: p50 12,703 us, p95 14,074 us, p99 15,003 us, max 1,139,253 us (the 10 ms fake action delay is included, as in the dedicated 500-request run).

### dhat-instrumented build (`long-dhat-35m`)

| Segment | Samples | RSS min-max (kB) | Pss (kB) | Anonymous (kB) | Threads | fds |
|---|---|---|---|---|---|---|
| Warm steady, t=120-630 s | 18 | 28,324-28,388 | 24,730-24,891 | 6,232 | 6 | 20-21 |
| Post-reclaim, t=660-1410 s | 26 | 12,504-14,244 | 9,308-11,042 | 4,528-6,228 | 6 | 20-21 |
| Post-timeout, t=1500-1920 s | 15 | 14,912-14,916 | 11,705-11,716 | 5,696-5,700 | 6 | 20-21 |

It served 18,862 pings, 377,240 events, 8,949 successful asks and 944 IPC connections with 0 ping/IPC errors and the same 4 ask timeouts; VmHWM stayed at the 28,388 kB warm peak (23,664 kB at t=0); threads stayed at 6 and fds at 20-21.

Live allocation series (dhat live blocks and live bytes, sampled every 30 s by the temporary instrumented build):

| Window | Live blocks | Live bytes |
|---|---|---|
| Warm-up, t=30-120 s | 997-2,137 | 385,136-476,098 |
| Steady, t=120-1440 s | 2,017-2,268 | 474,414-501,640 |
| Timeout episode, t=1440-1500 s | 2,028-8,395 | 490,998-833,048 |
| Peak (t=1470 s) | 8,509 | 1,178,876 |
| After the episode, t=1500-1950 s | 2,018-2,205 | 688,646-706,870 |
| Final sample, t=1950 s | 2,078 | 690,286 |

Across the run dhat counted 15,380,953 allocations (5.96 GB) in total, up from 23,858 at t=30 s, while the live set stayed in the ranges above: allocations churn linearly and are freed. The log has repeated `t_s` header lines because the instrumented build reopened its output between flushes; `analyze_long.py` skips lines starting with `t_s` and reads 65 samples at 30 s spacing without gaps.

### The AskRule timeout episode at t~1470 s

Four consecutive AskRule calls in each run received no answer within the probe client's 5 s gRPC deadline (the fake daemon normally answers in 10 ms) around t=1449-1470 s; the error log timestamps are 5.203 s apart (5 s deadline + 0.2 s client pacing) and the first errors in the two runs landed 72 ms apart in wall-clock time (monotonic 72,752,208,643,564 and 72,752,279,947,980 ns). The two rigs share no processes, sockets or buses, so the coincidence points to a host-level stall while the other worker was active, not to an agent-specific hang: Ping and IPC counters kept advancing in every sample, no ping or IPC errors were recorded, the agent never exited, and asks resumed at the normal rate after the last timeout (9,049 successful asks total; the loop lost the 20.8 s spent waiting on the four deadlines). The instrumented build shows the memory effect: live blocks spiked to the run's maximum 8,509 blocks / 1,178,876 B at t=1470 s, then returned to 2,205 blocks / 693,867 B at t=1500 s, and settled about 215 kB above the pre-episode level (689-707 kB vs 474-502 kB) with block count in its normal range; RSS stayed at exactly 11,928 kB for the remaining 420 s. The domain keeps prompts for later rule creation (open prompts auto-answer after 30 s, resolved prompts are retained up to 24 h, capped at `max_retained_answered` 500; `domain/prompt.rs:151-166`), so the four timed-out prompts are a plausible bounded owner of that 215 kB step; the exact allocation was not isolated.

### Verdict

No upward trend in RSS, Anonymous, dhat live blocks or live bytes over 32.5 minutes: within each segment every 30 s sample was identical or inside the ranges above, and the two discontinuities in the record (the t=660 s host page reclaim and the t=1470 s timeout episode) are a downward reclaim and a bounded prompt-retention step, not growth. The 24 h soak named in the budget wording is still not run (F11); 32.5 min is the longest run so far.

Earlier partial run (prior builder, old thin binary): `/home/ncampbell/memtest/target-t26/t26-probe/long-35m/samples.csv` reached t=660 s with RSS flat at 24.1 MB, 3,101 asks, 129,580 events, 324 IPC connections and 0 errors before the probe script died with the builder. The first 120 s monitor idle check also stayed flat; see the monitor findings for the earlier un-reproduced ~3 MB/s growth observation.

## Long-lived collections and what bounds them

| Collection | Location | Bound and removal |
|---|---|---|
| Pending/retained prompt queue | `domain/prompt.rs:150-163` | `max_open` 32; `max_retained_answered` 500, oldest evicted on resolution/tick |
| Prompt waiters | `application/prompt_flow.rs:33` | `MAX_WAITERS` 16 |
| Agent rules cache | `src/adapters/primary/agent/core.rs:177`; updated in `agent/ports.rs:170-182` | **Unbounded on `RuleCommands::save`**: new rules are pushed with no cap. A daemon `Subscribe` replaces the Vec and `subscribe.rs:9` caps that path at 10,000. See finding F5. |
| Agent alerts | `agent/ports.rs:33`; `agent/core.rs:183` | `ALERTS_CAP` 32, oldest dropped |
| Event ingress queue | `agent/history.rs:25,54` | `EVENT_QUEUE_CAPACITY` 2048, drop-oldest, drained by the SQLite writer |
| SQLite history | `secondary/sqlite/retention.rs:9-11,46-101` | 500,000 rows and 30 days; deleted in 5,000-row batches; hourly prune also removes orphan `processes`/`hosts` and stale `rule_hits` |
| SQLite writer batch | `secondary/sqlite/writer.rs:13` | `BATCH_CAP` 500 rows per write |
| SQLite page cache | `secondary/sqlite/mod.rs:109` | `cache_size = -2000` (2 MB) |
| SQLite rule-hit read cap | `secondary/sqlite/reader.rs:22` | `RULE_HITS_LIMIT` 10,000 |
| IPC connections and tasks | `ipc/server.rs:22,104` | `MAX_CONNECTIONS` 32; `JoinSet` abort at shutdown |
| IPC subscribers and queues | `ipc/subscribers.rs:17,19` | `MAX_SUBSCRIBERS` 16; `QUEUE_CAPACITY` 64, slow consumer is removed and resynchronized |
| IPC per-connection replay | `ipc/replay.rs:9` | `REPLAY_CAPACITY` 256 |
| IPC read/line buffers | `ipc/server.rs:34` | `KEEP_BUFFER` 4 KiB; larger buffers released; JSON line capped at 64 KiB (`application/ipc.rs:17`) |
| Daemon link pending/outbound | `secondary/daemon_link/mod.rs:45-46` | 64 pending waiters, 32 outbound messages, 5 s request timeout |
| gRPC request size | `grpc/server.rs:20` | 8 MiB decode cap |
| gRPC Ping events | `grpc/stats.rs:12` | `MAX_EVENTS_PER_PING` 1024 |
| gRPC alerts | `grpc/alert.rs:14` | `MAX_ALERT_BYTES` 1 MiB |
| gRPC Subscribe rules | `grpc/subscribe.rs:9` | `MAX_RULES` 10,000 |
| Notification action queue | `notification_actions/mod.rs:21,102` | `QUEUE_CAPACITY` 32; reader/consumer tasks aborted on drop |
| Tray action queue | `tray/mod.rs:36,243` | `ACTION_QUEUE` 16 |
| Tray recently denied list | `application/tray_menu.rs:22` | `RECENTLY_DENIED_CAP` 10 |
| Launched window children | `secondary/window_launcher/mod.rs:17,88-120` | `MAX_CHILDREN` 8; finished children reaped, oldest killed at cap, all killed/reaped on drop/shutdown |
| Blocklist metadata read | `secondary/blocklist_store.rs:25` | 1 MiB metadata file cap (`take(MAX+1)`), checked on read |
| Blocklist domain entries | `domain/blocklist.rs:19` | `MAX_ENTRIES` 2,000,000; blocklist bodies parsed streaming into one reused line buffer |
| Monitor event window | `application/connections_vm.rs:21,23` | 50,000 events; 6 child groups per group row |
| Monitor live queue | `monitor/live.rs:25` | 256 events, drop-oldest |
| Monitor background tasks | `monitor/shell.rs:46,308` | `MAX_TASKS` 16, oldest finished/cancelled |
| Prompt window tasks | `prompt/window.rs:27,425` | `MAX_TASKS` 8 |
| Country lookup LRU | `application/country_lookup.rs:16` | 4096 entries, LRU eviction (map + order map, `pop_first`) |
| Rules editor parse tree | `application/rules_editor.rs:151` | `MAX_NODES` 1024, parse rejected beyond |
| Tidy findings | `application/rules_tidy.rs:17` | `MAX_ROWS` 100 rendered (count still reported) |

## Leak and spawn sweep

Command run in the final tree:

```
rg -n 'mem::forget|Box::leak|\.leak\(\)|ManuallyDrop|unbounded_channel|tokio::spawn\(' src
```

Result: zero hits for `mem::forget`, `Box::leak`, `.leak()`, `ManuallyDrop` and `unbounded_channel`; 14 `tokio::spawn` hits (9 production, 5 test). Production tasks are all owned and cancelled:

- `src/adapters/primary/grpc/server.rs:92`: server task held in `ServerHandle`, shutdown + drop abort.
- `src/adapters/primary/ipc/server.rs:104`: accept loop held in `IpcHandle` + `JoinSet`, `abort_all` on shutdown.
- `src/adapters/primary/notification_actions/mod.rs:105,115`: reader and consumer tasks; `ActionListener` drop aborts both.
- `src/adapters/primary/tray/mod.rs:250`: consumer held in `TrayService`, aborted and awaited in shutdown.
- `src/adapters/primary/blocklist_scheduler.rs:46`: scheduler shutdown grace + abort; `Drop` aborts.
- `src/adapters/primary/agent/history.rs:144`: history writer shutdown grace + abort; `Drop` aborts.
- `src/adapters/primary/agent/tasks.rs:58`: `OwnedTask` shutdown + `Drop` abort.
- `src/adapters/primary/agent/tray.rs:60`: tray task wrapped in `OwnedTask`.

Test-only hits: `src/application/prompt_flow/tests.rs:142`, `src/adapters/primary/grpc/tests.rs:351`, `src/adapters/primary/agent/tests.rs:193,370,580`. A separate search for `thread::spawn` found only the monitor live-event reader at `src/adapters/primary/gui/monitor/live.rs:161`, which is owned by the feed object and joined on drop; `DirBuilder::new()` hits are directory creation, not threads. All channels in the agent and IPC paths are bounded (`tokio::sync::mpsc::channel(n)`), with explicit drop-oldest or back-pressure.

## Findings and follow-ups

### F1 — Agent idle RSS misses the 15 MB budget (budget gap)
Severity: medium (budget miss, not a leak). Location: agent binary composition (`Cargo.toml` final features; `src/adapters/primary/agent/runtime.rs:125`). Evidence: fresh quiet idle 18,476 kB (binary 14,024 kB + shared libs 3,680 kB + anon/heap/stack 740 kB + other 32 kB), 19,288 kB full-resident; 500k-row history idle 18,476 kB; long-run load peak 24,524 kB then flat (11,928 kB after host page reclaim, no upward trend in dhat's live set); no GPU/Wayland libraries map; `lto = "fat"` already adopted. Recommended fix: decide between revising the budget to ~20 MB or changing the single-binary packaging (splitting GUI-linked code out of the agent's dynamic library set / reducing resident binary pages); `lto = "fat"` is already adopted, mimalloc is rejected, `panic = "abort"` is rejected (17.7 MB, behavior change).

### F2 — Monitor RSS misses the 110 MB budget (budget gap)
Severity: medium (budget miss). Location: monitor GPU/painter footprint (reproducible with `monitor_measure.py`; monitor code lives under `src/adapters/primary/gui/`, owned by another worker). Evidence: 120,296 kB median with 500 rows and 124,132 kB median with 50,000 rows at 702x805; 136,616 / 139,664 kB at 1414x805; 50k events add 3.0-3.8 MB; real session 305-313 MB with libLLVM ~28 MB, libvulkan_radeon ~10 MB, libgallium ~9 MB and ~218 MB anonymous GPU buffers. opensnitch-ui baseline is 192 MB. Recommended fix: profile/trim wgpu render-target and raster-cache allocations (window buffers, triple buffering, scale-2 target size) or revise the budget for the GPU-backed single-window architecture; do not attribute the gap to history retention, which is only ~3 MB.

### F3 — Monitor cold start exceeds 400 ms with 50k history rows
Severity: medium (budget miss at 50k). Location: monitor startup path (`monitor/shell.rs:116-150`, `client::load_history` in background). Evidence: 486.4 / 493.7 / 500.6 ms mapped at 50k rows (median 493.7 ms) and 322.3 / 328.9 / 481.5 ms at 500 rows in the quiet runs; earlier geometry run 667.2 ms (50k) vs 366.3 ms (500); churn cycles at 500 rows ranged 321.9-705.7 ms. The extra ~160-300 ms at 50k is the initial history load/model/first layout before the window maps; the T26 base predates the T19 splash, which now ships as a native GPUI alpha-cutout overlay and is not part of these runs; the hold-then-zoom reveal inside it has since been measured live in a release build (see the live hold-then-zoom reveal section): it added no per-frame cost over a no-splash baseline, and its launch-to-mapped figures (709.8-1128.0 ms with the splash, 546.7-702.3 ms without) cannot be separated from this window's known run-to-run spread with 3 runs against 2, so no attribution is made. Recommended fix: make the first frame independent of the history page (render shell/skeleton, map window, then ingest history), or cap the first page and page in the rest.

### F4 — Window processes used to start a multi-thread tokio runtime (fixed)
Severity: high (architecture violation). Location: `Cargo.toml` zbus/ksni feature flags; root cause `zbus-5.19.0/src/utils.rs:37-53` (tokio `block_on` path builds `new_multi_thread()`), triggered because a window process has no active tokio runtime. Evidence: pre-fix monitor had 68 threads including 24 `tokio-rt-worker`; post-fix 44 threads with 0 `tokio-rt-worker` (3 `zbus::Connectio` async-io-executor threads remain from gpui-pre-linux's own zbus consumers). Fix applied: `zbus` and `ksni` use `async-io` only. Follow-up: add a smoke check (or CI script) that asserts window threads contain no `tokio-rt-worker`, and raise the 3 residual `zbus::Connectio` threads with sparklemotion/gpui-pre if thread count matters.

### F5 — Agent rules cache can grow without bound between Subscribes
Severity: medium (unbounded collection). Location: `src/adapters/primary/agent/core.rs:177` (`CoreInner.rules: Mutex<Vec<Rule>>`), mutated at `src/adapters/primary/agent/ports.rs:170-182` (`RuleCommands::save` pushes when the name is new). The daemon's Subscribe path caps at 10,000 (`src/adapters/primary/grpc/subscribe.rs:9`) and replaces the Vec, but repeated `save` calls with new names (e.g. a misbehaving or scripted client, or a long-lived agent if Subscribe never replaces) grow the cache until the next Subscribe. Recommended fix: enforce the same MAX_RULES bound in `save` (refuse or evict) or rebuild the cache from the next Subscribe/ChangeRule reply.

### F6 — Live monitor batches re-sort the whole event window
Severity: low-medium (CPU on foreground thread under sustained traffic). Location: `application/connections_model.rs:185-206` (`finish_ingest` sorts the entire `events` Vec on every batch) called from `monitor/shell.rs` `apply_live` (drain every 50 ms, `monitor/live.rs:34`). With 50k events, each batch is O(n log n) on the foreground thread plus a full view-model rebuild (`refresh`). The 32.5 min load run did not feed the monitor's live stream, so this is a static complexity finding (carried from T20). Recommended fix: merge sorted incoming events into the existing sorted window (or append-then-sort only the dirty tail), and consider a dirty-flag/incremental view model path; measure with a 50k live-traffic bench before choosing.

### F7 — Monitor loads the country database synchronously before first paint
Severity: low (default build), medium if the `geoip` feature is enabled. Location: `monitor/shell.rs:124` calls `load_country()` (`shell.rs:993-1006`) in `ShellState::new` before `open_window` returns, and `secondary/geoip.rs:40-75` reads `config.toml` and opens/reads the `.mmdb` file synchronously on the GPUI foreground thread (cap 64 MiB, `geoip.rs:22`). In the default build (`geoip` off) `open_configured` returns `CountryUnavailable::FeatureDisabled` without I/O, so the shipped configuration currently pays nothing; a `geoip`-enabled build would read up to a 64 MiB database before first paint. No `.mmdb` file exists on this machine, so the decode cost could not be measured. Recommended fix: move `load_country()` into `cx.background_spawn` and render the disabled/loading state until it resolves.

### F8 — Monitor's UTC offset is hardcoded to 0
Severity: low (functional correctness, not performance). Location: `monitor/client.rs:61-63` (`utc_offset_secs() -> 0`), used at `monitor/shell.rs:281,410,528,1018`; the domain already accepts an offset (`domain/search.rs:138-146` adds `i64::from(utc_offset_secs)` once per time-token bound evaluation per row). Real local-offset support would add one integer add per row in the existing comparison and no allocation; the performance cost is negligible. Follow-up should compute/supply the real offset rather than change for speed.

### F9 — Earlier monitor ~3 MB/s idle growth and unexpected exit were not reproduced
Severity: watch item. Earlier session notes reported one monitor growing ~3 MB/s while idle and another exiting at 10:43:51. The 120 s probe run after the fix stayed flat at 131.1 MB (window tiled to 731x1285 while another window was open) and the clean 120 s re-run at 702x805 stayed at 122,304 kB with Anonymous flat at 36,884 kB and no exit; no unexpected exit occurred (the only exit seen in our probe rig was a known Wayland-missing startup failure, exit 101, when `WAYLAND_DISPLAY` was relative). Keep a long monitor watch if it recurs; document environment/geometry when measuring.

### F10 — Remaining monitor non-tokio threads
Severity: low (informational). The post-fix window still runs 44 threads: 24 Rayon workers from Stylo/Blitz layout, 3 zbus async-io executor threads from gpui-pre-linux's own zbus consumers, plus GPUI/wgpu/disk/GL helpers. This does not violate the tokio rule; thread stacks are virtual, resident RSS impact is small compared with GPU buffers. Recommended follow-up: ask sparklemotion/gpui-pre to share a single zbus executor or configure Rayon's pool if thread count becomes a budget.

### F11 — Methodology limits
Severity: informational. (a) First paint is Hyprland `mapped_ms` (window-mapped proxy), not pixel-commit; (b) 24 h agent soak was not run (32.5 min max, plus 500k-history idle); (c) the real-session monitor measurement was ad hoc with no geometry captured and other GPU clients present; (d) the machine was shared with the GUI polish worker during some experiments, so variant latency deltas of tens of microseconds are noise; final numbers were re-measured in a quiet window.

## Gate results (final tree)

All commands run in `/home/ncampbell/memtest/informant-t26` with `CARGO_TARGET_DIR=/home/ncampbell/memtest/target-t26`:

| Gate | Result |
|---|---|
| `cargo fmt --all --check` | pass (after formatting `benches/performance.rs`) |
| `cargo build --all-targets --all-features` | pass |
| `cargo test --all-features` | pass: 450 lib (1 ignored) + 17 CLI + 1 doc |
| `cargo clippy --all-targets --all-features --locked` | pass |
| `cargo clippy --no-default-features --all-targets` | pass |
| `cargo clippy --no-default-features --features tray --all-targets` | pass |
| `cargo test` (default gui+tray) | pass: 444 lib (1 ignored) + 17 CLI + 1 doc |
| `cargo test --no-default-features` | pass: 328 lib (1 ignored) + 17 CLI + 1 doc |
| `cargo test --no-default-features --features tray` | pass: 337 lib (1 ignored) + 17 CLI + 1 doc |
| `cargo audit` | pass (exit 0): no vulnerabilities; 6 allowed unmaintained warnings (`chrono`, `paste`, `ttf-parser`, `zbus_names`, `zvariant`, `zvariant_derive`) |
| `cargo deny check` | pass (exit 0): duplicate-crate warnings only |

## Criterion benches (release)

Release fat-LTO build (`cargo bench --bench performance --locked --offline`, criterion raw output in `/home/ncampbell/memtest/target-t26/t26-probe/bench-final.txt`):

| Bench | Time (95% CI) |
|---|---|
| `rule_matches_1k_rules` (match over 1,000 rules) | 7.4515 us (7.3898-7.4992 us) |
| `query_parse` (`Query::parse` of the long token string) | 674.30 ns (671.36-677.06 ns) |
| `coalesce_key_lookup` (full 32-open/500-retained prompt queue) | 322.62 ns (320.97-324.41 ns) |
| `buckets_50k_hour` (50,000 events into hour buckets) | 397.13 us (394.04-400.64 us) |
| `buckets_50k_day` (50,000 events into day buckets) | 335.59 us (332.85-338.41 us) |

Criterion's comparison against the earlier thin-LTO baseline in the same target dir reported `rule_matches_1k_rules` 35.6% faster, `query_parse` unchanged, and `coalesce_key_lookup` (+22.8%) and the 50k bucket benches (+67-74%) slower. The absolute values are sub-microsecond for lookup/parse and sub-half-millisecond for 50k-event aggregation, so none of these alter the fat-LTO adoption decision (driven by RSS); they are code-layout/load-sensitive microbenchmarks and worth re-checking only if a UI path becomes hot.
