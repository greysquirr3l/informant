# Security audit and hardening report (T27)

Base: worktree `/home/ncampbell/memtest/informant-t27`, cut from repository HEAD `8b8ee63`.
Host: CachyOS, Linux 7.3.9-2-cachyos x86_64. Toolchain: rustc/cargo 1.100.1. Build output went to
`/home/ncampbell/memtest/target-t27`.

This audit covers the single `informant` crate and binary. Informant is a user-session replacement for
`opensnitch-ui`; opensnitchd stays untouched as the root service. The audit was read-only for
`src/adapters/primary/gui/**`, `assets/css/**` and `docs/performance.md`.

## Scope and method

- Reviewed every source and test file for the six baseline security checks in the task: secrets,
  SQL parameterisation, HTTP security headers, rate limiting, upload handling, and SSRF on
  user-directed URL fetches.
- Traced every local socket, file write, file read, process launch and log call that crosses a
  trust boundary.
- Re-verified inherited T24–T26 hardening, fixed gaps found during this pass, and added tests where
  coverage was missing.
- Ran the audit tools: `cargo audit`, `cargo deny check`, plus the project preflight
  (fmt, build, tests, clippy across feature sets).
- Recorded N/A determinations with evidence rather than inventing HTTP surfaces the desktop
  application does not have.

## Findings summary

| ID | Finding | Severity | Status | OWASP Top 10:2021 |
|---|---|---|---|---|
| F-01 | Blocklist fetch SSRF guard: public-address resolution, HTTPS only, redirect revalidation | High | Fixed (inherited T24, verified) | A10 |
| F-02 | SSRF address classifier missed reserved IPv4 and IPv6 transition ranges | Medium | Fixed in T27 | A10 |
| F-03 | Unbounded blocklist response body and line buffer | Medium | Fixed (inherited T24, verified) | A04 |
| F-04 | GeoIP database metadata/read race and unbounded read | Medium | Fixed (inherited T25, verified) | A04 |
| F-05 | Rule cache growth beyond a fixed cap | Medium | Fixed (inherited T26, verified; subscribe test added) | A04 |
| F-06 | Rules export/import path traversal, symlink following, unbounded file reads | Medium | Fixed (inherited export, T27 write hardening; CLI tests added) | A01 |
| F-07 | Blocklist list directory redirected through symlinks | Medium | Fixed (inherited, verified) | A01 |
| F-08 | Saving settings overwrote a malformed config and dropped `[geoip]` | Low | Fixed in T27 | A08 |
| F-09 | gRPC socket staging bind exposes a short permission window in `/tmp` | Medium | Documented, not fixed | A01 |
| F-10 | Config and blocklist metadata paths lack canonical symlink and `/etc` checks | Low | Documented, not fixed | A05 |
| F-11 | `ProcessDetail` `Debug` prints argv verbatim; env is redacted | Low | Documented, not fixed | A09 |
| F-12 | Six unmaintained transitive crates; no known vulnerabilities | Low | Documented, not fixed | A06 |
| F-13 | Window subcommands trusted `WAYLAND_DISPLAY` and panicked without a display | Low | Fixed (inherited T14, verified; CLI tests added) | A05 |

No critical findings. No known exploitable vulnerability remains in the shipped paths. F-09 through
F-12 are recorded as residual risks with concrete fixes below.

## OWASP Top 10:2021 cross-reference

| Category | Applicable surface | Findings | Outcome |
|---|---|---|---|
| A01 Broken Access Control | local sockets, filesystem paths, rule export | F-06, F-07, F-09, F-10 | Path and directory checks fixed; socket staging race and metadata symlink checks deferred |
| A02 Cryptographic Failures | blocklist transport, no stored credentials | none | Reqwest default certificate validation, `https_only(true)`, no TLS bypass, no secrets in source |
| A03 Injection | SQLite, TOML/JSON parsing, window launcher | none | All SQL uses `?N` binds; serde/clap parse at boundaries; no shell interpolation |
| A04 Insecure Design | untrusted daemon, URLs, lists, database files | F-03, F-04, F-05 | Size and count caps fixed |
| A05 Security Misconfiguration | file modes, `/etc` refusal, display environment | F-10, F-13 | File modes and display preflight fixed; F-10 deferred |
| A06 Vulnerable and Outdated Components | dependency graph | F-12 | `cargo audit`: 0 vulnerabilities, 6 unmaintained warnings; `cargo deny`: pass |
| A07 Identification and Authentication | local IPC peer credentials, gRPC socket mode | none | Default-deny same-UID check; socket 0600, private directory 0700 |
| A08 Software and Data Integrity | settings save, atomic replaces | F-08 | Malformed config overwrite fixed |
| A09 Security Logging and Monitoring | tracing calls, alert messages, process detail formatting | F-11 | Alerts capped; env redacted; argv in `Debug` deferred |
| A10 Server-Side Request Forgery | blocklist URL fetch | F-01, F-02 | Fixed |

## Findings

### F-01 — Blocklist fetch SSRF guard

- **Severity:** High
- **Status:** Fixed (inherited from T24; re-verified in T27)
- **Location:** `src/domain/blocklist.rs:41-108`, `src/domain/blocklist.rs:134-197`,
  `src/adapters/secondary/blocklist_fetch.rs:54-153`
- **OWASP:** A10:2021 Server-Side Request Forgery

**Evidence and resolution.** `BlocklistUrl::from_str` accepts only `https://` URLs, rejects userinfo,
whitespace, control characters, non-ASCII input, URLs over 2048 bytes, malformed ports, local host
names (`localhost`, `.localhost`, `.local`, `.internal`, `.lan`), invalid DNS names, and literal
private, loopback, link-local, multicast or unspecified addresses. For hostnames, the fetching client
installs `PublicResolver`, a reqwest `Resolve` implementation that resolves the name, refuses the
request unless the resolved set is non-empty and every address passes `is_public_address`, and returns
only the checked addresses for reqwest to connect to. The client is built with `https_only(true)` and
the custom redirect policy revalidates every hop with `BlocklistUrl::from_str` and stops after five
redirects. Tests cover URL parsing, internal literal IPs, resolution refusal, metadata-hostname
refusal, a full fetch that never reaches `169.254.169.254`, and redirect revalidation.

The project security rule calls for an explicit allowlist for user-supplied URLs. This feature is a
blocklist subscription client whose purpose is to fetch a URL the user chooses, so a fixed domain
allowlist is not compatible with the feature. The guard implemented here enforces the equivalent
property: HTTPS only, strict host syntax, public unicast addresses only at connect time, and no
redirect to an internal target. This scoped deviation is deliberate and recorded here.

**Tests:** `src/domain/blocklist.rs:707` (`url_table`), `src/domain/blocklist.rs:758`
(`resolved_addresses_must_all_be_public`), `src/adapters/secondary/blocklist_fetch.rs:615`
(`redirects_are_revalidated_by_the_ssrf_guard`), `:657`
(`resolution_check_refuses_internal_addresses`), `:692`
(`a_hostname_resolving_to_metadata_is_refused`), `:708`
(`fetch_through_the_public_resolver_never_reaches_metadata`).

### F-02 — SSRF address classifier missed reserved and transition ranges

- **Severity:** Medium
- **Status:** Fixed in T27
- **Location:** `src/domain/blocklist.rs:41-81`
- **OWASP:** A10:2021 Server-Side Request Forgery

**Evidence and resolution.** The inherited classifier rejected private, loopback, link-local, CGNAT,
multicast and IPv4-mapped IPv6 addresses, but missed several reserved IPv4 blocks and IPv6 forms that
can reach an embedded IPv4 destination or a non-public network:

- IPv4 reserved ranges: `192.0.0.0/24`, `192.0.2.0/24`, `192.88.99.0/24`, `198.18.0.0/15`,
  `198.51.100.0/24`, `203.0.113.0/24` and `240.0.0.0/4`.
- IPv6 deprecated IPv4-compatible addresses (`to_ipv4`), site-local `fec0::/10`, NAT64
  `64:ff9b::/48`, 6to4 `2002::/16`, Teredo `2001::/32` and discard `100::/64`.

Both literal URLs and DNS-resolved addresses use the same predicate, so the fix closes the gap on
both paths. Tests were extended with the new IPv4 and IPv6 cases and URL forms.

**Tests:** `src/domain/blocklist.rs:736-746` (URL table, including `169.254.169.254`,
`64:ff9b::a9fe:a9fe`, `2002:7f00:1::1`, `fec0::1`, `::169.254.169.254`),
`src/domain/blocklist.rs:758-796` (resolved address table).

### F-03 — Unbounded blocklist response body and line buffer

- **Severity:** Medium
- **Status:** Fixed (inherited from T24; verified in T27)
- **Location:** `src/adapters/secondary/blocklist_fetch.rs:40-50`, `:228-232`, `:274-311`,
  `:356-381`
- **OWASP:** A04:2021 Insecure Design

**Evidence and resolution.** A hostile or broken list server could stream an arbitrarily large body
or one extremely long physical line. The fetcher now:

- rejects a declared `Content-Length` above `DEFAULT_MAX_BYTES` (32 MiB) before reading the body;
- rejects the stream once the cumulative body exceeds the same cap, even with chunked encoding or a
  missing `Content-Length`;
- reads each line through `take(MAX_LINE_BYTES)` (64 KiB) and rejects a line that fills the bound
  instead of growing a buffer with the body;
- applies the request timeout (120 s) and connect timeout (15 s);
- streams the download into a new `0o600` temporary file with `create_new(true)`, writes the
  normalised entries to a second `0o644` staging file with `create_new(true)`, and renames it over
  `list.txt` only after a successful parse, leaving the previous list intact on failure.

**Tests:** `src/adapters/secondary/blocklist_fetch.rs:500`
(`oversize_body_is_rejected_and_the_old_list_stays`), `:733`
(`an_over_long_line_is_rejected_without_growing_the_buffer`), `:529`, `:545`, `:589`.

### F-04 — GeoIP database metadata/read race and unbounded read

- **Severity:** Medium
- **Status:** Fixed (inherited from T25; verified in T27)
- **Location:** `src/adapters/secondary/geoip.rs:22`, `:99-142`, `:145-182`
- **OWASP:** A04:2021 Insecure Design

**Evidence and resolution.** The configured database path is canonicalised and must sit inside the
allowed config/data roots or the two system GeoIP directories; symlinks and parent traversal are
refused. The file is opened once, checked to be a regular file through the opened handle, then read
with `file.take(MAX_DATABASE_BYTES + 1)` (64 MiB cap) so a file that grows or is swapped after a size
check cannot make the adapter read more than `MAX_DATABASE_BYTES + 1` bytes, and an oversize file
returns a path error.

**Tests:** `src/adapters/secondary/geoip.rs:320`
(`symlink_escaping_the_allowed_directory_is_refused`), `:358`
(`oversized_database_is_refused_by_the_bounded_read`), `:380`
(`non_regular_database_is_refused`), plus path traversal tests at `:280` and `:298`.

### F-05 — Rule cache growth beyond a fixed cap

- **Severity:** Medium
- **Status:** Fixed (inherited from T26; verified in T27; subscribe test added)
- **Location:** `src/application/sync_config.rs:12`, `src/adapters/primary/grpc/subscribe.rs:10-11`,
  `src/adapters/primary/agent/ports.rs:42-57`, `:202`, `:469-475`
- **OWASP:** A04:2021 Insecure Design

**Evidence and resolution.** `MAX_RULES` is 10,000. A `Subscribe` snapshot preallocates at most
`MAX_RULES` and takes at most `MAX_RULES` rules, recording the skipped count; `upsert_rule` refuses
to add new names past the cap while still replacing existing rules, and the replace path truncates an
oversize snapshot with a warning before installing it. The pending-prompt map, coalesce keys,
subscriber lists and history retention have their own caps in their adapters.

**Tests:** `src/adapters/primary/grpc/subscribe.rs:52`
(`snapshot_caps_the_rule_list_at_max_rules`), `src/adapters/primary/agent/ports.rs:578`
(`upsert_rule_caps_new_names_and_replaces_existing_ones`).

### F-06 — Rules export/import path traversal and symlink following

- **Severity:** Medium
- **Status:** Fixed (export-side checks inherited; write-path hardening added in T27; CLI integration tests added)
- **Location:** `src/adapters/primary/cli/rules_io.rs:25-27`, `:196-205`, `:216-246`, `:249-310`;
  `src/adapters/primary/cli/commands.rs:468-548`
- **OWASP:** A01:2021 Broken Access Control

**Evidence and resolution.** Reading rule files is bounded to 1 MiB per file and 10,000 files per
directory. Export destination resolution refuses `..` components and lexical `/etc` before creating
anything, walks parent components refusing symlinks, canonicalises the deepest existing directory,
refuses a canonical path under `/etc`, and only then creates missing directories. Writing a rule
canonicalises the directory, refuses symlinks at the target and staging names, opens the staging file
with `create_new` (`O_CREAT|O_EXCL`), and refuses a canonical path under `/etc`.

**Tests:** `src/adapters/primary/cli/rules_io.rs:424`
(`write_rule_refuses_a_planted_staging_symlink`), `:445`
(`write_rule_refuses_a_symlinked_target`), `:465`
(`write_rule_refuses_etc_and_replaces_a_stale_staging_file`),
`src/adapters/primary/cli/commands.rs:660`
(`rules_export_refuses_etc_and_parent_components`), `tests/cli.rs:685`
(`export_creates_missing_directories_and_refuses_symlinks_and_traversal` — creates nested missing
destinations, writes five rule files, refuses a symlinked leaf and parent, and refuses `..` before
creating the target directory).

### F-07 — Blocklist list directory redirected through symlinks

- **Severity:** Medium
- **Status:** Fixed (inherited; verified in T27)
- **Location:** `src/adapters/secondary/blocklist_store.rs:246-317`
- **OWASP:** A01:2021 Broken Access Control

**Evidence and resolution.** Subscription names are validated slugs. The store creates the data
directory and per-subscription directory, refuses a symlink or non-directory at each leaf with
`canonical_dir`, checks that the canonical directory stays inside the canonical data directory, and
sets `0o755` explicitly so the root daemon can traverse the list directory regardless of the
process umask. List files are replaced atomically.

**Tests:** `src/adapters/secondary/blocklist_store.rs:440`
(`symlinked_list_directory_or_data_dir_is_refused`), `:424`
(`list_directories_are_private_to_the_user_and_readable_by_root`).

### F-08 — Saving settings overwrote a malformed config

- **Severity:** Low
- **Status:** Fixed in T27
- **Location:** `src/adapters/secondary/config_file/mod.rs:190-204`
- **OWASP:** A08:2021 Software and Data Integrity Failures

**Evidence and resolution.** `ConfigFile::save` used to call `read_in().ok().flatten()` while
preserving the `[geoip]` table. If the existing file was malformed, the error was swallowed, the
`[geoip]` table was dropped, and mode changes proceeded on top of the unreadable file. The save now
propagates `read_in()?`: a malformed settings file is refused and left untouched, a missing file
still saves cleanly, and a valid file keeps its `[geoip]` table. The file is written atomically
through a `0o600` temporary file and rename.

**Tests:** `src/adapters/secondary/config_file/mod.rs:333`
(`save_refuses_to_overwrite_a_malformed_settings_file`), `:306`
(`geoip_database_is_read_and_preserved_on_save`), `:353`
(`atomic_write_leaves_no_temp_file_and_sets_permissions`).

### F-09 — gRPC socket staging bind permission window

- **Severity:** Medium
- **Status:** Documented, not fixed
- **Location:** `src/adapters/primary/grpc/socket.rs:100-126` (staging bind at `:116`, chmod at
  `:117`, rename at `:118`)
- **OWASP:** A01:2021 Broken Access Control (CWE-362 race condition)

**Evidence.** The gRPC socket defaults to `/tmp/osui.sock` (`src/adapters/primary/agent/config.rs:79`).
`bind` creates the listener at the predictable staging path `/tmp/osui.sock.<pid>.tmp` with the
process umask, then chmods it to `0o600` and renames it into place. Between `bind` and `chmod` the
socket exists with default permissions. With the common `0022` umask the mode is `0o755`, which
does not grant write permission for group or other, so another user cannot connect on Linux; with a
permissive umask such as `0000` or `0002` group/other write is present and a local user could connect
during the window. The staging name is predictable, so another user can also pre-create it and turn
binding into a denial of service. The final path is guarded against foreign owners, non-sockets and
live listeners, and the socket is 0600 after the rename.

**Recommended fix.** Create a private `0o700` staging directory owned by this user inside the socket
parent, bind the listener inside that directory, chmod the socket to `0o600`, then rename the socket
into place and remove the staging directory; or bind with an explicit mode through `rustix` and
publish only after the mode is correct. The same helper is used by the IPC socket
(`src/adapters/primary/ipc/socket.rs:55-61`), though its parent directory is already `0o700` under
`XDG_RUNTIME_DIR`.

**Existing tests:** `src/adapters/primary/grpc/socket.rs:213` (`socket_is_created_private` verifies
the final mode is `0o600`), plus stale/live/foreign-owner refusal tests at `:222-265`.

### F-10 — Config and blocklist metadata paths lack canonical symlink checks

- **Severity:** Low
- **Status:** Documented, not fixed
- **Location:** `src/adapters/secondary/config_file/mod.rs:76-85`, `:94-111`, `:190-220`;
  `src/adapters/secondary/blocklist_store.rs:146-161`, `:170-244`
- **OWASP:** A05:2021 Security Misconfiguration

**Evidence.** `ConfigFile::new` and `BlocklistStore::new` reject lexical `/etc`, `..` components
and missing file names, but unlike `ProfilesStore` (`src/adapters/secondary/profiles_store.rs:192-223`
and `:253-265`) they do not canonicalise the parent directory or leaf before reading or writing.
A symlinked config directory or config/metadata file is followed on read, and `DirBuilder` plus
temp-and-rename writes through a symlinked parent. The agent runs as the unprivileged user, so it
cannot write under `/etc`, and both directories are created `0o700`; the practical impact is reading
an unintended file as TOML or writing to a location the user already controls. The blocklist list
directory path does have the canonical checks described in F-07; this gap is limited to the settings
file and blocklist metadata path.

**Recommended fix.** Mirror `ProfilesStore::read_target`: canonicalise the parent, refuse paths whose
canonical parent or leaf resolves under `/etc`, verify the canonical file stays inside the canonical
parent, and refuse a symlink leaf (or open with `O_NOFOLLOW`) for both reading and saving. The list
write path in `save_all` already uses a `0o600` `create_new` temporary file; add the parent
canonical check before creating it.

### F-11 — `ProcessDetail` `Debug` prints argv verbatim

- **Severity:** Low
- **Status:** Documented, not fixed
- **Location:** `src/domain/connection.rs:49-63` (args field at `:56`), `Display` at `:65-75`
- **OWASP:** A09:2021 Security Logging and Monitoring Failures (CWE-532)

**Evidence.** `ProcessDetail`'s `Debug` implementation redacts the environment
(`<redacted: N variables>`) but prints `args` verbatim. Command-line arguments can contain
credentials or tokens. No current tracing call formats `Connection` or `ProcessDetail`: the only
`Debug` reach is the domain test fixtures (`src/domain/connection.rs:179-210`), and the agent logs
only a bounded alert message (`src/adapters/primary/agent/ports.rs:489-492`, capped at 512 bytes by
`src/adapters/primary/grpc/alert.rs:80`). The risk is a future log line or error context that formats
these structs. `Display` is used for the prompt/monitor process menu, which intentionally shows the
command line.

**Recommended fix.** Change `Debug for ProcessDetail` to redact or summarise `args` (length or
`<redacted: N args>`) while keeping `Display` for the explicit UI view-model path. Add a test
asserting `format!("{:?}", detail)` does not contain a fixture secret, alongside the existing env
redaction tests at `src/domain/connection.rs:179` and `:192`.

### F-12 — Unmaintained transitive dependencies

- **Severity:** Low
- **Status:** Documented, not fixed
- **Location:** `Cargo.lock:1066` (`chrono 0.4.46`), `:4860` (`paste 1.0.15`), `:7440`
  (`ttf-parser 0.25.1`), `:8920` (`zbus_names 4.3.5`), `:9173` (`zvariant 5.15.1`), `:9189`
  (`zvariant_derive 5.15.1`)
- **OWASP:** A06:2021 Vulnerable and Outdated Components

**Evidence.** `cargo audit` exits 0 with no vulnerabilities and six unmaintained warnings, all with
"No fixed upgrade is available!":

| Crate | Version | Advisory |
|---|---|---|
| `chrono` | 0.4.46 | RUSTSEC-2026-0543 |
| `paste` | 1.0.15 | RUSTSEC-2024-0436 |
| `ttf-parser` | 0.25.1 | RUSTSEC-2026-0192 |
| `zbus_names` | 4.3.5 | RUSTSEC-2026-0371 |
| `zvariant` | 5.15.1 | RUSTSEC-2026-0370 |
| `zvariant_derive` | 5.15.1 | RUSTSEC-2026-0372 |

They arrive through gpui-pre, sparklemotion, notify-rust, zbus and tonic. `cargo deny check` exits 0
with `advisories ok, bans ok, licenses ok, sources ok` and duplicate warnings for `zbus`
(`Cargo.lock:8807` / `:8842`, 5.19.0 via gpui-pre and ksni, 6.6.0 via notify-rust) and
`zbus_macros` (`Cargo.lock:8893` / `:8908`). There is no upgrade that removes these advisories
inside the current dependency set.

**Recommended fix.** Track upstream releases of gpui-pre, sparklemotion, notify-rust and zbus, and
re-run `cargo audit` / `cargo deny check` after each bump. The duplicate `zbus` versions are a
consequence of the pinned GPUI stack and are accepted by the project lint configuration
(`multiple_crate_versions = allow`); remove them when the GPUI dependencies converge.

### F-13 — Window subcommands trusted `WAYLAND_DISPLAY` and panicked headless

- **Severity:** Low
- **Status:** Fixed (inherited from T14; verified in T27; CLI integration test added)
- **Location:** `src/adapters/primary/cli/display.rs:46-88`,
  `src/adapters/primary/cli/commands.rs:163-168`, `:194-206`, `:224-228`
- **OWASP:** A05:2021 Security Misconfiguration

**Evidence and resolution.** The GPUI platform layer panics or enters a headless loop when no
Wayland compositor is reachable. `monitor`, `prompt` and the component gallery now call
`display::ensure_display()` before starting the window code. `WAYLAND_SOCKET` must parse as a
descriptor number; a relative `WAYLAND_DISPLAY` must be one plain component, so `../` cannot escape
`XDG_RUNTIME_DIR`; an unreachable socket is a normal error with exit status 1 instead of a panic.
Absolute display paths are still accepted because the compositor environment controls them.

**Tests:** `tests/cli.rs:592`
(`monitor_display_preflight_reports_clean_errors_not_a_panic` — covers `monitor --gallery`, unset
`WAYLAND_DISPLAY`, `WAYLAND_DISPLAY="../etc"`, and an unreachable display socket),
`src/adapters/primary/cli/display.rs:107`, `:120`, `:135`, `:157`.

## N/A determinations with evidence

### HTTP security headers — N/A

Informant has no HTTP server, no HTTP router and no HTTP response surface exposed to a browser or
network. The only listeners are Unix domain sockets:

- gRPC UI server: `UnixListener` bound by `src/adapters/primary/grpc/socket.rs:100-126`, served by
  `src/adapters/primary/grpc/server.rs`.
- Local window IPC: `UnixListener` bound by `src/adapters/primary/ipc/socket.rs:55-61`.

A search of `src` found no matches for `TcpListener`, `HttpServer`, `Router`, `axum`, `actix`,
`warp`, `multipart`, `upload`, `Content-Security-Policy`, `Strict-Transport-Security` or
`X-Frame-Options`. `cargo tree -i axum --all-features` shows `axum` only as a transitive tonic
dependency for the in-process gRPC service, and `tower-http` only through `reqwest`. There is no
browser surface to frame or sniff, and HSTS has no meaning over a Unix socket without TLS. Adding
HTTP response headers would require inventing an endpoint that does not exist.

### Rate-limiting middleware and HTTP 429 smoke test — N/A

There is no HTTP router or middleware stack to attach a rate limiter to. The equivalent
resource-exhaustion controls on the actual transports are bounded channels, connection caps,
per-request timeouts, and payload/line caps:

- IPC connections: `MAX_CONNECTIONS = 32` (`src/adapters/primary/ipc/server.rs:22`), partial-line
  timeout (`:25`), 64 KiB line limit (`src/adapters/primary/ipc/framing.rs:50`, enforced at
  `server.rs:192`), error echo capped at 120 chars (`server.rs:29,241`), subscriber cap and replay
  cache (`src/adapters/primary/ipc/subscribers.rs:17,19`, `replay.rs:9`).
- IPC authentication: peer credentials checked against the agent's UID, default deny
  (`src/domain/access.rs:17`, `src/adapters/primary/ipc/server.rs:146-151`).
- gRPC: request decoding limit 8 MiB (`src/adapters/primary/grpc/server.rs:20,91`), alert cap 1 MiB
  and message cap 512 bytes (`src/adapters/primary/grpc/alert.rs:14,16,48,80`), ping events capped at
  1024 (`src/adapters/primary/grpc/stats.rs:12`), pending-prompt cap and per-request timeouts
  (`src/adapters/secondary/daemon_link/mod.rs:44-46,214`).

Tests assert the caps directly: `src/adapters/primary/ipc/tests.rs:360` (over-long line rejected),
`:445` (slow subscriber gets resync and is dropped), `:471` (subscriber cap enforced), `:525`
(foreign UID closed without a reply); `src/adapters/primary/grpc/tests.rs:522` (pending cap and
timeout), `:577` (transport limit stops an inflated payload), `alert.rs:104,112` (alert cap).
No HTTP 429 test exists because no HTTP endpoint exists.

### File upload handlers — N/A

There is no upload endpoint. File I/O is limited to user-invoked CLI operations and local adapter
storage, each bounded and path-checked:

- Rules import/export: `src/adapters/primary/cli/rules_io.rs:196-310` (1 MiB per file, 10,000 files,
  symlink and `/etc` checks, `O_CREAT|O_EXCL` staging).
- Config/settings: `src/adapters/secondary/config_file/mod.rs:16,94-111,190-220` (size cap, atomic
  rename; see F-08, F-10).
- Blocklists: `src/adapters/secondary/blocklist_fetch.rs:40-50,274-311` (32 MiB body, 64 KiB line,
  HTTPS only) and `blocklist_store.rs:246-317` (directory checks).
- GeoIP database: `src/adapters/secondary/geoip.rs:22,99-142` (64 MiB cap, allowed roots,
  non-regular refused, bounded open handle).
- Profiles: `src/adapters/secondary/profiles_store.rs:192-265` (canonical parent checks, bounded
  read, atomic write).

No MIME sniffing or executable-extension filter is relevant because nothing uploads or executes
received files; rule JSON is parsed through serde into typed domain values and the GeoIP database is
read in memory, not executed.

### Browser/XSS/CSP surface — N/A

The windows are local sparklemotion/GPUI documents built from Rust view-model structs. The GUI
sources were audited read-only without modification; HTML builders escape interpolated values and
include hostile-input tests, and production markup contains no `<script>`, `<iframe>` or `<embed>`.
There is no web server and no navigation to remote content. The provider's CSP header requirement
does not apply to a desktop document without HTTP responses.

### User accounts and `AuthContext` — N/A

Informant has no user accounts or login session. The security principal is the local OS user:
gRPC socket mode `0o600` and parent directory ownership/mode checks, plus IPC `SO_PEERCRED` same-UID
enforcement (`src/domain/access.rs:17`, `src/adapters/primary/ipc/socket.rs:23-46`). Default deny is
implemented in the domain predicate, and the foreign-UID test proves the server closes the connection
without a reply. Repository port methods do not take an `AuthContext` because there is no multi-tenant
data boundary; adding one would be a pure pass-through with no policy decision.

## Other controls verified

- **Secrets:** No hardcoded credentials, API keys, tokens or passwords in source. The only matches
  are test fixture strings in `src/domain/connection.rs:182`, `:188` and `:204`. The application
  does not read secrets from the environment or a secrets manager because it has no credential-bearing
  integration; opensnitchd's gRPC socket is authenticated by local filesystem permissions, not a
  token.
- **SQL parameterisation:** All production queries are static strings with `?N` bind parameters:
  `src/adapters/secondary/sqlite/reader.rs:27,108,160,183`,
  `src/adapters/secondary/sqlite/writer.rs:15-23,38`,
  `src/adapters/secondary/sqlite/retention.rs:58-101`,
  `src/adapters/secondary/sqlite/activity.rs:14,16`. The single `format!` query is the test helper at
  `src/adapters/secondary/sqlite/tests.rs:45`, with a static table name. The schema deliberately has
  no process-environment column (`src/adapters/secondary/sqlite/schema.rs:3-4`); environments are
  never persisted.
- **Process environment and memory:** `ProcessDetail` stores the environment only if opted in and
  redacts it in `Debug` and `Display` (`src/domain/connection.rs:51-54,71-73`). The SQLite history
  stores path, host, IP, port, protocol, verdict, rule name and UID, not argv or env.
- **No panics in production or tests:** Searches across `src`, `tests`, `benches` and `build.rs`
  found no `.unwrap()`, `.expect()`, `panic!`, `unreachable!`, `todo!` or `unimplemented!`.
  No `#[allow(...)]` attributes; seven `#[expect(...)]` sites carry reasons. The only `unsafe` is
  `adopt()` in `src/adapters/primary/grpc/socket.rs:175`, which has a `#[expect]` and a SAFETY
  comment for adopting systemd socket activation descriptors.
- **Privilege and `/etc`:** The agent never runs as root and never writes under `/etc`; config,
  profiles, blocklist, rules export and rule write paths all refuse `/etc`, lexically and by
  canonical path where implemented. opensnitchd is only spoken to through the Notifications stream
  and the gRPC UI socket; no code stops or reconfigures the daemon.
- **HTTP client TLS:** The blocklist fetcher uses reqwest with default root certificate validation,
  no invalid-certificate bypass, and `https_only(true)`. There are no other network fetches.
- **Pending TODO/FIXME markers:** The only production marker is
  `src/adapters/primary/gui/prompt/view.rs:285` (`// TODO(T22)`), outside this task's scope and not a
  security check. No TODO/FIXME/HACK markers remain in files changed for this audit.

## Test coverage matrix

| Requirement | Tests |
|---|---|
| SSRF metadata URL `169.254.169.254` rejected | `src/domain/blocklist.rs:707,758`; `src/adapters/secondary/blocklist_fetch.rs:657,692,708` |
| IPv6 transition/reserved SSRF forms rejected | `src/domain/blocklist.rs:742-746,771-781` |
| Redirect to internal target refused | `src/adapters/secondary/blocklist_fetch.rs:615` |
| Response body/line caps | `src/adapters/secondary/blocklist_fetch.rs:500,733` |
| GeoIP size/open-handle/symlink checks | `src/adapters/secondary/geoip.rs:320,358,380` |
| Rule cache cap | `src/adapters/primary/grpc/subscribe.rs:52`; `src/adapters/primary/agent/ports.rs:578` |
| Rule export/import traversal and symlink refusal | `src/adapters/primary/cli/rules_io.rs:424,445,465`; `src/adapters/primary/cli/commands.rs:660`; `tests/cli.rs:685` |
| Blocklist directory symlink refusal | `src/adapters/secondary/blocklist_store.rs:424,440` |
| Config save refuses malformed file | `src/adapters/secondary/config_file/mod.rs:333` |
| Window display preflight, no panic | `tests/cli.rs:592`; `src/adapters/primary/cli/display.rs:107,120,135,157` |
| IPC peer UID and socket modes | `src/domain/access.rs:26`; `src/adapters/primary/ipc/tests.rs:294,525` |
| gRPC socket final mode 0600 | `src/adapters/primary/grpc/socket.rs:213` |
| IPC/gRPC resource caps (rate-limit equivalent) | `src/adapters/primary/ipc/tests.rs:360,445,471`; `src/adapters/primary/grpc/tests.rs:522,577`; `src/adapters/primary/grpc/alert.rs:104,112` |
| HTTP headers/429/upload | N/A — no HTTP server, router, endpoint or upload surface (evidence above) |

## Validation gates

Run in `/home/ncampbell/memtest/informant-t27` with
`CARGO_TARGET_DIR=/home/ncampbell/memtest/target-t27`. All commands exited 0.

| Gate | Result |
|---|---|
| `cargo fmt --all --check` | pass |
| `cargo build --all-targets --all-features` | pass |
| `cargo test --all-features` | pass — 509 lib, 19 CLI, 1 doc; 0 failed, 1 ignored |
| `cargo clippy --all-targets --all-features --locked` | pass, no warnings |
| `cargo clippy --no-default-features --all-targets` | pass, no warnings |
| `cargo clippy --no-default-features --features tray --all-targets` | pass, no warnings |
| `cargo test` (default features) | pass — 501 lib, 19 CLI, 1 doc; 0 failed, 1 ignored |
| `cargo test --no-default-features` | pass — 367 lib, 19 CLI, 1 doc; 0 failed, 1 ignored |
| `cargo test --no-default-features --features tray` | pass — 376 lib, 19 CLI, 1 doc; 0 failed, 1 ignored |
| `cargo deny check` | pass — advisories ok, bans ok, licenses ok, sources ok (duplicate warnings for zbus/zbus_macros) |
| `cargo audit` | exit 0 — 0 vulnerabilities, 6 allowed unmaintained warnings (F-12) |

## Working-tree changes since base `8b8ee63`

The worktree inherited hardening from T24–T26 (SSRF/redirect guard, body and line bounds, GeoIP
open-handle cap, rule cap, rules export/import checks, blocklist directory checks, display preflight)
and T27 completed the following:

- `src/domain/blocklist.rs`: closed reserved IPv4 and IPv6 transition classifier gaps; extended URL
  and resolved-address tests.
- `src/adapters/secondary/config_file/mod.rs`: `save` refuses to overwrite a malformed file instead
  of dropping `[geoip]`; added `save_refuses_to_overwrite_a_malformed_settings_file`.
- `src/adapters/primary/grpc/subscribe.rs`: added `snapshot_caps_the_rule_list_at_max_rules`.
- `tests/cli.rs`: added `monitor_display_preflight_reports_clean_errors_not_a_panic` and
  `export_creates_missing_directories_and_refuses_symlinks_and_traversal`.
- `src/adapters/primary/cli/display.rs`: finished the inherited display preflight module and fixed
  compile issues in its tests.
- `src/adapters/primary/cli/commands.rs`: wired display preflight into window subcommands and
  hardened export destination resolution (with tests).
- `src/adapters/primary/cli/rules_io.rs`: completed bounded, symlink-safe rule read/write path
  hardening.
- `src/adapters/secondary/blocklist_fetch.rs`: removed dead resolver constructor, verified bounded
  streaming and SSRF tests.
- `src/adapters/secondary/blocklist_store.rs`, `src/adapters/secondary/geoip.rs`: inherited
  hardening verified; compile fixes for feature-gated tests.
- `src/application/sync_config.rs`, `src/adapters/primary/agent/ports.rs`: inherited `MAX_RULES`
  cap verified.
- `src/adapters/primary/cli/mod.rs`, `build.rs`: inherited wiring/compile changes present in the
  worktree.
- `docs/security-audit.md`: this report.

## Residual risk and deliberate deferrals

- **F-09** socket staging race: deferred; requires changing the shared `bind` helper to stage in a
  private directory or set permissions before binding is exposed. Tracked for follow-up.
- **F-10** config/blocklist metadata canonical checks: deferred; defense-in-depth only because the
  agent is an unprivileged user and the directories are private. Fix by mirroring `ProfilesStore`.
- **F-11** argv in `Debug`: deferred; no current log path formats it, but redacting `args` in `Debug`
  is a small follow-up with a regression test.
- **F-12** unmaintained transitive crates: no fixed upgrade available at this dependency set; re-audit
  on GPUI/sparklemotion/notify-rust/zbus updates.
- **GUI/CSS:** audited read-only; no security edits made in this task. The modal pointer-input
  defect owned elsewhere is functional, not a security finding.
- **No commit and no PROGRESS.md edit:** made in this task per the parent session's constraints; the
  parent session owns the commit and task-tracking updates.
