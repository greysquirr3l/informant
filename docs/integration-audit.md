# Integration wiring audit (T28)

Base: isolated copy `/home/ncampbell/memtest/informant-t28`, cut from repository HEAD
`9bf6d83`. Build output went to `/home/ncampbell/memtest/target-t28`.

This audit covers the single `informant` crate and binary. Informant replaces `opensnitch-ui`;
opensnitchd is not touched. The audit checks that compiled modules are actually connected to the
running binary and to each other, not just unit-tested in isolation.

## Method

- Read `tasks/T28-integration-wiring.md`, `CLAUDE.md`, `PROGRESS.md` (Accumulated Learnings and
  Codebase State), `src/main.rs`, `src/lib.rs` and the module declarations.
- Enumerated every public item in `src/` (883 declarations via a script over all `.rs` files) and
  checked each against non-comment references in source, tests and benches.
- Enumerated every trait declared in `application/` and `adapters/` and traced its production
  implementation to the place the runtime constructs and passes it.
- Traced every `tokio::spawn`, `thread::spawn`, `JoinHandle` and `spawn_blocking` call to its
  owner, shutdown path or cancellation path.
- Traced configured inputs (CLI flags, XDG paths, `config.toml`, profiles, blocklists, feature flags)
  to the code that consumes them.
- Checked every boundary error conversion (`From`/`TryFrom`, `map_err`, thiserror `#[from]`).
- Checked the task's router/handler bullets against the crate: no HTTP server or router exists, so
  those bullets are recorded as N/A with evidence.
- Added a black-box integration test, `tests/wiring.rs:196`
  (`primary_flow_agent_cli_ipc_history_and_mode_persistence`), that starts the real
  `informant agent` entry point in an isolated XDG layout and drives it through the `informant`
  CLI over the window IPC socket.
- Ran the full gate set (see Validation). No warnings, failures or suppressed findings.

## Findings summary

| ID | Finding | Severity | Status |
|---|---|---|---|
| F-01 | Agent wrote history to `$XDG_DATA_HOME/informant/history.db` while monitor and rules read `$XDG_STATE_HOME/informant/history.sqlite3` | High | Fixed |
| F-02 | `AskRule` outer deadline applies the static Deny fallback instead of the daemon's `DefaultAction` | Medium | Reported, not fixed |
| F-03 | Dead public `CliError::NotWiredYet` variant and stale tray module doc | Low | Fixed |
| F-04 | Tray command consumer task had no drop guard when its owning task was cancelled | Low | Fixed |
| F-05 | Test-only or unreachable public API surface (dev window entry point, helper accessors) | Low | Reported, not fixed |
| F-06 | `PostAlert` records are buffered but never surfaced; only logged | Low | Reported, not fixed |
| F-07 | `utc_offset_secs` is hard-coded to 0 in agent and monitor | Low | Documented limitation |
| F-08 | Stale documentation: `PROGRESS.md:191` says `ProfileCommands::switch` is unreachable | Info | Reported, not fixed |
| F-09 | `AgentError` reaches `CliError` as a string | Info | Accepted; boundary reviewed |
| F-10 | Duplicate `default_history_path` logic in monitor and rules | Info | Reported, not fixed |

No critical or high-severity findings remain after F-01. F-02 is fail-closed (the daemon's own
120 s default is not used; the UI still answers Deny), which is why it is Medium rather than High.

---

## Detailed findings

### F-01 — History database path mismatch (High, fixed)

- **Location (before fix):** `src/adapters/primary/agent/config.rs:116-121` wrote
  `$XDG_DATA_HOME/informant/history.db`; readers use
  `src/adapters/primary/gui/monitor/client.rs:68-78` and
  `src/adapters/primary/gui/rules.rs:266-276`, both resolving
  `$XDG_STATE_HOME/informant/history.sqlite3` (fallback `$HOME/.local/state`).
  The event-store contract in `tasks/T09-event-store-sqlite.md:59` and `docs/performance.md:18`
  use `history.sqlite3` under the state directory; `tasks/T32-agent-runtime-assembly.md:20`
  named the data directory, which is the inconsistent side.
- **Impact:** The agent wrote a different file from the one every reader opened. In a real
  session, the monitor's initial history list, the activity chart and the rules manager's usage
  columns would always see "no history" while the agent kept a database at the other path. Nothing
  failed at startup, so the disconnected path was silent.
- **Fix applied:** `src/adapters/primary/agent/config.rs:110-126` now resolves the history path to
  `$XDG_STATE_HOME/informant/history.sqlite3` (fallback `$HOME/.local/state/informant/history.sqlite3`),
  uses a dedicated `AgentError::NoStateDir` (`config.rs:23-25`), and updated the config unit tests
  (`config.rs:157-225`). `docs/runbook.md:92-94` now names the state directory for history.
  The new integration test asserts the file is created there and that the old
  `$XDG_DATA_HOME/informant/history.db` path is not created
  (`tests/wiring.rs:227-238`).
- **Recommended follow-up:** factor the two duplicated reader path functions (see F-10) and the
  agent resolver onto one shared helper so the three sites cannot drift again.

### F-02 — `AskRule` deadline uses static Deny instead of the daemon's default action (Medium, reported)

- **Location:** `src/application/ask_rule.rs:40-46` (`AskLimits::default().default_verdict = Deny`),
  `src/application/ask_rule.rs:95-105` (outer `tokio::time::timeout` applies
  `self.limits.default_verdict`), wired at `src/adapters/primary/agent/runtime.rs:256`.
  The daemon's default is parsed in `src/adapters/primary/agent/ports.rs:80` and passed to
  `PromptFlow::set_default_decision` at `ports.rs:463-466`, so only the queue's own
  `on_tick` auto-answer path (`src/application/prompt_flow.rs:382`) uses it.
- **Impact:** The outer `AskRule` timeout starts before the prompt's 30 s deadline and normally
  fires first, so an unanswered prompt resolves with the static `Deny` even when the daemon's
  `Subscribe` config says `DefaultAction: allow`. The result is fail-closed and daemon-safe, but it
  ignores a configured daemon policy.
- **Why not fixed here:** Threading a runtime-updated default verdict into `AskRule` changes the
  timeout and decision contract used by the gRPC tests; the audit keeps the code change bounded.
- **Recommended fix:** carry the parsed `DefaultAction` in a shared cell (for example an
  `Arc<AtomicU8>` or a narrow `DefaultDecision` port on `AskRule`) that `ConfigSink::replace`
  updates, and read it in `AskRule::handle`'s timeout arm. A smaller alternative is to make the
  outer `AskLimits` deadline strictly larger than `PromptFlow`'s queue deadline (for example
  32 s vs 30 s) so the flow's dynamic `on_tick` answer always wins; that trades one race for
  another if a tick is delayed, so the shared cell is the safer fix.

### F-03 — Dead public `CliError::NotWiredYet` variant and stale tray doc (Low, fixed)

- **Location:** `src/adapters/primary/cli/commands.rs:87-90` (old variant) and
  `src/adapters/primary/tray/mod.rs:12-14` (old module doc claiming `run_agent` is still a
  `NotWiredYet` hook).
- **Impact:** After T32 wired every subcommand, nothing constructed `NotWiredYet`; it remained a
  public error variant and mapping arm, and the tray docs described a runtime that no longer
  existed. This is a public surface with no producer.
- **Fix applied:** removed the variant and its `exit_code` arm from
  `src/adapters/primary/cli/commands.rs`; exit code 3 now maps only to `GuiDisabled`. Updated the
  tray module doc (`src/adapters/primary/tray/mod.rs:13-14`) and the stale task reference in
  `src/adapters/primary/blocklist_scheduler.rs:5-8`.

### F-04 — Tray consumer task ownership on cancellation (Low, fixed)

- **Location:** `src/adapters/primary/tray/mod.rs:242-246` and `:329-333`.
- **Impact:** `TrayService::spawn` spawns a command-consumer task and retained its
  `JoinHandle`, but the handle had no `Drop` guard. `TrayService::shutdown` aborted and awaited
  it during normal shutdown. If the owning agent tray task is cancelled by its grace timeout before
  `shutdown` runs, the task-local `TrayService` would drop its `JoinHandle` and detach the consumer
  until the runtime itself was destroyed. The process did not outlive the runtime, but the task was
  not owned for that short window.
- **Fix applied:** added a private `ConsumerGuard` around the `JoinHandle`
  (`src/adapters/primary/tray/mod.rs:216-239`) whose `Drop` aborts the task; `TrayService::shutdown`
  now aborts and awaits through the guard. Existing tray tests still pass.

### F-05 — Test-only or unreachable public API surface (Low, reported)

- **Locations and status:**
  - `src/adapters/primary/gui/blocklists.rs:417` — `run_blocklists_window` is a standalone
    development window entry point not reachable from any CLI subcommand or from the monitor
    (the monitor mounts `BlocklistsView` directly in `src/adapters/primary/gui/monitor/shell.rs:726-733`).
    Its only production-style reference is the function-pointer identity check in its own test at
    `blocklists.rs:471`, and it uses the monitor's `APP_ID` constant. Recommended: delete it and
    `BlocklistsError` if no future task needs a standalone window, or route it through a
    hidden CLI flag if it is a supported developer surface.
  - `src/domain/prompt.rs:368` — `PromptQueue::auto_answered` is used only by its unit test.
  - `src/application/prompt_flow.rs:239` — `PromptFlow::slot_count` is a test observation helper.
  - `src/application/connections_model.rs:81` and `:151` — `event_count` and `ingest_parts` are
    referenced by tests (and `ingest_parts` by the live path only through its own wrapper); verify
    whether they should stay public or become `pub(crate)`/test-only.
  - `src/application/rules_view.rs:213`, `:219`, `:462` — `SwitchState::is_on`,
    `SwitchState::is_pending` and `settle_toggle` are used only by tests; the rendered HTML uses
    the `SwitchState` enum directly.
  - Test-only accessors that are intentional test seams: `CountryLookup::cached_len`
    (`src/application/country_lookup.rs:221`), `DaemonLinkAdapter::pending_len`
    (`src/adapters/secondary/daemon_link/mod.rs:186`), `ChildWindowLauncher::live_count`
    (`src/adapters/secondary/window_launcher/mod.rs:128`) and `SqliteStore::open_in_memory`
    (`src/adapters/secondary/sqlite/mod.rs:95`).
- **Impact:** No runtime path is broken by these, but the public surface claims APIs that the
  binary never exercises. The audit script found no `pub` item with zero references at all; these
  are the items whose references are test-only or self-test identity references.
- **Resolution (T29):** `run_blocklists_window`, `BlocklistsError` and the blocklists
  `WINDOW_TITLE` are deleted, and the test-only accessors are now `#[cfg(test)] pub(crate)`:
  `PromptQueue::auto_answered`, `PromptFlow::slot_count`, `ConnectionsModel::event_count` and
  `ingest_parts`, `SwitchState::is_on`/`is_pending`, `settle_toggle`, `CountryLookup::cached_len`,
  `DaemonLinkAdapter::pending_len`, `ChildWindowLauncher::live_count` and `SqliteStore::open_in_memory`.
  `ToggleSettlement` (`src/application/rules_view.rs`) was left public by that pass and is
  gated with its only producer, `settle_toggle`, after the T29 evaluation. Per-item evidence is
  in `docs/stub-audit.md`.

### F-06 — `PostAlert` records are buffered but never surfaced (Low, reported)

- **Location:** `src/adapters/primary/agent/core.rs:190` (`alerts: Mutex<VecDeque<AlertRecord>>`),
  `src/adapters/primary/agent/ports.rs:486-507` (push, bounded by `ALERTS_CAP`), and
  `src/adapters/primary/agent/runtime.rs:296-297` (the only read is a shutdown debug count).
- **Impact:** The gRPC `PostAlert` RPC is correctly decoded and logged (`warn!`/`info!`), but the
  bounded deque has no consumer: no IPC snapshot field, tray label or GUI view reads it. The
  daemon's alerts are therefore only in the tracing log. The buffer is bounded (32, oldest dropped),
  so this is not a leak.
- **Recommended fix:** either expose the recent alerts in the snapshot/tray or drop the deque and
  its allocation; keeping storage with no reader is dead state.

### F-07 — `utc_offset_secs` fixed at zero (Low, documented limitation)

- **Location:** `src/adapters/primary/agent/config.rs:133-135` and
  `src/adapters/primary/gui/monitor/client.rs:57-63`.
- **Impact:** Prompt timestamps and `since:`/`until:` day boundaries use UTC on both sides. The
  project deliberately has no timezone crate; the comments document the limitation. Both agent and
  monitor agree, so there is no mismatch between producers and consumers.
- **Recommended fix:** if local-day semantics matter, add an optional numeric offset to the
  config file and pass it into `FlowConfig` and `ChartNow`; do not read `/etc/localtime` in the
  domain.

### F-08 — Stale wiring note in `PROGRESS.md` (Info, reported)

- **Location:** `PROGRESS.md:191` says `ProfileCommands::switch` is "still unreachable by design
  (T23)".
- **Evidence that it is wired now:** `src/application/ipc_commands.rs:279` dispatches
  `Command::SwitchProfile` to `ProfileCommands::switch`; `src/adapters/primary/agent/ports.rs:222-237`
  implements it; the GUI maps `switch-profile` in `src/adapters/primary/gui/profiles.rs:51`; and
  the tray menu emits `ActionId::SwitchProfile` in `src/application/tray_menu.rs:358`.
  The existing integration test also exercises `SwitchProfile` over IPC
  (`src/adapters/primary/agent/tests.rs:563`).
- **Recommended fix:** update the Codebase State line when the T28 row is updated.

### F-09 — `AgentError` crosses into `CliError` as a string (Info, accepted)

- **Location:** `src/adapters/primary/cli/commands.rs:140` (`CliError::AgentRuntime(error.to_string())`).
- **Review:** `AgentError` is `pub(crate)` inside the crate-private `agent` module, so it cannot
  be exposed in the public `CliError` enum without widening the API. The agent error is only used
  to print one line; losing the typed source chain is not observable to the user. Other boundary
  conversions are correctly typed: gRPC `ConvertError`/`AlertError` map to `tonic::Status`
  (`src/adapters/primary/grpc/error.rs:62`, `alert.rs:34`), `CommandError`/`ProfileError` map to
  `Response` (`src/application/ipc_commands.rs:41-60`), CLI `#![from]` converts `ClientError` and
  `io::Error` (`commands.rs:40-72`), and storage/network adapters map to application errors at
  their boundaries. No change needed.

### F-10 — Duplicated history path resolver (Info, reported)

- **Location:** `src/adapters/primary/gui/monitor/client.rs:65-78` and
  `src/adapters/primary/gui/rules.rs:264-276`.
- **Impact:** Both currently resolve the same `$XDG_STATE_HOME/informant/history.sqlite3` path, but
  the duplication is what let F-01 happen in the agent sitting apart from both. The agent now has
  its own resolver too.
- **Recommended fix:** put one pure path resolver in a shared module (for example a function
  alongside `adapters::secondary::sqlite` or an application path helper) and call it from the agent,
  monitor and rules views.

---

## Public item audit (no dead public functions/types)

The scan over `src/**/*.rs` found **883** `pub` declarations (`fn`, `struct`, `enum`,
`trait`, `type`, `const`, `static`) outside `pub(crate)`/`pub(super)`/`pub(in ...)`.
- **0** had no non-comment reference anywhere in `src/`, `tests/` or `benches/`.
- **15** were referenced only from test code or were test-seam accessors; they are listed in F-05.
  None of those breaks a runtime path. The compiler additionally runs with `warnings = "deny"`,
  `missing_docs = "deny"`, `dead_code_pub_in_binary = "warn"` (see `Cargo.toml` `[lints]`), and
  the three clippy configurations all pass, so no unreachable private item or unused import
  survived either.
- The only `pub` module entry points are `src/lib.rs`: `adapters`, `application`, `domain`.
  `main.rs` imports `informant::adapters::primary::cli` only; the binary exposes no library API of
  its own beyond `main`.

## Port-trait and adapter wiring matrix

Layout note: this project uses the collapsed hexagonal layout described in `CLAUDE.md`; there is
no `ports/` module. Every port trait is declared inline in the application handler that calls it,
and adapters implement it. The matrix below is the audit's replacement for "every port trait has an
adapter wired in `main.rs`".

| Port trait (declaration) | Production implementation(s) | Wired at |
|---|---|---|
| `ask_rule::PromptGateway` (`application/ask_rule.rs:19`) | `FlowGateway` (`adapters/primary/agent/core.rs:115`) over `PromptFlow` (`application/prompt_flow.rs:422`); `ModeGateway` decorator (`application/mode_gateway.rs:49`) | `runtime.rs:247-256` (`ModeGateway::new(FlowGateway(flow), cell, silent)`) |
| `ask_rule::Clock` (`ask_rule.rs:26`) | `SystemClock` (`adapters/primary/agent/clock.rs:21`) | `runtime.rs:220-256`; `build_mode`, `build_blocklists`, `build_flow`, `UiService` |
| `mode_gateway::SilentRecorder` (`mode_gateway.rs:17`) | `SilentEvents` (`agent/core.rs:139`) | `runtime.rs:248-253` |
| `prompt_notify::Notifier` (`prompt_notify.rs:139`) | `DbusNotifier` (`adapters/secondary/notifier/mod.rs:69`), wrapped in `SharedNotifier` (`agent/core.rs:65`) | `runtime.rs:148,157-166,382-392` |
| `prompt_flow::WindowLauncher` (`prompt_flow.rs:41`) | `ChildWindowLauncher` (`adapters/secondary/window_launcher/mod.rs:139`), wrapped in `SharedLauncher` (`core.rs:90`) | `runtime.rs:152-157,391`; `AgentLauncher` impl at `runtime.rs:551` |
| `prompt_flow::NanoClock` (`prompt_flow.rs:50`) | `SystemClock` (`agent/clock.rs:27`) | `runtime.rs:382-392` |
| `prompt_flow::ActionSink` (`prompt_flow.rs:57`) | `PromptFlow` (`prompt_flow.rs:443`) | `runtime.rs:264-266` listener via `start_actions` (`runtime.rs:451-475`) |
| `set_mode::ModeStore` (`set_mode.rs:135`) | `ConfigFile` (`adapters/secondary/config_file/mod.rs:185`) | `runtime.rs:229-241,393-421` |
| `pause_filtering::ModeCommands` (`ipc_commands.rs:74`) | `ModeController` (`application/pause_filtering.rs:200`); `AgentCore` delegates (`agent/ports.rs:138`) | `runtime.rs:238-241,256,265-270`; `Dispatcher` |
| `daemon_link::DaemonLink` (`daemon_link.rs:62`) | `DaemonLinkAdapter` (`adapters/secondary/daemon_link/mod.rs:191`) | `runtime.rs:219,244-245`; `grpc::UiService`; blocklist/profile handlers |
| `blocklist_commands::DueRefresh` (`blocklist_commands.rs:42`) | `BlocklistController` (`blocklist_commands.rs:101`) | `runtime.rs:407-424` (`BlocklistScheduler::spawn`) |
| `blocklist_refresh::{RefreshRead, RefreshWrite, RefreshStore}` (`blocklist_refresh.rs:50-78`) | `BlocklistStore` (`blocklist_store.rs:319,332`); blanket `RefreshStore` | `runtime.rs:406-421` |
| `blocklist_refresh::ListFetcher` (`blocklist_refresh.rs:83`) | `BlocklistFetcher` (`blocklist_fetch.rs:314`) | `runtime.rs:404-413` |
| `blocklist_manage::{BlocklistCatalog, BlocklistRepository, RuleApplier}` (`blocklist_manage.rs:24-52`) | `BlocklistStore` (`blocklist_store.rs:342,348`); `BlocklistRuleLink<DaemonLinkAdapter>` (`blocklist_rules.rs:21`) | `runtime.rs:406-421`; `ports.rs:325-360` |
| `ipc_commands::{PromptCommands, RuleCommands, ProfileCommands, ProfileListSource, ProfileEditor, ProfileNetworkAdmin, SnapshotSource, RuleListSource, PromptViewSource, BlocklistCommands, BlocklistQuery, BlocklistAdmin}` | all implemented for `AgentCore` (`agent/ports.rs:125-437`) except blocklist variants which `AgentCore` delegates (`ports.rs:325-360`) to `BlocklistController` (`blocklist_commands.rs:134-169`) | `runtime.rs:265-270` (`Dispatcher::new(core.clone())`) |
| `ipc_commands::Commands` (`ipc_commands.rs:202`) | blanket impl (`ipc_commands.rs:219`) | `Dispatcher<C>` in `ipc::serve` |
| `ingest_stats::StatsSink` (`ingest_stats.rs:51`) | `AgentCore` (`agent/ports.rs:439`) | `runtime.rs:252-257` (`IngestStats::new(core.clone())`) |
| `sync_config::ConfigSink` (`sync_config.rs:34`) | `AgentCore` (`agent/ports.rs:457`) | `runtime.rs:252-257` (`SyncConfig::new(core.clone())`) |
| `record_alert::AlertSink` (`record_alert.rs:27`) | `AgentCore` (`agent/ports.rs:486`) | `runtime.rs:252-257` (`RecordAlert::new(core.clone())`) |
| `tray_menu::TrayCommands` (`tray_menu.rs:234`) | `AgentCore` (`agent/ports.rs:508`) | `agent/tray.rs:54-70` (`spawn_tray_task` passes `Arc<core>` to `TrayService::spawn_or_skip`) |
| `record_event::EventSink` (`record_event.rs:48`) | `SqliteStore` (`sqlite/mod.rs:176`) | `runtime.rs:365-383` (`open_history` → `HistoryWriter`) |
| `query_events::EventQuery` (`query_events.rs:69`) | `SqliteStore` (`sqlite/mod.rs:197`) | `gui/monitor/client.rs:139-155` (`QueryEvents::page`), `gui/rules.rs:279-288` (`rule_usage`) |
| `activity_chart::ActivityHistory` (`activity_chart.rs:897`) | `SqliteStore` (`sqlite/activity.rs:71`) | `gui/monitor/client.rs:160-184` (`ActivityChart::new(store)`) |
| `profiles::ProfileStore` (`profiles.rs:106`) | `ProfilesStore` (`adapters/secondary/profiles_store.rs:226`) | `runtime.rs:318-337` (`open_profiles`) |
| `profiles::ProfileRuleLink` (`profiles.rs:121`) | `AgentRuleLink` (`agent/profiles.rs:48`) | `runtime.rs:330-333`; shared with `AgentCore.rules` |
| `country_lookup::CountryDatabase` (`country_lookup.rs:95`) | `GeoIpDatabase` behind `geoip` (`adapters/secondary/geoip.rs:191`); `open_configured` returns `Box<dyn CountryDatabase>` | `gui/monitor/shell.rs:1022-1035` (`load_country` → `model.set_country_lookup`, `shell.rs:126-131`) |

Every adapter implementation listed above is constructed in `agent::runtime` or in the CLI/window
entry point and passed to its consumer; no trait implementation is left unconstructed. Internal
non-port traits in secondary adapters (`network_manager::{NetworkManager, ActiveConnection}`,
`blocklist_fetch::HostLookup`, `notification_actions::NotificationSignals`) are private zbus/reqwest
plumbing whose implementations are the zbus proxies/client resolver, and are used by their owning
adapter.

## Background tasks and ownership

Every spawn is listed below with its owner and shutdown path:

| Spawn site | Owner | Shutdown/cancel |
|---|---|---|
| `agent/history.rs:143-171` (`HistoryWriter::spawn`) | `HistoryWriter` in `RunningHandles` | `shutdown(grace)` sends stop, waits bounded, aborts; `Drop` aborts (`history.rs:171-190`) |
| `agent/tasks.rs:52-70` (`spawn_periodic`) | `OwnedTask` for prompt tick and pause tick | `RunningHandles::shutdown` (`runtime.rs:86-104`); `OwnedTask` Drop aborts |
| `agent/profiles.rs:122-154` (network auto-switch consumer) | `NetworkAutoSwitch` + `NetworkManagerWatcher` in `RunningHandles` | `NetworkAutoSwitch::shutdown` (`profiles.rs:76-84`); watcher `Drop`/shutdown aborts |
| `adapters/secondary/network_manager.rs:177-206` (watcher task) | `NetworkManagerWatcher.task` | `shutdown` aborts+awaits (`:208-215`); `Drop` aborts |
| `adapters/primary/grpc/server.rs:92-99` (gRPC server) | `ServerHandle` in `RunningHandles` | `shutdown(grace)` sends stop, waits, aborts, detaches link; `Drop` aborts (`:47-77`) |
| `adapters/primary/ipc/server.rs:104-132` (accept loop + `JoinSet` connections) | `IpcHandle` in `RunningHandles` | `shutdown(grace)` stops accept loop, `abort_all`, bounded reap; `Drop` aborts (`:58-81`) |
| `adapters/primary/notification_actions/mod.rs:105-127` (reader + consumer) | `ActionListener` in `RunningHandles` | `shutdown`/drop aborts both (`:140-150`) |
| `adapters/primary/tray/mod.rs:275-281` (consumer) | `ConsumerGuard` in `TrayService` | `TrayService::shutdown` aborts+awaits; `ConsumerGuard` Drop aborts (F-04 fix) |
| `adapters/primary/agent/tray.rs:54-105` (tray task) | `OwnedTask` in `RunningHandles` (feature `tray`) | `RunningHandles::shutdown`; `OwnedTask` Drop aborts |
| `adapters/primary/blocklist_scheduler.rs:46-68` (timer) | `BlocklistScheduler` in `RunningHandles` | `shutdown(grace)` sends stop, waits, aborts; `Drop` aborts (`:73-97`) |
| `adapters/primary/gui/monitor/live.rs:160-176` (std reader thread) | `LiveFeed` in window state | `LiveFeed::drop` stops flag, drops task, joins thread (`:203-214`) |
| `spawn_blocking` in `agent/history.rs:86,105,122,374-378` | awaited futures | no detached task; shutdown drains |
| `spawn_blocking` in `application/profiles.rs:221,232` | awaited futures | no detached task |
| `spawn_blocking` in `adapters/secondary/blocklist_fetch.rs:254` | awaited future | no detached task |
| `ChildWindowLauncher` `Command::spawn` in `window_launcher/mod.rs:79-96` | `children` deque in launcher; `RuntimeHandles` closes on stop | `shutdown` kills/reaps; `Drop` kills/reaps (`:114-127,148-152`); `RuntimeHandles` also calls `services.launcher.close_children()` (`runtime.rs:291-293`) |

All test-only spawns (`agent/tests.rs`, `ipc/tests.rs`, `prompt_flow/tests.rs`, etc.) are joined in
their tests. No detached spawn remains in production code. Channels are bounded: event ingress
(`EVENT_QUEUE_CAPACITY = 2048`), subscribers (`QUEUE_CAPACITY = 64`), notification action queue
(`32`), tray action queue (`16`), network watcher queue (`8`), tray refresh channel (`8`),
prompt flow has no channel, live feed queue (`256`). Each has an explicit full-queue policy (drop
oldest for events/live/tray actions; drop new and count for notification signals; remove and
resync for slow subscribers; `try_send` for tray refresh).

## Error conversions across boundaries

- **Protobuf → domain:** `TryFrom<pb::Connection>/<pb::Operator>/<pb::Rule>` in
  `adapters/primary/grpc/convert.rs` produce `ConvertError` (`grpc/error.rs`), which implements
  `From<ConvertError> for tonic::Status` (`grpc/error.rs:62`). `AskRule` maps
  `ConvertError` with `?` because the service's error type is `tonic::Status`.
- **Alerts:** `AlertRecord::try_from(pb::Alert)` returns `AlertError`, converted to
  `tonic::Status` at `grpc/alert.rs:34-41`; the RPC applies it with `.map_err(Status::from)`.
- **IPC wire → commands:** `TryFrom<Request> for Command` (`application/ipc_parse.rs:208`) maps
  malformed strings to `DomainError`; `Dispatcher::dispatch` turns both parse failures and
  `CommandError` into `Response::Error` via `From<CommandError> for Response`
  (`application/ipc_commands.rs:51-60`). `From<ProfileError> for CommandError`
  (`ipc_commands.rs:41-49`) preserves `NotFound`/`Unavailable` classes.
- **CLI:** `CliError` uses thiserror `#[from]` for `ClientError` and `io::Error`, and
  explicit mappings for socket errors (`commands.rs:283-297`), rule list failures, window
  failures and agent runtime startup (F-09). `main.rs` downcasts `CliError` to choose the exit
  code and prints the leaf source message once.
- **Domain/application/adapter errors:** `thiserror` everywhere in those layers; `anyhow` appears
  only in `src/main.rs` and the CLI adapter (`src/adapters/primary/cli/commands.rs` uses
  `thiserror`, `main.rs` uses `anyhow::Context`). No `.unwrap()`/`.expect()`/`panic!`
  exists in `src/` (grep returned no matches).
- **Startup ordering:** `AgentConfig::resolve` fails with a specific variant before binding any
  socket; `bind_listeners` removes the daemon socket if the IPC bind fails
  (`runtime.rs:438-449`), and `run_with_listener` releases only sockets it bound.

## Configuration and feature wiring

| Configured input | Consumer | Wiring evidence |
|---|---|---|
| `XDG_RUNTIME_DIR` / `--socket` | daemon gRPC socket (default `/tmp/osui.sock`), IPC socket `<runtime>/informant/agent.sock` | `cli/commands.rs:247-250`, `agent/runtime.rs:143-153`, `ipc/socket.rs:14`, `grpc/socket.rs:100` |
| systemd socket activation (`LISTEN_FDS`/`LISTEN_PID`) | `grpc::from_activation` uses `SocketAddr` when passed, otherwise binds | `agent/runtime.rs:149-155`, `grpc/socket.rs:151-167` |
| `config.toml` `mode` | `ConfigFile::load_checked` → `AppConfig` → `SetMode::restore` on agent start, `SetMode::handle` on IPC/CLI/tray changes | `secondary/config_file/mod.rs:135-160,185-222`, `agent/runtime.rs:229-236` |
| `config.toml` `resume_filtering_at` | `PauseFiltering::pending/resume_if_due/on_startup` on pause timer and startup | `application/pause_filtering.rs:99-190`, `runtime.rs:272-273,489-526` |
| `config.toml` `[geoip] database` | `geoip::open_configured` → `CountryLookup` → `ConnectionsModel::set_country_lookup`; disabled with explanation when feature off or path rejected | `secondary/geoip.rs:40-107`, `gui/monitor/shell.rs:1022-1035`, `application/country_lookup.rs` |
| `profiles.toml` | `ProfilesStore` → `ProfileService`; profile switch/editor/network bindings via IPC/tray/NetworkManager | `agent/runtime.rs:318-337`, `agent/profiles.rs:48-154`, `ports.rs:222-323` |
| `blocklists.toml` + `$XDG_DATA_HOME/informant/blocklists` | `BlocklistStore` → `BlocklistController` → `BlocklistScheduler`/IPC; list refresh applies a `CHANGE_RULE` through `BlocklistRuleLink` | `agent/runtime.rs:397-424`, `ports.rs:325-364`, `application/blocklist_commands.rs`, `secondary/blocklist_rules.rs:21-30` |
| history path | `AgentConfig.history_path` → `SqliteStore::open(ReadWrite)`; readers open `ReadOnly` at the same `$XDG_STATE_HOME/informant/history.sqlite3` | `agent/config.rs:117-121`, `agent/runtime.rs:365-383`, `gui/monitor/client.rs:68-78`, `gui/rules.rs:266-276` (F-01 fix) |
| feature `gui` | gates `gui/*`, `cli::display`, `application::{profile_view,rules_*};` CLI `monitor`/`prompt` return `GuiDisabled` without it | `Cargo.toml`, `adapters/primary/mod.rs`, `application/mod.rs`, `cli/commands.rs:147-236` |
| feature `tray` | gates `adapters/primary/tray` and `agent::tray`; runtime spawns tray task only with feature, otherwise drops refresh receiver | `adapters/primary/mod.rs`, `agent/mod.rs`, `runtime.rs:274-278` |
| feature `geoip` | gates `maxminddb` and real database open; without it `CountryUnavailable::FeatureDisabled` drives monitor disable state | `Cargo.toml`, `secondary/geoip.rs:12-48,184-210`, `gui/monitor/shell.rs:1022` |
| `--socket` overrides | global CLI flag parsed in `args.rs`, passed to agent daemon socket and CLI IPC socket; windows receive the IPC socket from the agent's `ChildWindowLauncher` or CLI `default_socket` | `cli/args.rs`, `cli/commands.rs:244-320`, `window_launcher/mod.rs:28-46`, `runtime.rs:152-157` |
| notification action keys | `ActionKey` parse and `decision_for` map actions; `Details` opens the prompt window | `application/prompt_notify.rs:42-134`, `prompt_flow.rs:340-380`, `notification_actions/mod.rs:56-65` |

## N/A determinations

The task file's router and route-handler registration bullets do not apply to this crate.

- **There is no HTTP server, router, or route table.** `grep` for
  `Router|route(|axum|warp|actix|HttpServer|TcpListener|hyper::server|http::server` over `src/`
  returned no matches. `axum`/`tower-http` appear in the dependency tree only through
  `tonic`/dev-dependencies, not as an informant HTTP listener.
- **The only listeners are Unix-domain sockets:**
  - the daemon-facing gRPC server binds `UnixListener` via `adapters/primary/grpc/socket.rs:100`
    (`listen` at `:116-125`) and serves it with tonic's `UnixListenerStream`
    (`grpc/server.rs:84-99`);
  - the window IPC server binds `UnixListener` via `adapters/primary/ipc/socket.rs:55`
    (`bind(path)`) and accepts connections in `ipc/server.rs:94-132`;
  - a Unix socket is also used by the CLI display preflight only to check connectivity
    (`cli/display.rs:88-96`), and by tests.
- Consequently HTTP security headers, router registration checks, HTTP rate limiting middleware and
  upload MIME/size validation are N/A for the same reason recorded in `docs/security-audit.md`
  (T27): there is no HTTP surface to attach them to. The IPC server does enforce same-UID peer
  credentials (`domain::access::peer_allowed` at `ipc/server.rs:149`), a connection cap, and
  per-connection command replay idempotency.

## Manual feature traces

1. **Agent startup and shutdown.** `src/main.rs:9-28` parses `Cli`, initialises logging and calls
   `cli::run`. `cli/commands.rs:244-262` dispatches `Command::Agent` to `run_agent`
   (`:137-142`) → `agent::run` (`agent/mod.rs:31` re-exports `runtime::run`) →
   `runtime.rs:113-126` builds the current-thread Tokio runtime and runs `run_default`.
   `run_default` resolves `AgentConfig::resolve` (`:145`), checks socket activation
   (`grpc::from_activation` at `:149`), builds `DbusNotifier` and `ChildWindowLauncher`
   (`:151-156`), attempts the session-bus notifier connection (`:157-162`), opens the system bus
   (`:164`) and calls `run_with_listener` (`:166-172`). `run_with_listener` opens settings,
   builds `ModeController`, opens history (`spawn_blocking` `SqliteStore::open` + `HistoryWriter`),
   builds `PromptFlow`, builds the blocklist controller and scheduler, creates subscribers/recent/
   refresh channel/quit notify, opens profiles, builds `AgentCore`/gateway/`UiService`, binds
   daemon + IPC listeners, starts notification actions, gRPC server, IPC server, prompt/pause
   ticks, logs start, spawns tray (when feature) and network auto-switch, then waits on
   `shutdown_signal`/`quit` (`:281-282`). Shutdown calls `RunningHandles::shutdown` in order
   (IPC, gRPC, ticks, scheduler, tray, network, actions, history), closes children, releases
   sockets (`:285-294`). Verified by `agent/tests.rs` harness and the new `tests/wiring.rs`
   (real process start, SIGTERM, socket removal, history file).
2. **gRPC UI server (Ping, AskRule, Subscribe, Notifications, PostAlert).**
   `grpc/service.rs:78-131` implements all five RPCs on `UiService`:
   - Ping: `stats::split` (`grpc/stats.rs:17`) → `IngestStats::handle` → `AgentCore::ingest`
     (`agent/ports.rs:439`) updates stats and publishes events to subscribers and event ingress.
   - AskRule: `Connection::try_from` → `AskRule::handle` (`application/ask_rule.rs:95`) →
     `ModeGateway` (`application/mode_gateway.rs:49`) or `PromptFlow::ask`; builds the reply rule.
   - Subscribe: `subscribe::reply` + `subscribe::snapshot` → `SyncConfig::handle` →
     `AgentCore::replace` (`ports.rs:457`) parses `DefaultAction` and replaces the rule cache.
   - Notifications: `self.link.attach()` + `LinkStream::new` (`grpc/link_stream.rs:35-75`),
     draining daemon replies through `DaemonLinkAdapter::on_reply` and yielding queued
     notifications; `Drop` detaches the link.
   - PostAlert: `AlertRecord::try_from` → `RecordAlert::handle` → `AgentCore::push`
     (`ports.rs:486`) logs and buffers (F-06).
   Verified by `grpc/tests.rs` and `agent/tests.rs` (Subscribe/Ping/Notifications/AskRule).
3. **Notification prompt path.** AskRule in Alert mode reaches `PromptFlow::ask` →
   `plan` → `PromptQueue::submit` → `present` (`prompt_flow.rs:301`) chooses Notification vs
   WindowOnly from `Notifier::supports_actions`; `spec_for` builds the button list.
   `DbusNotifier::show` (`notifier/mod.rs`) receives `ActionInvoked`/`NotificationClosed`, parsed by
   `notification_actions` (`parse` at `:56`) and delivered to `PromptFlow` via `ActionSink`
   (`prompt_flow.rs:443`). `on_action` (`:340`) maps buttons with `decision_for`; the
   `Details` key returns `None` and calls `launcher.open_prompt`; `on_tick` (`:382`) auto-answers
   expired prompts with the flow default decision. `start_actions` is called in
   `runtime.rs:263` with the session-bus connection, and the prompt tick is owned at
   `runtime.rs:271`. Verified by `prompt_flow/tests.rs`, `agent/tests.rs`
   (`agent_prompts_through_notifications_and_answers_ask_rule`), and
   `notification_actions/mod.rs` tests.
4. **IPC server and commands.** `runtime.rs:265-270` starts `ipc::serve` with
   `Dispatcher::new(core.clone())`, shared `Subscribers` and `IpcConfig::for_current_user`.
   `ipc/server.rs:94-132` caps connections (`MAX_CONNECTIONS = 32`), verifies peer uid
   (`:149`, `domain::access::peer_allowed`), handles `SubscribeEvents` before dispatch
   (`:254`), and replays idempotent command ids per connection (`ipc/replay.rs`).
   `application/ipc_commands.rs:251-314` maps every `Command` variant to the narrow port on
   `AgentCore` (including `SwitchProfile` at `:279`), and `ipc_parse.rs:208` parses every
   `Request` variant; `Command` and `Request` variants match 1:1. Window clients:
   `agent_client.rs` (blocking UnixStream), `gui/monitor/client.rs`, `gui/prompt/client.rs`,
   `gui/rules.rs`, `gui/profiles.rs`, `gui/blocklists.rs`. Verified by `ipc/tests.rs`,
   `agent/tests.rs` (snapshot/mode/toggle/profiles/prompt), and `tests/wiring.rs`.
5. **Tray.** `runtime.rs:276` spawns `agent::tray::spawn_tray_task`; it builds `TrayState` via
   `build_tray_state` (`agent/tray.rs:24`) and calls `TrayService::spawn_or_skip`
   (`tray/mod.rs:299`), which uses ksni's `Tray::menu` over `application::tray_menu::build_menu`.
   Menu clicks flow through `ActionSink` → bounded channel (`ACTION_QUEUE = 16`) → consumer
   `TrayCommands::act` on `AgentCore` (`ports.rs:508`) for modes, profiles, pause/resume,
   monitor/prompt launch, allow-denied and Quit. `core.refresh_tray` (`ports.rs:97`) feeds the
   refresh channel; a 60 s timer refreshes relative labels. Missing host/bus degrades to no tray.
   Verified by `tray/mod.rs` tests and `agent/tray.rs` compile path; live tray rendering is not
   exercised in this headless audit (recorded under Unverified).
6. **SQLite event store.** `runtime.rs:365-383` opens the store read-write on
   `spawn_blocking` at `AgentConfig.history_path` and starts `HistoryWriter` with a bounded
   `EventIngress` (2048, drop-oldest). The writer task flushes every 250 ms, prunes hourly, and
   flushes/checkpoints on shutdown (`agent/history.rs:136-184`). Events arrive from Ping via
   `StatsSink::ingest` and from Silent/Deny-all via `SilentEvents::recorded` (`agent/core.rs:139`).
   Readers open the same path `Mode::ReadOnly`: `gui/monitor/client.rs` for history pages and
   activity chart, `gui/rules.rs:279` for rule usage. F-01 fixed the writer path to match the
   readers. Verified by `sqlite/tests.rs`, `agent/tests.rs`
   (`stopping_the_agent_releases_sockets_and_flushes_history`), and `tests/wiring.rs` (history file
   created at the shared path on real startup).
7. **Blocklist subscriptions.** `runtime.rs:397-424` builds `BlocklistStore` (metadata + one data
   directory per subscription), `BlocklistFetcher` (HTTPS-only, SSRF-guarded, bounded), and
   `BlocklistRuleLink` over the shared daemon link; `BlocklistScheduler::spawn` owns the due-refresh
   timer. IPC commands are served by `BlocklistController` (`application/blocklist_commands.rs:134-190`)
   through `AgentCore`'s delegating impls (`ports.rs:325-364`). Refresh downloads into the
   subscription directory and applies the list rule with `ConfigAction::ChangeRule`
   (`secondary/blocklist_rules.rs:21-30`). GUI blocklists view maps toggle/refresh/add to the
   matching IPC requests (`gui/blocklists.rs:70-88`). Verified by `blocklist_store/fetch/commands`
   unit tests and `agent_ipc_edits_profiles_bindings_and_auto_switch`-style agent IPC tests;
   network fetch is not run live in this audit.
8. **Profiles.** `runtime.rs:318-337` opens `ProfilesStore` and `ProfileService` sharing the
   agent's rule cache and async edit lock with `AgentRuleLink`. IPC profile ports are implemented
   at `ports.rs:222-323`; tray profile switching is `ActionId::SwitchProfile` at
   `ports.rs:520`; the GUI profile view maps its actions at `gui/profiles.rs:51-56,608,667`.
   Network auto-switch opens the system bus in `runtime.rs:164,279` and `NetworkManagerWatcher`
   (`secondary/network_manager.rs:158`) feeds `ProfilesService::network_changed` from
   `agent/profiles.rs:96-154`. Verified by `profiles` unit tests and agent IPC profile tests.
9. **Monitor window.** `cli/commands.rs:151-176` dispatches `monitor` → display preflight →
   `gui::monitor::run_monitor` (`gui/monitor/mod.rs:86`) → `open` sets `WindowOptions.app_id`
   (`monitor`) and title (`:63-69`). `ShellState::new` (`monitor/shell.rs:120-190`) loads
   country lookup (`load_country` at `:1022`), mounts the native connection list
   (`:234`), starts the owned live reader (`LiveFeed::start`), loads snapshot/rules/history/
   activity via `gui/monitor/client.rs`, and mounts `BlocklistsView`, `ProfilesView` and
   `RulesView` into their slots (`shell.rs:726-775`). Verified by monitor unit tests and
   `gui/headless.rs` tests; live Wayland window behaviour is not exercised.
10. **Prompt window.** `cli/commands.rs:185-218` requests `Request::prompt_view` over IPC,
    decodes `prompt_view_from_dto`, runs the display preflight and calls
    `gui::prompt::run_prompt` (`gui/prompt/mod.rs:76`). `prompt/window.rs:487-493` sets the
    prompt `app_id` and title; polling uses `client::fetch_prompt` every 700 ms and answers via
    `Request::AnswerPrompt` (`gui/prompt/client.rs`). The notification `Details` action reaches the
    same entry through `ChildWindowLauncher::open_prompt` (`window_launcher/mod.rs:139-144`).
    Verified by `prompt/tests.rs`, `agent_ipc_reads_and_answers_a_prompt`, and the CLI prompt path
    tests; live Wayland window behaviour is not exercised.
11. **CLI subcommands.** `cli/commands.rs:244-262` matches all seven commands: `Agent`,
    `Monitor`, `Prompt`, `Status`, `Rules(List|Export|Import)`, `Mode`, `Pause`. `rules list`
    with `--dir` reads files read-only (`rules_io::read_rules`), without `--dir` asks the agent
    through `Request::list_rules`; import/export use daemon-shaped rule files and enforce the
    destination guard; `mode`/`pause` send IPC requests. Verified by `tests/cli.rs` (19 tests)
    and `tests/wiring.rs`.
12. **Config and feature gate wiring.** Table above lists each configured input and its consumer.
    The `gui`, `tray` and `geoip` feature gates are declared in `Cargo.toml` and referenced at
    `adapters/primary/mod.rs`, `adapters/primary/gui/mod.rs`, `application/mod.rs`,
    `agent/mod.rs` and `secondary/geoip.rs`. The no-default-features tree excludes GPU packages
    and the default tree excludes `maxminddb` (gates below).

## Integration test added

- **File:** `tests/wiring.rs`
- **Test:** `primary_flow_agent_cli_ipc_history_and_mode_persistence` (`tests/wiring.rs:196`)
- **Flow exercised:** real binary `informant --socket <tmp>/osui.sock agent` in an isolated
  XDG layout with both D-Bus addresses pointed at a nonexistent path → wait for the daemon and IPC
  sockets → `informant --socket <ipc> status --json` (main → CLI → AgentClient IPC → Dispatcher →
  `SnapshotSource` → `AgentCore`, default Alert + offline daemon) → `informant --socket <ipc>
  mode silent-deny` (CLI → IPC → `ModeCommands` → `ModeController` → `SetMode` → `ConfigFile`,
  file checked) → refreshed snapshot shows `silent-deny` → `rules list` reports the offline daemon
  with exit 4 and the `--dir` hint → SIGTERM stops the agent with exit 0, removes both sockets,
  and leaves history at `$XDG_STATE_HOME/informant/history.sqlite3` (and not at the old
  `$XDG_DATA_HOME/informant/history.db`) → second start restores the persisted mode from
  `config.toml` through the same entry point and stops cleanly.

The existing `src/adapters/primary/agent/tests.rs` harness additionally covers the gRPC
Subscribe/Ping/AskRule/Notifications path and IPC prompt/profile/rule commands; no gRPC mock was
duplicated in the external test.

## Unverified or out of scope

- Live Wayland window behaviour (monitor and prompt window rendering, focus, input, Hyprland
  window rules) was not re-run in this headless audit; the existing headless tests and
  `tests/session-integration.sh` cover the static identity/contract checks.
- Live D-Bus notification interaction and tray host integration were not exercised; the audit
  verified the wiring path, fakes, and graceful degradation.
- A live `opensnitchd` connection was not used (prohibited by the task and unavailable in this
  environment); the gRPC protocol path is covered by the in-crate fake-daemon harness.
- Network blocklist refresh and NetworkManager auto-switch were not run against real services;
  their adapter/port wiring is traced above.
- F-02 (AskRule timeout default), F-05 (test-only/dead public API), F-06 (unsurfaced alerts),
  F-07 (UTC-only labels) and F-10 (duplicated history path resolver) are reported with recommended
  fixes rather than changed here, because they change behavior or public surface beyond the
  bounded wiring fix.

## Validation

Gates were run with `CARGO_TARGET_DIR=/home/ncampbell/memtest/target-t28` from the isolated
copy `/home/ncampbell/memtest/informant-t28` (base commit `9bf6d83`). Every gate exited 0.

| Gate | Command | Exit | Observed result |
|---|---|---|---|
| Format | `cargo fmt --all --check` | 0 | clean |
| Build | `cargo build --all-targets --all-features` | 0 | finished dev profile |
| Tests, all features | `cargo test --all-features` | 0 | lib 513 passed, 1 ignored; main 0; cli 19; wiring 1; doc 1 |
| Clippy, all features | `cargo clippy --all-targets --all-features --locked` | 0 | no warnings |
| Clippy, no default features | `cargo clippy --no-default-features --all-targets` | 0 | no warnings |
| Clippy, tray only | `cargo clippy --no-default-features --features tray --all-targets` | 0 | no warnings |
| Tests, default features | `cargo test` | 0 | lib 505 passed, 1 ignored; main 0; cli 19; wiring 1; doc 1 |
| Tests, no default features | `cargo test --no-default-features` | 0 | lib 368 passed, 1 ignored; main 0; cli 19; wiring 1; doc 1 |
| Tests, tray only | `cargo test --no-default-features --features tray` | 0 | lib 377 passed, 1 ignored; main 0; cli 19; wiring 1; doc 1 |
| Supply-chain policy | `cargo deny check` | 0 | advisories, bans, licenses, sources ok |
| Vulnerability audit | `cargo audit` | 0 | 6 allowed unmaintained warnings, no vulnerabilities |
| GPU-free no-default tree | `cargo tree --no-default-features -e normal \| grep -icE 'gpui\|wgpu\|sparklemotion'` | 0 | `0` |
| `maxminddb` absent by default | `cargo tree -e normal \| grep -ic maxminddb` | 0 | `0` |

The single ignored test in each run is the existing real-bus test, which needs a live session
daemon. The new `tests/wiring.rs` case runs in all four feature configurations.

