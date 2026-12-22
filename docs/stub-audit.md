# Stub and placeholder cleanup audit (T29)

Base: isolated copy `/home/ncampbell/memtest/informant-t29`, cut from repository HEAD
`b065e8a` with the staged prefix fix present in the index (`src/adapters/primary/gui/{error_text.rs,mod.rs,rules.rs,blocklists.rs,profiles.rs}`).
Build output went to `/home/ncampbell/memtest/target-prefix`. The staged prefix fix
was left staged and untouched; all changes in this audit are unstaged working-tree
edits (plus this document).

The sweep covers `src/` in the single `informant` crate. Tests inside `src/` were
inspected where narrowing visibility affected them; `tests/` and `benches/` were
checked for references to every removed or narrowed item.

## Method

- Ran the exact marker searches from the task brief across `src/`, then a broader
  case-insensitive sweep for `TODO|FIXME|HACK|XXX` and `placeholder`.
- Traced each F-05 public item from `docs/integration-audit.md` to every reference
  in `src/`, `tests/` and `benches/`.
- Checked the prompt window's HTML/CSS/tests against `reference/Connection_Alert.png`
  before deciding whether to wire or remove the two disabled header buttons.
- Checked every module doc that mentions windows, profiles or the tray against the
  current code, including `src/adapters/primary/tray/mod.rs`.
- Ran the full gate set (see Validation).

## Stub and marker sweep

Searches were run from the repository root over `src/`:

| Pattern | Matches before cleanup | Matches after cleanup |
|---|---|---|
| `todo!()` | 0 | 0 |
| `unimplemented!()` | 0 | 0 |
| `panic!("not implemented")` | 0 | 0 |
| `panic!("unimplemented")` | 0 | 0 |
| `unreachable!("stub")` | 0 | 0 |
| `// TODO` | 1 (`prompt/view.rs:285`) | 0 |
| `// FIXME` | 0 | 0 |
| `// HACK` | 0 | 0 |
| `// XXX` | 0 | 0 |
| `Default::default() // placeholder` | 0 | 0 |
| Broad `TODO|FIXME|HACK|XXX` (case-insensitive, any context) | 1 | 0 |
| `placeholder` (case-insensitive, informational) | 12 | 12 |

The 12 `placeholder` hits are not stub markers: `placeholder="Search connections"`
HTML attributes in `monitor/html.rs` and its fixture snapshots,
`application::activity_chart::placeholder_stats` (the real "—" tiles shown before
history loads), the `:placeholder-shown` entry in the CSS deny-list test, and a
test assertion that an old placeholder string is gone.

### Match: `src/adapters/primary/gui/prompt/view.rs:285`

Before:

```rust
// TODO(T22): enable the add-user-rule and advanced-editor buttons once
// the rules editor has a backend to open; they ship disabled until then.
```

The marker sat directly above `render_body`, which rendered two disabled header
buttons in the prompt card's `p-strip` toolbar:

- `#p-user-rule` ("Add rule for a user", `p-icon-btn-off`, `disabled`)
- `#p-advanced` ("Advanced rule editor", `p-icon-btn-off`, `disabled`)

**Decision: remove the two inert buttons and the marker; keep `#p-info`.**

Reasoning:

- `reference/Connection_Alert.png` shows three toolbar icons (person-add, info,
  pencil). The two removed buttons therefore match the reference, but the
  reference cannot be wired here without new backend/cross-window surface.
- T22 shipped the real rules editor inside the **monitor** window
  (`src/adapters/primary/gui/rules.rs`). The prompt window is a separate process
  with no rules-editor entity, no editor model, and no IPC request that opens the
  monitor on a prefilled rule or editor. Wiring `#p-advanced` would require a new
  cross-window feature (launch/IPC from the prompt process into the monitor with a
  pre-created `RuleEditorState`), which the task excludes.
- `#p-user-rule` has no backend either, but the rule model is not the obstacle:
  `Operand::UserId`/`Operand::UserName` exist (`src/domain/rule.rs:94-95`, evaluated
  at `:469` against `Connection.uid`, `src/domain/connection.rs:94`), and the T22
  editor already has a "User id" field that compiles to
  `Operator::simple(Operand::UserId, ...)` (`src/application/rules_editor.rs:63-64,219-223`,
  rendered by `src/adapters/primary/gui/rules_html.rs:482-502`). What is missing is on
  the prompt side: `PromptViewDto` (`src/application/ipc.rs:442-461`) carries no
  `uid`, and `prompt/client.rs` sends only `PromptView`, `Snapshot` and
  `AnswerPrompt`, so the prompt process never sees the owning user and cannot save
  a rule. (Corrected after the independent T29 evaluation; the first draft of this
  audit blamed the rule model, which was wrong.)
- A disabled button that can never become enabled is a placeholder in shipped UI.
  Removing the two buttons, their two now-unused SVG symbols
  (`#p-personadd`, `#p-pencil`), their dead CSS rule
  (`.p-icon-btn-off`, `assets/css/prompt.css`), and updating the rendered
  snapshot in `src/adapters/primary/gui/prompt/tests.rs:95` leaves the prompt
  card with the functional Details toggle only.

Changed files:

- `src/adapters/primary/gui/prompt/view.rs:285-297` (marker removed, symbols and
  two buttons removed; `#p-info` remains in `p-strip`)
- `src/adapters/primary/gui/prompt/tests.rs:95` (snapshot updated)
- `assets/css/prompt.css` (removed unused `.p-icon-btn-off` rules)

No test asserted the two buttons independently; the snapshot test
`snapshot_renders_the_prompt_card_for_a_fixture` now pins the reduced toolbar.

## Dead or test-only public API (T28 F-05)

The audit named 12 locations. Two additional orphaned items surfaced while deleting
the blocklists dev window (`BlocklistsError` and the blocklists `WINDOW_TITLE`); both
were removed with it.

| Item | Old location | Disposition | New location / notes |
|---|---|---|---|
| `run_blocklists_window` | `gui/blocklists.rs:426` (audit :417) | Deleted | No CLI subcommand or monitor path reached it; the monitor mounts `BlocklistsView` directly (`gui/monitor/shell.rs:719-738`). Its identity test was removed too. |
| `BlocklistsError` | `gui/blocklists.rs:46` | Deleted | Only used by `run_blocklists_window`. |
| `WINDOW_TITLE` (blocklists) | `gui/blocklists.rs:38` | Deleted | Only used by the deleted dev window and its identity test. |
| `PromptQueue::auto_answered` | `domain/prompt.rs:368` | Narrowed | `#[cfg(test)] pub(crate)` at `domain/prompt.rs:368-369`; still used by the retention test at `prompt.rs:768`. |
| `PromptFlow::slot_count` | `application/prompt_flow.rs:239` | Narrowed | `#[cfg(test)] pub(crate)` at `application/prompt_flow.rs:238-240`; tests in `prompt_flow/tests.rs`. |
| `ConnectionsModel::event_count` | `application/connections_model.rs:81` | Narrowed | `#[cfg(test)] pub(crate) const fn` at `connections_model.rs:85-87`; used by model tests and `monitor/shell.rs:1563` test. |
| `ConnectionsModel::ingest_parts` | `application/connections_model.rs:151` | Narrowed | `#[cfg(test)] pub(crate)` at `connections_model.rs:157-158`; live/stored paths use `ingest_live`/`ingest_stored`. Test-only imports `EventRow`, `RowFacts`, `RuleName` gated at `connections_model.rs:21,24,28`. |
| `SwitchState::is_on` | `application/rules_view.rs:213` | Narrowed | `#[cfg(test)] pub(crate)` at `rules_view.rs:212-214`; the HTML renderer matches variants directly. |
| `SwitchState::is_pending` | `application/rules_view.rs:219` | Narrowed | `#[cfg(test)] pub(crate)` at `rules_view.rs:219-221`. |
| `settle_toggle` | `application/rules_view.rs:462` | Narrowed | `#[cfg(test)] pub(crate)` at `rules_view.rs:463-465`; the GUI reloads rules from the agent after a toggle, so no production caller exists. Kept because the test asserts the settled/reverted contract; not forced into `rules.rs`. |
| `CountryLookup::cached_len` | `application/country_lookup.rs:221` | Narrowed | `#[cfg(test)] pub(crate)` at `country_lookup.rs:220-222`. |
| `DaemonLinkAdapter::pending_len` | `adapters/secondary/daemon_link/mod.rs:186` | Narrowed | `#[cfg(test)] pub(crate)` at `daemon_link/mod.rs:185-187`; used by `adapters/primary/grpc/tests.rs`. |
| `ChildWindowLauncher::live_count` | `adapters/secondary/window_launcher/mod.rs:128` | Narrowed | `#[cfg(test)] pub(crate)` at `window_launcher/mod.rs:127-129`. |
| `SqliteStore::open_in_memory` | `adapters/secondary/sqlite/mod.rs:95` | Narrowed | `#[cfg(test)] pub(crate)` at `sqlite/mod.rs:127-128`; used by `sqlite/activity.rs` and `sqlite/tests.rs`. |

All narrowed items keep their doc comments and tests; `#[cfg(test)]` keeps them out
of non-test builds and therefore out of the public library surface. No test was
weakened or deleted to make an item look used, and no `#[allow]`/`#[expect]` was
added.

## `visible_range` (T20 carry-forward)

```rust
#[cfg(test)]
pub(super) fn visible_range(..) -> Range<usize>
```

in `src/adapters/primary/gui/monitor/list.rs` was used only by its own unit test.
The production list is a `uniform_list` whose virtualization is internal, and no
HTML fallback called `visible_range` despite the old doc comment claiming one did.

**Decision: dropped** `visible_range`, its `clamp_index` helper, the
`std::ops::Range` import, and the self-test
`visible_range_handles_edges_and_scrolling`. Real windowing coverage already lives
in the headless list tests `fifty_thousand_events_build_only_a_screenful_of_rows`
and `scrolling_moves_the_window_without_building_every_row` in
`monitor/shell.rs:1543` and `monitor/shell.rs:1587`, which assert which rows the
list actually builds.

## F-10 duplicated history path resolver

One resolver now lives in the always-compiled SQLite secondary adapter:

- `src/adapters/secondary/sqlite/mod.rs:50` —
  `pub(crate) fn history_path(lookup: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf>`
  is the pure path computation (relative/empty values ignored, `XDG_STATE_HOME`
  preferred, `HOME/.local/state` fallback).
- `src/adapters/secondary/sqlite/mod.rs:68` — `pub(crate) fn default_history_path()`
  reads the process environment and calls `history_path`; gated
  `#[cfg(feature = "gui")]` because only window code uses it, so no-gui builds have
  no dead function.
- Tests: `path_tests` at `sqlite/mod.rs:298-340` (absolute state home, HOME
  fallback, relative/empty/absent rejection).

Call sites updated:

- `src/adapters/primary/agent/config.rs:119` uses `sqlite::history_path` with its
  injected `env` closure; existing config tests still cover XDG/fallback/missing
  state home.
- `src/adapters/primary/gui/monitor/shell.rs:283,407,494` use
  `default_history_path()` (import at `:30`).
- `src/adapters/primary/gui/rules.rs:274` uses `default_history_path()` (import at
  `:33`); its local copy is deleted.
- `src/adapters/primary/gui/monitor/client.rs` has no production caller left; its
  `history_path_prefers_state_home` test imports the shared function under
  `#[cfg(test)]` at `:11-12`.

No trait was added and `domain/` is untouched.

## Stale documentation

- `PROGRESS.md:191` (T28 F-08): removed "Still unreachable by design:
  `ProfileCommands::switch` (T23)" and recorded that `ProfileCommands::switch` is
  dispatched by `Command::SwitchProfile` in `application/ipc_commands.rs`, and
  triggered from the GUI profile dialog and tray menu.
- `PROGRESS.md:192`: replaced "the Profiles tab is still a placeholder until T23"
  with the current per-slot mount list (`BlocklistsView`, `RulesView`,
  `ProfilesView`).
- `PROGRESS.md:188`: `adapters/primary/` list now names `agent` and the monitor,
  prompt, rules, profiles and blocklists views.
- `src/adapters/primary/gui/mod.rs:1-6`: module doc now describes the full window
  set, not only the theme and gallery.
- `src/adapters/primary/gui/gallery.rs:3-5`: "the real windows will set them" is
  now "the real windows set them".
- `src/adapters/primary/tray/mod.rs:1-14`: checked against the code and left as is.
  `adapters/primary/agent/tray.rs:65` calls `TrayService::spawn_or_skip`;
  `resolve_start` (tray/mod.rs:75-88) logs the missing host once at warning level and
  returns `Ok(None)`; `From<ksni::Error>` maps watcher/"won't show" errors to
  `TrayError::NoHost`; `TrayService::spawn` returns `NoHost` for callers that want
  it. The module doc matches the code, so no edit was needed. (T28 F-03 had already
  fixed the earlier stale wording.)

## Cheap carry-forwards

- `src/adapters/primary/gui/gallery.rs:227`: `run_gallery` now reads
  `detect_reduced_motion(|key| std::env::var(key).ok())` instead of passing a
  literal `false` to `open`; the doc comment mentions
  `INFORMANT_REDUCE_MOTION`.
- `src/adapters/primary/gui/blocklists.rs:263`: already called
  `detect_reduced_motion` at HEAD (`HEAD:src/adapters/primary/gui/blocklists.rs:279`
  is the `detect_reduced_motion` line); the brief's "literal `false`" note was
  stale, so no edit was made.
- `src/adapters/primary/gui/css_tests.rs`: added `RULES_CSS` (import at `:5`) to
  all three stylesheet scanners — reduced-motion keyframes (`:104`), custom-property
  declarations (`:220,267`), and the `docs/css-techniques.md` deny-list (`:267`).

## Deliberately left

- Behaviour findings owned elsewhere, as required by the task:
  - unbounded agent rules cache (T26 F5);
  - `decided_by` missing from `EventDto` (T21);
  - static-Deny `AskRule` deadline default instead of the daemon `DefaultAction`
    (T28 F-02);
  - `utc_offset_secs` fixed to 0 (T28 F-07);
  - `PostAlert` alerts buffered but not surfaced (T28 F-06);
  - monitor cold-start budget miss (T26);
  - zoom-through-text splash (T19) — owned by T19 at audit time; it has since
    shipped as a native GPUI alpha-cutout overlay with a hold-then-zoom reveal
    (see `docs/css-techniques.md`). The reveal has since been measured live in
    a release build (3 splash runs, 2 no-splash baselines): overlay painted on
    every frame, hold 325.6-376.3 ms (floor-limited), zoom 1065.7-1093.0 ms and
    no per-frame cost over the baseline (zoom p50 36.7-37.4 ms against
    36.5-36.6 ms). Every frame interval in every run exceeded 16.7 ms, so the
    120 Hz / 8.3 ms budget stays unclaimed; see `docs/performance.md`;
  - optional Control Center window (T30) and connection map (T31).
- `gui/blocklists.rs` `view_api_is_reachable` test: its four methods are all called
  by the monitor shell (`monitor/shell.rs:723-728`), so the test is redundant but
  not a dead-API signal. Left to keep the change bounded.
- `placeholder_stats` in `application/activity_chart.rs:551` is the real "—" stat
  tile shown before history loads, not a stub; left unchanged.
- The other stylesheets (`monitor.css`, `activity.css`, `blocklists.css`,
  `profiles.css`) are not in `css_tests.rs`; only `rules.css` was named in this
  task's brief. `activity.css` has its own banned-word test in
  `monitor/chart.rs:461`.
- `PROGRESS.md` T29 row status was not flipped; the orchestrator merges and commits
  this work after its evaluation.
- The staged prefix fix remains staged, untouched; no commit was created.

## Follow-ups handed back

1. Prompt window rule-entry buttons: restoring the reference's person-add/pencil
   controls needs a cross-window feature (a prompt → monitor launch/IPC that opens
   the T22 rule editor prefilled from the prompt's connection). The pencil needs
   only that. The person-add additionally needs a `uid` field on `PromptViewDto`
   (`src/application/ipc.rs:442-461`) and a way for the prompt process to save a
   rule; the user operand itself already exists (`Operand::UserId`, editor field
   "User id"). Add them together if desired; do not re-add disabled placeholders.
2. Optionally extend the `css_tests.rs` scanners to the remaining four
   stylesheets; `rules.css` now has parity with `prompt.css`.
3. Optionally drop the redundant `view_api_is_reachable` test in
   `gui/blocklists.rs`; the methods are exercised through the monitor shell.
4. Optionally revisit `settle_toggle` and `SwitchState::is_on`/`is_pending`;
   they are pure helpers kept for their unit tests. If a future GUI needs local
   optimistic settlement instead of a reload, it can promote them back with a real
   caller.

## Validation

Gates run from `/home/ncampbell/memtest/informant-t29` with
`CARGO_TARGET_DIR=/home/ncampbell/memtest/target-prefix` unless noted.

| Gate | Command | Exit | Observed result |
|---|---|---|---|
| Format | `cargo fmt --all --check` | 0 | clean |
| Build, all features | `cargo build --all-targets --all-features` | 0 | finished dev profile |
| Tests, all features | `cargo test --all-features` | 0 | lib 516 passed, 1 ignored; main 0; cli 19; wiring 1; doc 1 |
| Clippy, all features | `cargo clippy --all-targets --all-features --locked` | 0 | no warnings |
| Clippy, no default features | `cargo clippy --no-default-features --all-targets` | 0 | no warnings |
| Clippy, tray only | `cargo clippy --no-default-features --features tray --all-targets` | 0 | no warnings |
| Tests, default features | `cargo test` | 0 | lib 508 passed, 1 ignored; main 0; cli 19; wiring 1; doc 1 |
| Tests, no default features | `cargo test --no-default-features` | 0 | lib 371 passed, 1 ignored; main 0; cli 19; wiring 1; doc 1 |
| Tests, tray only | `cargo test --no-default-features --features tray` | 0 | lib 380 passed, 1 ignored; main 0; cli 19; wiring 1; doc 1 |
| Supply-chain policy | `cargo deny check` | 0 | advisories ok, bans ok, licenses ok, sources ok (duplicate-crate warnings only) |
| Vulnerability audit | `cargo audit` | 0 | 6 allowed warnings (unmaintained), no vulnerabilities |
| GPU-free no-default tree | `cargo tree --no-default-features -e normal \| grep -icE 'gpui\|wgpu\|sparklemotion'` | 0 | `0` |
| `maxminddb` absent by default | `cargo tree -e normal \| grep -ic maxminddb` | 0 | `0` |

The single ignored test in each run is the existing real-bus test that needs a live
session daemon. This change adds three `history_path` unit tests in `sqlite/mod.rs`
and removes two self-referential tests
(`window_identity_matches_the_desktop_file_convention` in blocklists,
`visible_range_handles_edges_and_scrolling` in list). The all-features baseline of
513 library tests in the T28 audit predates the staged prefix fix and the hidden
wiring fixes merged on the way to `b065e8a`, so the 513 → 516 difference is not
only this task's tests.
