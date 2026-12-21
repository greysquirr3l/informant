# opensnitchd UI protocol: how the daemon really behaves

Status: research deliverable for task T02. Written 2026-12-21. Read-only investigation; the running
daemon and UI were never touched.

## 0. Sources, versions, citation conventions

| Item | Value |
|---|---|
| Installed daemon | `opensnitch 1.7.2-4.1` (pacman), `/usr/bin/opensnitchd`, started with `-rules-path /etc/opensnitchd/rules` (`/usr/lib/systemd/system/opensnitchd.service`, `ExecStart`), `Restart=always`, `RestartSec=30` |
| Source clone read | `/home/ncampbell/opensnitch-analysis`, single grafted commit `a1353848ba1b660320e90cefea782c3fba272c00` (master, 2026-07-27), `daemon/core/version.go:6` says **1.9.0**. It is NOT 1.7.2. |
| 1.7.2 source | fetched read-only from the upstream `v1.7.2` tag and kept in `docs/protocol-notes/v1.7.2/` (same relative paths). `proto/ui.proto` is **byte-identical** between 1.7.2 and 1.9.0, so the wire schema is the same. |
| Installed config | `/etc/opensnitchd/default-config.json` (read only, 0644 root) |
| Live evidence | `/var/log/opensnitchd.log` (world readable), `journalctl -u opensnitchd`, `ls -l /tmp/osui.sock`, `ss -xlp` |

Citation forms:

* `daemon/ui/client.go:366` = path inside `/home/ncampbell/opensnitch-analysis` (1.9.0 clone). Python UI paths are `ui/opensnitch/...` or `ui/bin/...` in the same clone (also 1.9.0; the installed UI is the 1.7.2-era package, see Unknowns).
* `[1.7.2] daemon/ui/client.go:354` = path under `docs/protocol-notes/v1.7.2/`.

**Differences 1.7.2 vs 1.9.0 that matter** (everything not listed here is identical in the files diffed):

1. **Ping cadence and heartbeat.** 1.7.2 sends a Ping every loop iteration even with no new events (`[1.7.2] daemon/ui/client.go:316-346`, `Serialize()` never returns nil). 1.9.0 skips the Ping entirely when there are no new events (`daemon/statistics/stats.go:266-268`, `daemon/ui/client.go:329-333`). The installed daemon is 1.7.2: Ping is a ~1 Hz heartbeat today, but Informant must not rely on it (a future daemon will not send it).
2. 1.9.0 only: operator type `range` (`daemon/rule/operator.go:37,168-172,250-274`), network aliases file `/etc/opensnitchd/network_aliases.json` (`daemon/main.go:68,580`, `daemon/rule/operator_aliases.go`), domain wildcard/glob entries in `lists.domains` (`daemon/rule/operator_lists.go:386-440`), tasks config file (`daemon/ui/config/config.go:66-68`), `Audit` config. Do not emit these against a 1.7.2 daemon.
3. 1.9.0 only: `Loader.GetAll()` returns a snapshot, atomic active-rule snapshot (`daemon/rule/loader.go:68-85,387-402,520-541`). No behavioural change to matching order.
4. `Subscribe`, `AskRule`, `Notifications`, `PostAlert`, the 120 s / 10 s / 1 s timeouts, `isAsking`, default-action logic: identical.

---

## 1. Who is client and who is server

opensnitchd is the gRPC **client**. It dials the address in its config and calls the UI's service (`proto/ui.proto:7-13`). Informant is the gRPC **server**. The daemon never listens.

* Address key: `Server.Address` in the daemon config (`daemon/ui/config/config.go:45`). Installed value `"unix:///tmp/osui.sock"`. Also overridable by the CLI flag `-ui-socket` (`daemon/main.go:108,602`; the unit does not pass it, so the config value is used).
* Address parsing: prefix `unix:` is stripped (5 chars), prefix `unix-abstract:` selects an abstract socket, anything else is a TCP `host:port` (`daemon/ui/config_utils.go:19-32`, `daemon/ui/client.go:283-300`). So `unix:///tmp/osui.sock` is dialed as the path `///tmp/osui.sock` (same file). The live `ss -xlp` output shows exactly `///tmp/osui.sock`.
* Auth: `Server.Authentication.Type` = `simple` (plaintext, `grpc.WithInsecure()`), `tls-simple`, `tls-mutual` (`daemon/ui/auth/auth.go:26-37,45-47,81-93`). Installed: `simple`. Applies to unix sockets as well (`daemon/ui/client.go:279-287`).

Live state observed 2026-12-21: `srw-r----- ncampbell /tmp/osui.sock`, listener = `opensnitch-ui` pid 827045, daemon active since 22:49:22.

---

## 2. Daemon lifecycle and reconnect (question 6)

### 2.1 Poller

`Client.Connect()` starts one goroutine (`daemon/ui/client.go:107-113`, called from `daemon/main.go:617`). It loops forever with a **fixed 1 s sleep** and **no exponential backoff** (`daemon/ui/client.go:192-233`, sleep at `:225`):

```go
isConnected := c.Connected()
if wasConnected != isConnected { c.onStatusChange(isConnected); wasConnected = isConnected }
if c.Connected() == false { if err := c.connect(); err != nil { log.Warning(...) } }
if c.Connected() == true  { if err := c.ping(time.Now()); err != nil { log.Debug(...) } }
time.Sleep(1 * time.Second)
```

([1.7.2] `daemon/ui/client.go:187-228`: same, but the failed-ping log is `log.Warning`, which is why the installed log contains `WAR Error while pinging UI service: ... DeadlineExceeded ... state: READY`, 2026-12-21 07:55:08.)

* "Connected" means only that the gRPC `ClientConn` state is `Ready` (`daemon/ui/client.go:169-176`). It says nothing about Subscribe or the Notifications stream.
* `connect()` calls non-blocking `grpc.Dial` (no `WithBlock`) (`:250-303`). If the state is `TransientFailure` or `Shutdown` it closes the conn and re-dials on the next iteration (`:255-261`); if `Connecting`/`Idle` it just waits. Effective retry cadence is therefore ~1 to 2 s, not the grpc-go default backoff. TCP targets get keepalive (5 s / 22 s, `:290-297`); unix sockets get none.
* Missing socket file, `ECONNREFUSED`, or a listener that never completes the HTTP/2 handshake all look identical: not Ready, daemon is "disconnected".

### 2.2 Subscribe on every (re)connect

When `Ready` is first observed, `onStatusChange(true)` runs `go c.Subscribe()` and signals the alert dispatcher (`daemon/ui/client.go:235-248`). So **every reconnect re-Subscribes**, re-sends the whole rule list and config, and re-opens the Notifications stream. See section 6.

When the connection drops, `onStatusChange(false)` calls `disconnect()` (closes the conn, sets `client=nil`) (`:244-247,305-319`).

### 2.3 What the daemon does while disconnected

* `DefaultAction()` returns the **disconnected** action: `rule.Allow` initially (`daemon/ui/client.go:31`) and replaced by the config `DefaultAction` on load/reload (`daemon/ui/config_utils.go:178-181`). Installed config: `"DefaultAction": "allow"`, so **every unmatched connection is allowed while no UI is connected**.
* No AskRule is attempted (`daemon/main.go:452-456`). No rule is created. `DefaultDuration` is parsed but **never used**: `Client.DefaultDuration()` (`daemon/ui/client.go:162-166`) has no callers anywhere in the tree (grep). Config key `DefaultDuration` therefore has no effect on any flow in 1.9.0 and 1.7.2.
* Matched connections keep being allowed/denied by the loaded rules; rules are already in daemon memory/disk.
* Stats keep accumulating. `Events` is a ring capped at `Stats.MaxEvents` (150 by default `daemon/statistics/stats.go:83`; installed config sets 250); when full the oldest is shifted out (`:224-227`). On reconnect the first Ping delivers the backlog.
* Alerts are queued (section 8).

### 2.4 How the UI side ends a session

* UI closes the Notifications stream or the process dies: daemon `Recv()` returns EOF/error, leaves the loop, `CloseSend()`, `disconnect()`, `StopTempTasks()` (`daemon/ui/notifications.go:400-422`). Reconnect resumes at 1 s cadence.
* UI sends a Notification with `type <= NONE (0)`: daemon logs "Server ordered to close notifications" and does the same teardown (`daemon/ui/notifications.go:409-412`). That is a clean "please reconnect and re-Subscribe" lever.
* Subscribe RPC fails (10 s deadline `:350`): daemon calls `disconnect()` and tries again via the poller (`:353-361`).

---

## 3. AskRule (question 1)

### 3.1 When it is called

In `acceptOrDeny`, only when no loaded rule matched (`daemon/main.go:443-445`). Packet workers: 16 (`daemon/main.go:74,289-295`).

```go
if uiClient.Connected() == false || uiClient.GetIsAsking() == true {
    applyDefaultAction(packet, con)      // immediate verdict, NO AskRule, NO rule created
    return nil
}
uiClient.SetIsAsking(true)
defer uiClient.SetIsAsking(false)
```
(`daemon/main.go:452-459`; [1.7.2] `daemon/main.go:454-461`)

### 3.2 Deadline

`daemon/ui/client.go:360-379`:

```go
// FIXME: if timeout is fired, the rule is not added to the list in the GUI
ctx, cancel := context.WithTimeout(context.Background(), time.Second*120)
reply, err := c.client.AskRule(ctx, con.Serialize())
if err != nil { log.Warning("Error while asking for rule: ..."); return nil }
r, err := rule.Deserialize(reply); if err != nil { return nil }
```

* **Hard-coded 120 seconds** ([1.7.2] `daemon/ui/client.go:354`). No config key changes it. (The Python prompt countdown is a separate UI-side value, section 9.)
* It is a gRPC deadline: the server sees `grpc-timeout: 120000m` and, on expiry, a cancelled context. Informant should read the deadline and cancel its own prompt state when the RPC context is cancelled.
* Related constants: Ping deadline 1 s (`:341`), Subscribe deadline 10 s (`daemon/ui/notifications.go:350`), PostAlert deadline 1 s (`daemon/ui/alerts.go:125`), wait for the requeued packet 1 s (`daemon/main.go:474`).

### 3.3 What happens on expiry, error, or UI gone

All three collapse to `Ask() == nil`, then (`daemon/main.go:492-497`):

```go
r = uiClient.Ask(con)
if r == nil {
    log.Error("Invalid rule received, applying default action")
    applyDefaultAction(packet, con)
    return nil
}
```

* **No rule is created** (not once, not any duration). Only the held packet gets a verdict.
* The verdict comes from `DefaultAction()` (`daemon/ui/client.go:147-158`):
  * while the gRPC conn is still `Ready` ("connected"): `clientConnectedRule.Action`, which starts as **`deny`** (`:33`, comment: "While the GUI is connected, deny by default everything until the user takes an action") and is overwritten by `DefaultAction` from the config JSON returned by `Subscribe` (`daemon/ui/notifications.go:363-367`). The package variable is never reset, so it keeps the last Subscribe's value across reconnects.
  * after the conn is no longer Ready: `clientDisconnectedRule.Action` (= config `DefaultAction`, installed `allow`).
* `applyDefaultAction`: `allow` -> `NF_ACCEPT`; `reject` -> `KillSocket` + `NF_DROP`; **anything else (including an empty string) -> `NF_DROP`** (`daemon/main.go:431-441`).
* The `FIXME` in the source says it all: after a timeout, the GUI is never told that its pending prompt is moot. Informant must handle context cancellation itself.
* The daemon holds the actual packet in a requeue for the whole wait (`daemon/main.go:461-477`); the client application is stalled (SYN unanswered) meanwhile. Linux TCP gives up on connect after ~127 s, so 120 s is nearly the whole budget; practical app timeouts are far shorter (5 to 30 s typical).

### 3.4 Concurrency and duplicates

* **At most one AskRule is intended to be in flight.** `isAsking` is a single boolean (`daemon/ui/client.go:61,178-190`). While it is true every other unmatched connection (other processes, **and retransmits of the very connection being asked about**) is resolved immediately by `applyDefaultAction` and **never reaches the UI**. The daemon has no queue of pending asks.
* The check-and-set is `GetIsAsking()` then `SetIsAsking(true)` as two separate lock acquisitions (`daemon/main.go:452,458`), so with 16 workers two AskRules can occasionally overlap. Informant's handler must be concurrency-safe and must not assume strict serialisation. (The Python UI serialises with a lock in `promptUser`, `ui/opensnitch/dialogs/prompt/dialog.py:344`.)
* Consequence for any "queue of unanswered prompts" design: the daemon will not ask again about a different connection until the current AskRule returns, and connections that hit the default action while busy are invisible to Informant (see 4.3: missed connections are not put in `Events`; only counters rise). Per-connection prompts that stay pending block all prompting.
* Even if the daemon was in "UI busy" mode, retransmits when the default is `allow` while connected simply succeed: a pending prompt for a flow can be bypassed by SYN retransmit if `DefaultAction` echoed in Subscribe is `allow`. See section 6.

### 3.5 What the daemon does with the reply

`rule.Deserialize` (`daemon/rule/rule.go:85-130`) then (`daemon/main.go:498-558`):

| Reply field | Daemon behaviour |
|---|---|
| `operator == nil` | Deserialize error -> `Ask()` returns nil -> default action (`rule.go:86-89`) |
| `created` | **ignored**; daemon stamps `time.Now()` (`rule.go:56-67,102-111`) |
| `name` | used as map key and as the on-disk file name `<name>.json` (`loader.go:181,196`). For Ask, `Add` appends `-2`, `-3`... if the name exists (`loader.go:346-361,404-411`). **Not sanitised**: a name containing `/` or `..` escapes the rules dir. Always send a slug. |
| `enabled` | must be `true`; `false` -> the verdict becomes the **default action** (`daemon/main.go:536-539`) |
| `action` | `"allow"` accepts. `"reject"` kills the socket and drops. **Any other string drops** (`daemon/main.go:541-555`); the loader does not validate it. Send only allow/deny/reject. |
| `duration` | see section 7.2. `once` -> rule is applied to this packet and never stored (`loader.go:404-407`); `always` -> stored and written to `<rules dir>/<name>.json` mode 0600 (`daemon/main.go:507-515`, `loader.go:202-216`); anything else -> stored in memory only |
| `precedence`, `nolog`, `description` | copied |
| `operator` | recompiled on the daemon (`loader.go:413-445`); if compile fails for a non-`once` rule the error is only logged and the rule is **not stored**, but this packet still gets `action` (`daemon/main.go:511-528`). Next connection prompts again. |

The decision for the held packet always follows the returned rule's `action`, whether or not the rule could be stored. Log line on success: `Added new rule: allow if process.path is '/usr/bin/tailscaled'` / `Saved new rule: ...` (observed in `/var/log/opensnitchd.log`).

### 3.6 Request payload (`Connection`, `daemon/conman/connection.go:323-342`)

`protocol` is one of `tcp udp udplite sctp icmp`, with a `6` suffix for IPv6 (`tcp6`, `udp6`, `udplite6`, `sctp6`, `icmp6`) (`connection.go:215-267`; note IPv4 ICMP is plain `icmp`, ICMPv6 is `icmp6`). `dst_host` comes from the daemon's DNS tracker and may be empty. `dst_port`/`src_port` are 0 for ICMP. `user_id`, `process_id` are Go `int` cast to `uint32`: an unknown value (-1) arrives as **4294967295** (`connection.go:333-334`, `Entry.UserId` default -1 at `:85`). `process_args` = argv, `process_env` = full environment of the process (can be large), `process_cwd`, `process_checksums` (populated only if `Rules.EnableChecksums`), `process_tree` = parent chain as (path, pid). `process_path` can be empty when the process is unknown (`InterceptUnknown`).

---

## 4. Ping (question 2)

### 4.1 Cadence

Called from the poller once per loop, i.e. every ~1 s plus the call duration (`daemon/ui/client.go:218-225`). 1.7.2: always. 1.9.0: only if `newEvents` is true (`daemon/statistics/stats.go:60-61,232-233,266-268`).

### 4.2 Request/reply

```go
pReq := &protocol.PingRequest{Id: uint64(ts.UnixNano()), Stats: serializedStats}   // client.go:335-339
ctx, cancel := context.WithTimeout(context.Background(), time.Second)               // client.go:341
...
if pong.Id != reqID { return fmt.Errorf("Expected pong with id 0x%x, got 0x%x", ...) }  // client.go:351
```

The UI must reply `PingReply{id = request.id}` within **1 second** (`daemon/ui/client.go:341-353`). A wrong id or a timeout only logs (Warning in 1.7.2, Debug in 1.9.0); the daemon does **not** disconnect. But see 4.3: the events in that request are already gone.

### 4.3 `Statistics` content and `events` semantics

Built in `Statistics.Serialize()` (`daemon/statistics/stats.go:261-289`):

| Field | Meaning |
|---|---|
| `daemon_version` | `core.Version` ("1.7.2" on this machine). This is how the daemon version reaches the UI (ClientConfig.version is the **kernel** version, see 6.1). |
| `rules` | number of loaded rules (`Loader.NumRules`) |
| `uptime` | seconds since the daemon's Statistics object was created |
| `dns_responses, connections, ignored, accepted, dropped, rule_hits, rule_misses` | **cumulative since daemon start**, never reset |
| `by_proto, by_address, by_host, by_port, by_uid, by_executable` | cumulative counters; each map is capped at `Stats.MaxStats` entries (default 25, `stats.go:84,154-178`); when full the lowest-count key is evicted. Sent in full on every Ping. |
| **`events`** | **a delta**, see below |

**`events` is the list of matched connections since the previous Ping, not a window of recent history.** `Serialize()` ends with `emptyStats()` which replaces `Events` with an empty slice and clears `newEvents` (`stats.go:247-256,261-264`; [1.7.2] `stats.go:242-253`). It is cleared **whether or not the RPC succeeds**: the daemon serialises first, then calls Ping (`client.go:329-345`). So a Ping that times out (1 s) or is rejected loses those events permanently. Informant must ack Pings fast and persist asynchronously. (The live log shows one such timeout, 2026-12-21 07:55:08, with the Python UI.)

* Cap: `Stats.MaxEvents`, default 150 in code (`stats.go:83`), 250 in the installed config (`default-config.json`, `Stats.MaxEvents`). Reconfigurable via `Stats` config reload (`stats.go:100-118`). If more than MaxEvents connections occur between two Pings, the oldest are dropped (`stats.go:224-227`). At ~1 Hz that is only a problem under heavy connection churn or after a reconnect backlog.
* **Only connections that matched a rule are appended**: `if wasMissed { return }` precedes the append (`stats.go:228-231`). Connections that got the default action because the UI was busy or absent (`applyDefaultAction`) call `OnConnectionEvent` with `wasMissed=true` (`daemon/main.go:428`) and are counted (`rule_misses`, `dropped++` regardless of the actual verdict, `stats.go:201-211`) but **never appear in `events`**.
* **Rules with `nolog: true` produce no event and no counters** (`daemon/main.go:423-425`).
* Connections answered via AskRule *do* appear: after Ask the returned rule is non-nil, so `wasMissed=false`, and `event.rule` is the user-created rule (even for `once`).
* Event shape (`daemon/statistics/event.go:25-32`): `time` = daemon-local `"2006-01-02 15:04:05"`, `unixnano` = same instant (use this), `connection` = the full `Connection` message (including env and args), `rule` = the matched rule serialised. For `list` operators the rule has `operator.list` filled (`rule.go:163-174`).
* Size warning: each event embeds `process_env`, args, tree. 250 events x full environments can exceed tonic's default 4 MiB decode limit; raise `max_decoding_message_size`. The Python UI exposes `server_max_message_length=4MiB` for the same reason (`ui/bin/opensnitch-ui:264-265`, `~/.config/opensnitch/settings.conf`). A decode failure loses the events (they are already cleared).

---

## 5. Notifications bidi stream (question 3)

```
rpc Notifications (stream NotificationReply) returns (stream Notification)
```
Daemon = client of the stream: it **sends `NotificationReply`**, the UI **sends `Notification`** (`proto/ui.proto:11,273-289`).

### 5.1 Who sends first

The **daemon** sends first, immediately after the stream opens: a hello `NotificationReply{id: 0, code: OK}` (`daemon/ui/notifications.go:381-391`; log line "Start receiving notifications"). The UI then may send Notifications at any time; the daemon blocks in `Recv()` (`:400`). The stream is opened only after `Subscribe` returned successfully (`:349-368`), from the same goroutine. Ignore replies with `id == 0`.

### 5.2 Correlation

The UI chooses `Notification.id` (Python uses a timestamp, `ui/opensnitch/nodes.py:325`: `int(str(time.time()).replace(".", ""))`). The daemon echoes it in `NotificationReply.id` (`sendNotificationReply`, `daemon/ui/notifications.go:328-344`). The daemon does not interpret the id, with one exception: for task results, ids <= 10000 are treated as "not from a UI request" and become PostAlerts instead (`daemon/ui/notifications_tasks.go:46-52`). Use large unique ids (>10000), e.g. unix nanos.

### 5.3 Reply codes

```
enum NotificationReplyCode { OK = 0; ERROR = 1; }   // proto/ui.proto:291-294
```
* `OK`: handler finished without error; `data` = "" (task results carry text in `data`).
* `ERROR`: `data` = the Go error string (`notifications.go:329-333`). When a handler loops over several rules it keeps only the **last** error (e.g. `handleActionDeleteRule`, `:132-142`; `handleActionChangeRule` reports the last failing rule `:115-130`).
* Exactly one reply per handled notification (except long-lived tasks, which stream more replies with the same id, and error paths in `handleActionTaskStart/Stop` that return **without replying**, `:157-161,195-199`).
* **Unhandled `Action`s get no reply at all** (not even ERROR): `NONE`(special), `ENABLE_FIREWALL=3`, `DISABLE_FIREWALL=4`, `LOG_LEVEL=11`, `STOP=12` have no `case` in `handleNotification` (`:292-326`). Informant must time out locally.

### 5.4 Action enum and daemon handling (`proto/ui.proto:169-195`, `daemon/ui/notifications.go:292-326`)

| Value | Action | Handled | `Notification` payload | Daemon effect |
|---|---|---|---|---|
| 0 | NONE | special | none | `type <= 0` => daemon closes the stream and reconnects (`:409-412`) |
| 1 | ENABLE_INTERCEPTION | yes | none | reconfigure proc monitor + `firewall.EnableInterception()` (`:225-238`) |
| 2 | DISABLE_INTERCEPTION | yes | none | `monitor.End()` + `firewall.DisableInterception()` (`:240-249`) |
| 3 | ENABLE_FIREWALL | **no** | | silently ignored |
| 4 | DISABLE_FIREWALL | **no** | | silently ignored |
| 5 | RELOAD_FW_RULES | yes | `sysFirewall` (SysFirewall msg) | validates, saves to the fw config file, waits up to 2 s for errors, then replies OK (`:251-290`) |
| 6 | CHANGE_CONFIG | yes | `data` = full daemon config JSON | see 5.5 |
| 7 | ENABLE_RULE | yes | `rules[]` | per rule: Deserialize, `enabled=true`, `Replace(r, saveToDisk = duration=="always")` (`:91-102`) |
| 8 | DISABLE_RULE | yes | `rules[]` | same with `enabled=false` (`:104-113`) |
| 9 | DELETE_RULE | yes | `rules[]` (only `name` used) | `Loader.Delete(name)`; removes the file only if the in-memory rule has duration `always`; deleting an unknown name returns nil (OK) (`:132-142`, `loader.go:221-240`) |
| 10 | CHANGE_RULE | yes | `rules[]` | per rule: Deserialize (error recorded if operator nil), `Replace` = add or overwrite by exact name, persisted only if `always` (`:115-130`, `loader.go:187-200`) |
| 11 | LOG_LEVEL | **no** | | ignored |
| 12 | STOP | **no** | | ignored |
| 13 | TASK_START | yes | `data` = JSON `{"Name": "...", "Data": {...}}` | starts `PidMonitor` / `NodeMonitor` / `SocketsMonitor` tasks (`:144-183`) |
| 14 | TASK_STOP | yes | `data` = same JSON | stops the task (`:185-223`) |

`Notification` message: `id, clientName, serverName, type, data, rules[], sysFirewall` (`proto/ui.proto:273-282`). Leave `clientName`/`serverName` empty (Python does, `nodes.py:315`).

**Hazard (crash):** `handleActionEnableRule` and `handleActionDisableRule` do `r, _ := rule.Deserialize(rul); r.Enabled = ...` (`daemon/ui/notifications.go:96-97,107-109`). If `rul.operator` is nil, `r` is nil and the daemon **panics** (nil pointer, whole process dies; systemd restarts after `RestartSec=30`). Always send the full rule including a non-nil `operator` for ENABLE/DISABLE, and prefer CHANGE_RULE with `enabled` toggled. CHANGE_RULE handles nil safely (`:118-122`).

**Rule transport detail:** for `type=="list"` the sub-operators must be in `operator.list[]`; `operator.data` is cleared by the daemon (`rule.go:113-127`). Sub-operators' own `list` is **not** copied (no nesting over gRPC). The old convention of a JSON string in `operator.data` is deprecated but still accepted when `list` is empty (`loader.go:375-385`).

### 5.5 CHANGE_CONFIG

`data` is the **entire daemon config as JSON** (same schema as `default-config.json`, parsed into `config.Config`, `daemon/ui/config/config.go:77-106`). The daemon: parses it (error -> ERROR reply), applies it live via `reloadConfiguration` (log level, loggers, stats limits, server address/auth reconnect, default action/duration, rules path, proc monitor, firewall, tasks path; `daemon/ui/config_utils.go:110-284`), then **overwrites `/etc/opensnitchd/default-config.json`** (`config.Save`: `chmod 0600` then write, `daemon/ui/config/config.go:122-136`; note it flips the file to 0600). Always start from the config received in Subscribe and change one key; unknown keys are dropped by the struct round-trip. Do not use CHANGE_CONFIG casually: it persists to disk as root.

### 5.6 Task JSON (`TASK_START` / `TASK_STOP`)

From `proto/ui.proto:184-192`: `{"Name": "<task>", "Data": {...strings...}}`. Names are the constants in `daemon/tasks/{pidmonitor,nodemonitor,socketsmonitor}`; e.g. PidMonitor `{"interval":"5s","pid":"1234"}`, SocketsMonitor `{"interval":"5s","states":"1,10"}`. Results stream back as `NotificationReply{id=<start id>, data=<text>}` while the task runs (`daemon/ui/notifications_tasks.go:43-88`). Informant's feature set does not need tasks; document-only.

---

## 6. Subscribe (question 5)

### 6.1 Request: what the daemon sends

`getClientConfig()` (`daemon/ui/notifications.go:35-65`):

| `ClientConfig` field | Value |
|---|---|
| `id` | `uint64(ts.UnixNano())` with `ts` a **zero** `time.Time` (`:39,56`): a meaningless constant. Ignore. |
| `name` | hostname (`core.GetHostname()`) |
| `version` | **kernel version** (`core.GetKernelVersion()`, `:38,58`), not the daemon version. Daemon version only arrives in `Statistics.daemon_version`. |
| `isFirewallRunning` | `firewall.IsRunning()` |
| `config` | raw text of `/etc/opensnitchd/default-config.json` with `\n` removed (`:36,60`). Informant can read daemon settings (address, DefaultAction, Rules.Path, Stats limits, Firewall type) from here since the file is not otherwise visible (0644 root, readable, but the path may differ). |
| `logLevel` | `log.MinLevel` |
| `rules[]` | **all** loaded rules (enabled or not, including in-memory temporary ones, excluding `once`), via `Serialize()` (`:44-50`, `rule.go:133-177`). `created` = unix seconds. |
| `systemFirewall` | serialized `system-fw.json` (`firewall.Serialize()`) |

Rules on disk (`/etc/opensnitchd/rules/*.json`) are `-rw------- root` (observed, 52 files), so **an unprivileged Informant can only learn the rule set from this message** (and rule changes it makes itself). Re-Subscribe on each reconnect resyncs it.

### 6.2 Reply: what the daemon uses

The daemon uses **only `ClientConfig.config`**, and from it **only `DefaultAction`** (`daemon/ui/notifications.go:363-367`):

```go
if tempConf, err := config.Parse(clientCfg.Config); err == nil {
    clientConnectedRule.Action = rule.Action(tempConf.DefaultAction)
}
```

* `rules`, `systemFirewall`, `logLevel`, `name`, `version`, `id`, `isFirewallRunning` in the reply are **ignored**.
* This is the "default action while a UI is connected" (3.3, 3.4): it governs what happens on AskRule failure/timeout **and** to every connection that arrives while a prompt is pending.
* If `config` is empty/unparseable, the previous value stays (initially `deny`). If it parses but has no `DefaultAction`, the action becomes `""` which `applyDefaultAction` treats as **drop**.
* The Python UI overrides it from its own settings: `service.py:809-830` (`DefaultAction` becomes `allow` if the user's default is allow, else `deny`; not persisted by the daemon). On this machine `default_action=1` (allow) in `~/.config/opensnitch/settings.conf`.
* The returned message is otherwise just echoed back: Python returns `copy.deepcopy(node_config)` with one key changed.
* Deadline for the Subscribe RPC is 10 s (`notifications.go:350`). Reply fast, and do not block it on UI work (Python forces event processing before returning, `service.py:1004-1006`).

### 6.3 When

Every time the poller transitions to connected (`daemon/ui/client.go:235-239`): at daemon start and after every reconnect; also after a daemon-side config change that triggers a reconnect (server address or auth changed, `daemon/ui/config_utils.go:140-176`). `Subscribe` then immediately opens `Notifications` (`notifications.go:368`) in the same goroutine.

---

## 7. Rule model (question 4)

### 7.1 JSON on disk (`daemon/rule/rule.go:40-53`, saved with `json.MarshalIndent`, mode 0600, `loader.go:203-216`)

```json
{
  "created": "2020-12-13T18:06:52.209804547+01:00",
  "updated": "2020-12-13T18:06:52.209857713+01:00",
  "name": "000-allow-chrome",
  "description": "",
  "action": "allow",
  "duration": "always",
  "operator": { "operand": "process.path", "data": "/opt/google/chrome/chrome", "type": "simple", "list": [], "sensitive": false },
  "enabled": true, "precedence": true, "nolog": false
}
```
(from `daemon/rule/testdata/000-allow-chrome.json`; the rule files in `/etc/opensnitchd/rules` themselves are root-only so they could not be sampled, but their names match the UI convention in 9.3, e.g. `allow-always-simple-usr-bin-tailscaled.json`, and the log shows the rule text `process.path is '/usr/bin/tailscaled'`). Protobuf `Rule` (`proto/ui.proto:155-165`) carries the same fields; `created` is int64 unix seconds, `updated` is not on the wire.

`list` example (`daemon/rule/testdata/rule-operator-list.json`):

```json
"operator": { "type": "list", "operand": "list", "sensitive": false, "data": "",
  "list": [ {"type":"simple","operand":"process.path","sensitive":false,"data":"/usr/bin/telnet"},
            {"type":"simple","operand":"dest.port","sensitive":false,"data":"53"} ] }
```
All entries are ANDed (`operator.go:447-453`). `Compile()` forces `operand = "list"` for type list (`:183-184`).

### 7.2 Allowed values

**Action** (`rule.go:20-25`): `allow`, `deny`, `reject`. (`reject` additionally kills the socket, `daemon/main.go:549-552`; the Python prompt sends only these three, `dialog.py:631-636`; Python's `drop` label maps to `deny`.) Unknown strings behave as deny/drop in matching (`main.go:541-555`; `FindFirstMatch` treats only Deny/Reject specially, `loader.go:534`, so an unknown action is a non-terminating match that then drops).

**Duration** (`rule.go:30-35`, `loader.go:342-344,458-478`):

| String | Daemon behaviour |
|---|---|
| `once` | AskRule only: used for this packet, never stored (`loader.go:404-407`). Via CHANGE_RULE/`Replace` it is **not** special-cased: stored in memory until restart (`loader.go:413-456`). Use AskRule for `once`. |
| `until restart` | in memory only, lives until the daemon restarts (`isTemporary` false, `:342-344`) |
| `always` | saved as `<rules path>/<name>.json`; reloaded on start; the only duration written to disk (`daemon/main.go:508-515`, `notifications.go:99,110,124`) |
| any `time.ParseDuration` string, e.g. `30s`, `5m`, `15m`, `30m`, `1h`, `12h` | in memory; removed by `time.AfterFunc` when it elapses (`loader.go:458-478`); lost on restart. The UI offers exactly `30s 5m 15m 30m 1h 12h` (`ui/opensnitch/dialogs/prompt/constants.py:32-37`, `utils.py:203-221`) but any parseable value works. |
| unparseable | rule is stored with no expiry (error from `scheduleTemporaryRule` is dropped on the Ask path, `loader.go:404-411`; returned as ERROR on the Replace path although the rule was already applied). Never send these. |

Switching an existing rule from `always` to anything else deletes the file (`loader.go:317-325,419-421`).

**Operator `type`** (`operator.go:29-38`, `Compile()` `:133-220`):

| type | Required operand(s) | `data` | Notes |
|---|---|---|---|
| `simple` | any non-list operand (below) | literal string | case-insensitive (`strings.EqualFold`) unless `sensitive=true` (`:286-291`). `user.name` is resolved to a uid at compile time (`:152-160`). May be empty (matches empty value, e.g. `dest.host` with no host). |
| `regexp` | any non-list operand | Go RE2 regexp | **unanchored** `MatchString` (`:293-298`). With `sensitive=false` the **pattern is lowercased** at compile and the input lowercased at match (`:175-182`), which also turns `\S \W \D \B` into `\s \w \d \b`. Observed in the live log: UI sent `[0-9A-Za-z]`, daemon shows `[0-9a-za-z]`. Avoid uppercase escapes, or set `sensitive=true`. Compile error rejects the rule. |
| `list` | operand ignored (forced `list`) | empty | `list[]` of sub-operators, AND. |
| `network` | **only `dest.network`** (`:185-188`; `source.network` exists as an operand but is rejected for this type) | CIDR, e.g. `142.250.80.0/24`, `2001:db8::/32`; 1.9.0 also accepts an alias name from `network_aliases.json` | `data` must be non-empty (`:146-149`). |
| `lists` | `lists.domains`, `lists.domains_regexp`, `lists.ips`, `lists.nets`, `lists.hash.md5` | **directory path** on the daemon host | see 7.5 |
| `range` | any numeric operand (1.9.0 only) | `min-max` e.g. `1024-65535` | `operator.go:168-172,250-274`. Not in 1.7.2. |
| `complex` | | | "for future use"; Compile returns `Unknown Operator type` |

For every type except `simple`, `regexp`, `list` an empty `data` is rejected unless operand is `true` (`:146-149`).

**Operands** (`operator.go:41-68`, matched in `Match` `:456-532`):

| Operand | Value tested |
|---|---|
| `true` | always matches (`Match :458`) |
| `process.path` | `con.Process.Path` |
| `process.command` | `strings.Join(Args, " ")` |
| `process.id` | pid as decimal string |
| `process.parent.path` | any ancestor's path |
| `process.env.<NAME>` | value of env var NAME |
| `process.hash.md5`, `process.hash.sha1` | checksum; matches vacuously if checksums disabled or process has none (`:496-509`, `hashCmp :440-445`) |
| `user.id` | uid decimal; `user.name` resolved to uid |
| `source.ip`, `source.port`, `source.network` | src side |
| `dest.ip` | dst IP text |
| `dest.host` | resolved host (may be empty) |
| `dest.port` | decimal |
| `dest.network` | dst IP in CIDR (type `network`) |
| `protocol` | `tcp`, `udp`, `tcp6`, ... (see 3.6) |
| `iface.in`, `iface.out` | interface name |
| `lists.domains` | exact lowercased host, plus (1.9.0) `*.suffix`/glob entries |
| `lists.domains_regexp` | host vs each regexp line |
| `lists.ips` | exact IP or CIDR lines |
| `lists.nets` | exact IP or CIDR lines |
| `lists.hash.md5` | md5 of process vs list |
| `list` | internal, for type `list` |

### 7.3 `sensitive`, `precedence`, `nolog`, `enabled`

* `sensitive`: case sensitivity of simple/regexp/lists comparisons (7.2). Per operator, so per sub-operator inside a list. Default false = case-insensitive.
* `enabled`: disabled rules are loaded but **not compiled** and excluded from matching (`loader.go:261-266,387-402`).
* `nolog`: if the matching rule has `nolog`, `onPacket` returns before `OnConnectionEvent`: no `events` entry, no counters, no external logger line (`daemon/main.go:423-428`).
* `precedence`: see 7.4.

### 7.4 Evaluation order (`Loader.FindFirstMatch`, `loader.go:520-541`)

1. Only enabled rules; **sorted by rule name with Go `sort.Strings`** (byte order) (`:387-402`). Hence the `000-` naming trick.
2. Iterate in that order. A matching rule becomes the current match; if its action is `deny` or `reject`, **or** `precedence == true`, the loop stops and that rule wins immediately. Otherwise the loop continues and a later match overrides the earlier one.
3. Net effect: any matching `deny`/`reject` wins unless an earlier-named `precedence` rule matched first; an allow without precedence never beats a deny; a `precedence` allow only beats denies whose names sort after it.
4. No match -> AskRule (3.1).

### 7.5 Rules directory and `lists.*` directories

* Rules dir: config `Rules.Path` (installed `/etc/opensnitchd/rules/`), overridden by `-rules-path` (the unit passes `/etc/opensnitchd/rules`) (`daemon/main.go:591-637`). Only `*.json` files directly inside are read (`filepath.Glob`, `loader.go:150-168`); subdirectories ignored. A watcher reloads on file write and unloads on file delete (`loader.go:481-518`). The daemon runs as root and writes rules mode 0600 (`loader.go:211`), so **a non-root Informant cannot read or write that directory**; every change must go through gRPC (CHANGE_RULE / DELETE_RULE).
* `lists.*` rules: `data` is a **directory**, read by the daemon (root) so any user-owned path works for it, but note root will follow whatever is there. Files matching `<dir>/*.*` are read, hidden (`.`-prefixed) files skipped (`daemon/rule/operator_lists.go:325-337`). A monitor goroutine polls every **4 s** for mtime/file-count changes and reloads (`:72-139`, sleep at `:131`). Formats: domains = hosts-file style (`0.0.0.0 host` / `127.0.0.1 host`) or bare entries; nets/ips/hash = one per line, `#` comments (`:226-310`). Domain keys are lowercased only if `sensitive=false`. Wildcards (`*.example.com`, `.example.com`, globs) only in 1.9.0.
* Rule names are file names and a loader map key; slug them. The Python UI caps at 128 chars (`utils.py:28`).

---

## 8. PostAlert (question 6, part 2)

* Daemon -> UI unary RPC; request `Alert`, reply `MsgResponse{id}` (`proto/ui.proto:12,21-70`). The reply content and errors are **ignored** (`daemon/ui/alerts.go:118-127`).
* **The daemon sends it gzip-compressed**: `grpc.UseCompressor(gzip.Name)` (`daemon/ui/alerts.go:12,126`). The Informant server must advertise/accept `gzip` (tonic: enable the `gzip` feature and `accept_compressed(CompressionEncoding::Gzip)`) or alerts fail with `Unimplemented`; the daemon will not notice.
* Deadline 1 s (`alerts.go:125`).
* Queueing: `PostAlert` pushes to a 1024-slot channel and drops the oldest when full (`daemon/ui/client.go:36,382-392`). A dispatcher goroutine holds up to 32 alerts while disconnected (oldest dropped) and flushes on connect (`alerts.go:75-116`, log "UI connected, dispathing queued alerts: N").
* Content: `id` = unix nanos; `type` ERROR/WARNING/INFO; `action` NONE/SHOW_ALERT/SAVE_TO_DB; `priority` LOW/MEDIUM/HIGH; `what` GENERIC/PROC_MONITOR/FIREWALL/CONNECTION/RULE/NETLINK/KERNEL_EVENT; `data` oneof text/proc/conn/rule/fwrule. Sources: config-load errors, eBPF/proc-monitor failures at startup, kernel events from eBPF, task results without a request id (`daemon/main.go:176-187,301-312,645-663`, `daemon/ui/config_utils.go:82`, `daemon/ui/notifications_tasks.go:54-63`).
* Python handler just emits a signal and returns `MsgResponse(id=0)` (`service.py:909-912`).

---

## 9. How opensnitch-ui builds a rule from the prompt (extra a)

Source: `ui/opensnitch/dialogs/prompt/dialog.py:623-721`, `utils.py:20-28,127-327`, `constants.py`. This is the 1.9.0 UI in the clone. The installed UI is the 1.7.2-era package; differences found by comparing the live log with the clone are listed under Unknowns.

### 9.1 Scope table (`get_combo_operator`, `utils.py:266-327`)

Combo entries are built in `_render_connection` (`dialog.py:556-575`): the fixed entries (`utils.py:127-143`), AppImage/Snap entry if the path matches (`:154-178`), destination networks (`:181-191`), destination host + parent-domain wildcards (`:193-201`, only if `dst_host != "" and != dst_ip`), IP prefix regexps (`:145-152`).

| Scope label (what the user picks) | `type` | `operand` | `data` | Notes |
|---|---|---|---|---|
| from this executable | `simple` | `process.path` | `con.process_path` | disabled if `process_id < 0` |
| from this command line | `simple` | `process.command` | `" ".join(process_args)` | falls back to `process.path` if args empty. If argv[0] is not absolute or starts with `/proc`, the rule is **forced to a `list`** adding `process.path = con.process_path` (`dialog.py:691-696`) |
| to port N | `simple` | `dest.port` | `"N"` | |
| to \<dst_ip\> | `simple` | `dest.ip` | dst IP | |
| from user \<uid\> | `simple` | `user.id` | `"uid"` | disabled if `user_id < 0` |
| from this PID | `simple` | `process.id` | `"pid"` | |
| \<exact dst host\> | `simple` | `dest.host` | host text | |
| to \*.parent.domain | `regexp` | `dest.host` | `^(\|.*\.)example\.com$` | built as `\.`-escaped labels with leading `*.` removed, wrapped `^(|.*\.)...$` (`utils.py:298-304`). For `www.api.example.com` the offered parents are `*.api.example.com` and `*.example.com` (bare TLD excluded, `:197-201`). |
| to \<ip\>/24, /16, /8 (v6: /64, /128), or a network alias | `network` | `dest.network` | CIDR text, e.g. `142.250.80.0/24` | alias entry (1.9.0 UI) adds an extra `process.path` sub-operator and `type=list` (`dialog.py:654-662`) |
| to a.b.c.\* (IP prefix) | `regexp` | `dest.ip` | `1\.2\.3\..*` | **unanchored** (substring match) (`utils.py:306-309`) |
| from /tmp/.mount_XXXXXX\*/bin (AppImage) | `regexp` | `process.path` | `^/tmp/\.mount_` + 6 chars of the dir + `[0-9A-Za-z]+\/.*<bin>$` (`utils.py:311-318`) | default target when path starts `/tmp/.mount_` (`utils.py:233-237`). The live log shows the 1.7.2 variant `[0-9A-Za-z]{6,7}` (daemon-lowercased to `[0-9a-za-z]{6,7}`) |
| from /snap/app/\*/path | `regexp` | `process.path` | `^\/snap\/<app>\/[0-9]+\/<rest, / escaped>$` (`utils.py:320-327`) | default target for `/snap` paths |

If `operator.data == ""` the rule is discarded (`dialog.py:643-646`).

### 9.2 Advanced checkboxes (`dialog.py:664-717`)

Each ticked box appends a sub-operator, and **any** of dst-IP / dst-port / uid / checksum ticked turns the rule into `type: "list"`, `operand: "list"`, with the main scope operator appended **last** in `operator.list` (`:698-717`; `_is_list_rule` `:617-621`):

* dst IP (`checkDstIP`) when main scope is not `dest.ip`: `get_combo_operator` of the IP combo (`dest.ip`, `dest.host`, a regexp, or `dest.network`)
* dst port: `{simple, dest.port, "<port>"}`
* user: `{simple, user.id, "<uid>"}`
* checksum: `{simple, process.hash.md5, "<md5>"}` if the label is non-empty
* `sensitive` is always false.

### 9.3 Names, durations, actions

* Base name `utils.get_rule_name` (`utils.py:20-28`): `slugify("<action> <duration>")` + `-simple` (or `-list` if `_is_list_rule`) -> `slugify("<that> <operator.data>")`, truncated to **128 chars**. `slugify` lowercases and collapses non-alphanumerics to `-`. Examples confirmed on this machine's rules dir: `allow-always-simple-usr-bin-tailscaled`, `allow-12h-simple-usr-bin-pacman`, `allow-12h-simple-opt-rust-cargo-bin-rustup`, `allow-12h-simple-usr-bin-python3-14` (from `/usr/bin/python3.14`).
* Checkbox extras are appended by `slugify(name + " " + extra)` where extra = IP/regex data, port, uid, or the operand text `process.hash.md5` (`dialog.py:664-683`); alias path adds the process basename.
* Collision: the UI checks its own DB and appends `-0 ... -99` (`ui/opensnitch/rules.py:165-176`, `dialog.py:719-721`). The daemon adds its own `-2, -3, ...` if the name still exists (`loader.go:351-361`).
* Duration index -> string (`utils.py:203-221`): 0 `once`, 1 `30s`, 2 `5m`, 3 `15m`, 4 `30m`, 5 `1h`, 6 `12h`, 7 `until restart`, else `always` (UI "forever"). Config default index here is 6 (`default_duration=6` in `~/.config/opensnitch/settings.conf`), hence the many `allow-12h-*` rules.
* Action: `allow`; UI "Drop" is sent as `deny`; `reject` for the reject button (`dialog.py:631-636`).
* Fixed fields: `enabled=true`, `created=now`, initial name `user.choice` replaced by the generated one (`dialog.py:626-649`). `precedence`, `nolog`, `description` are not set (all false/empty).
* **Timeout behaviour of the Python prompt**: countdown from `global/default_timeout` (30 s on this machine; code fallback 15, `constants.py:9`, `config.py:131`). On expiry `_send_rule()` runs with the currently selected defaults, producing a **real rule** with the configured default action, default target and default duration (`dialog.py:375-393,412-414`), and shows a "missed" notification (`service.py:955-963`). Informant's own policy for timeouts is a free choice; the daemon only needs an answer within 120 s.
* After answering, the Python UI mirrors temp rules in its own DB and schedules local expiry (`service.py:867-895`). Informant does not need to, but should expire its own view of `30s..12h` rules, since the daemon silently deletes them and sends no notification.

---

## 10. Socket security: /tmp/osui.sock (extra b)

* **Squatting.** `/tmp` is mode 1777 (`drwxrwxrwt`). Whoever creates `/tmp/osui.sock` first owns the endpoint. The daemon is root, and root ignores socket file permissions, so it connects to **any** listener at that path. With `Authentication.Type: simple` the daemon performs **no identity check** of the peer (`daemon/ui/auth/auth.go:45-47`). A different local user (or a process running as the user) that binds the path before the real UI receives: every Ping with recent connections including process environments and command lines, every AskRule (and so decides allow/deny for the whole machine), and can send Notifications. Notification power from source: `CHANGE_CONFIG` (persisted, root-written config incl. rules path, eBPF modules path, log file; `config.go:122-136`), `RELOAD_FW_RULES` (arbitrary system firewall rules), `CHANGE_RULE` with a crafted `name` writing `<name>.json` outside the rules dir as root (`loader.go:181,196`, no sanitisation), `DISABLE_INTERCEPTION`. This is a local privilege-escalation-class exposure by inspection; it was not exercised.
* Window of exposure: boot until the real UI binds; after a UI crash if the stale file is removed; a stale socket file owned by the user blocks bind (Python/Informant must `unlink` its own stale socket first; with the sticky bit you cannot unlink another user's file, so a squatter also causes a DoS where the real UI fails to start, see `ui/bin/opensnitch-ui:137-152`, "Other user might be running OpenSnitch UI").
* Python hardening is only a post-bind `chmod 0640` (`ui/bin/opensnitch-ui:92-98`), which does not stop root and leaves a bind/chmod gap. Current live state: `srw-r----- ncampbell` (matches).
* Abstract sockets (`unix-abstract:name`) have no file permissions at all; avoid.
* `tls-simple` / `tls-mutual` (`Server.Authentication`, `TLSOptions.CACert/ServerCert/ClientCert/ClientKey/ClientAuthType/SkipVerify`, `daemon/ui/config/config.go:19-41`, `auth.go:49-98`): the daemon verifies the UI's certificate against `CACert`/`ServerCert` unless `SkipVerify`, so a squatter without the key cannot impersonate the UI. Requires a CA and server cert provisioning, and server-name verification over a unix socket is untested here (Unknowns). The simpler fix is a private path.
* **Config key that sets the address**: `Server.Address` in `/etc/opensnitchd/default-config.json` (or `-ui-socket`). The daemon watches the config file and re-dials on change without a restart (`daemon/ui/config_utils.go:59-70,140-176`, `loadDiskConfiguration` registers an fsnotify watch).

### OPTIONAL MANUAL STEP (the user performs it with root; Informant and this research never do)

A per-user path under `$XDG_RUNTIME_DIR` (`/run/user/<uid>/`, a 0700 tmpfs directory owned by the user) cannot be squatted by other users, and root can still reach it:

1. Informant agent binds `unix:///run/user/1000/informant.sock` (uid 1000 here), creating it with mode 0600.
2. As root, edit `/etc/opensnitchd/default-config.json`: `"Server": { "Address": "unix:///run/user/1000/informant.sock", ... }` (keep the other keys). The daemon notices the change and reconnects (`config_utils.go:152-176`); alternatively restart `opensnitchd` with `-ui-socket unix:///run/user/1000/informant.sock` via a systemd drop-in.
3. Rollback: set `Address` back to `unix:///tmp/osui.sock`.

Caveats: single-user machines only (the path embeds one uid); if the user session is not running, `/run/user/<uid>/` does not exist and the daemon falls back to the disconnected default action (installed config: allow); consider that when choosing between this and a hardened `/tmp` path.

---

## 11. Quick tables (extra c)

### Duration strings accepted
`once`, `until restart`, `always`, plus any Go duration (`30s`, `5m`, `15m`, `30m`, `1h`, `12h`, `90m`, `2h30m`...). Source: `daemon/rule/rule.go:30-35`, `daemon/rule/loader.go:342-344,458-478`.

### Operator type -> accepted operands
| type | operands |
|---|---|
| simple | all non-list operands in 7.2 (`true`, `process.*`, `user.id`, `user.name`, `source.ip`, `source.port`, `dest.ip`, `dest.host`, `dest.port`, `protocol`, `iface.in`, `iface.out`, `process.env.*`) |
| regexp | same as simple |
| network | `dest.network` only |
| lists | `lists.domains`, `lists.domains_regexp`, `lists.ips`, `lists.nets`, `lists.hash.md5` |
| list | n/a (container) |
| range (1.9.0) | numeric operands |

### Hard-coded timeouts and limits
| Item | Value | Source |
|---|---|---|
| AskRule deadline | 120 s | `daemon/ui/client.go:366` |
| Ping deadline | 1 s | `client.go:341` |
| Poll/ping interval | 1 s | `client.go:225` |
| Subscribe deadline | 10 s | `notifications.go:350` |
| PostAlert deadline | 1 s, gzip | `alerts.go:125-126` |
| Requeued-packet wait | 1 s | `main.go:474` |
| Alert queues | 1024 / 32 | `client.go:36`, `alerts.go:76` |
| Events cap | `Stats.MaxEvents` (150 code default, 250 installed) | `stats.go:83` |
| By* map cap | `Stats.MaxStats` (25) | `stats.go:84` |
| Lists reload poll | 4 s | `operator_lists.go:131` |

---

## 12. Implications for Informant (extra d)

1. **Answer budget.** The daemon will wait 120 s, but the client app stalls the whole time and nothing else can be asked meanwhile. Design for a **sub-second AskRule reply in the normal case**: return a verdict immediately and keep any "decide later" state on Informant's side. If a notification-based prompt is used, bound the wait well below 120 s (the Python UI uses 30 s here), then answer with an explicit policy (deny `once`, or the user's default). Never let the RPC reach its deadline: a timeout produces no rule and applies the Subscribe-time default action, and the daemon logs an error.
2. **Never leave the daemon hanging.** Handlers for AskRule, Ping, Subscribe must always return. Ping within 1 s (ack first, persist asynchronously); Subscribe within 10 s; always honour gRPC cancellation. If the agent starts a prompt and the RPC is cancelled, dismiss the notification. Send a valid rule: `enabled=true`, non-nil `operator`, action one of allow/deny/reject, slug name, parseable duration.
3. **"Queue of unanswered prompts" is a UI-side concept.** The daemon never queues. Reply `once` with the chosen default so the held packet resolves, record the connection, and later convert to a persistent rule via `CHANGE_RULE` (duration `always` or a timed one). Connections that arrive while another AskRule is pending, or while Informant is down, never reach Informant and are not in `events` (counters only); the app will retry and the next retry triggers a fresh AskRule.
4. **Default action while connected.** Whatever `DefaultAction` Informant echoes in the Subscribe reply (`ClientConfig.config`) governs timeouts, UI-busy windows, and failed asks. Echoing the installed config keeps `allow` (fail-open); returning `"DefaultAction":"deny"` gives fail-closed during prompts but will break flows that retransmit during a prompt. This is a security/UX policy decision the plan must make explicitly (Python derives it from its own settings).
5. **Fields safe to drop.** On receive: `Statistics` counters/maps (derive from events or ignore; only `events` and `daemon_version` matter), `ClientConfig.id`, `name` (use hostname for display only), `ClientConfig.systemFirewall` (unless a firewall view is built), `PingRequest.id` (only echoed), `Connection.process_env`/`process_checksums`/`process_tree` unless needed (do not persist env to SQLite: it can contain secrets). On send: `created`, `description`, `precedence`/`nolog` unless used.
6. **Do not rely on Ping as liveness** (1.9.0 stops sending when idle); use the Notifications stream state (the hello with id 0, EOF) and gRPC connection events instead.
7. **Rule sync.** The rule set comes only from Subscribe (`rules[]`), since the rules dir is root-only. After every reconnect, rebuild local state from it. Track expiry of timed rules yourself.
8. **Rule names.** Generate slugs in the same format as the Python UI (9.3) so existing rules and future migration stay consistent; never include `/`.
9. **gRPC settings.** gzip on the server (PostAlert), raise max decoding size above 4 MiB for Ping/Subscribe, tolerate concurrent AskRule calls, and handle `uint32` wrap values (4294967295) for unknown uid/pid.
10. **Socket activation.** If a systemd `.socket` unit holds the listener while the agent is not yet running, the daemon's 1 Hz dials connect at the kernel level but no HTTP/2 handshake happens, so the gRPC state never reaches Ready (expected from `client.go:169-176,250-273`; verify, see Unknowns). The daemon treats this exactly as "UI absent": **default action `allow` (installed), no prompts, no rules**. Activation therefore does not close the gap before login or between agent restarts, and `Restart=always` with `RestartSec=30` on the daemon side is irrelevant to UI restarts. Bring the agent up early in the graphical session and keep it running; reconnect+Subscribe takes ~1 to 3 s after it binds.
11. **Panics.** Never send ENABLE_RULE/DISABLE_RULE without an operator (5.4). Prefer CHANGE_RULE.
12. **Do not use CHANGE_CONFIG** for ordinary features: it rewrites `/etc/opensnitchd/default-config.json` as root and flips it to 0600.

---

## 13. Unknowns / needs live verification

1. **Installed UI vs clone UI.** The clone's Python UI is 1.9.0; the installed package is 1.7.2-4.1. Observed difference: the AppImage regexp in the log is `{6,7}` while the clone emits `+`. Other prompt-logic differences are possible. Verify by reading `/usr/lib/python3*/site-packages/opensnitch/dialogs/prompt/utils.py` (read-only) or the upstream `v1.7.2` tag.
2. **Distro patches.** Arch's `1.7.2-4.1` binary could differ from upstream `v1.7.2`. Verify read-only with `/usr/bin/opensnitchd -version` (prints the version and exits, `daemon/main.go:565-568`) and `strings /usr/bin/opensnitchd | grep -c 'Invalid rule received, applying default action'`. The live log already matches 1.7.2 strings (`UI connected, dispathing queued alerts`, `Error while pinging UI service` as WAR).
3. **Real rule files.** `/etc/opensnitchd/rules/*.json` are `0600 root`; actual saved JSON shapes (field order, `list: null`, etc.) were not sampled. Verify by the user running `sudo cat` on one file, or by Informant receiving them via Subscribe.
4. **Reconnect timing.** The 1 to 2 s retry cadence and the "socket held but not served" behaviour (10 above) come from reading `client.go` plus grpc-go semantics. Verify safely with a throwaway daemon-side client that reuses the same dial options (a small Go test using `grpc.Dial` to a *test* unix socket in the scratchpad against a Rust server), never against the live daemon.
5. **grpc-go dial detail.** `grpc.WithDialer` + `grpc.WithInsecure` are used (deprecated APIs, `client.go:284-286`); exact handshake timeout (20 s `MinConnectTimeout` in grpc-go) before TransientFailure when the listener accepts but never speaks HTTP/2 was not confirmed.
6. **TLS over a unix socket.** Whether `tls-simple` verifies against authority `localhost` (needing a SAN) is not known. Verify with a test server.
7. **isAsking race** (3.4): two concurrent AskRule calls are possible by inspection but their frequency is unmeasured. Verify by logging concurrent AskRule entries in the agent under load.
8. **Hazard claims** (nil Deserialize panic, `name` path traversal, squatting impact) are from source reading only; not exercised against a live daemon, deliberately.
9. **Ping DeadlineExceeded event loss.** Strongly implied by order of operations (`client.go:329-345`, `stats.go:261-264`) and one log line, not directly demonstrated. Verify with a test server that sleeps 1.5 s in Ping and counts events received.
10. **`Statistics.rules` / `uptime` semantics** are as coded, but whether `uptime` resets on daemon config reload was not checked.
11. Max gRPC message size actually reached in Ping with 250 events and real environments: unmeasured. Verify by logging encoded sizes in the agent's first week of use.
12. `process_tree` entries format (`StringInt{key=path, value=pid}`) assumed from the proto; `daemon/procmon` was not read.
