# Informant runbook

Informant runs in the user session. It never runs as root and never writes under
`/etc` or `/usr`. opensnitchd keeps running unchanged as the system service;
Informant replaces only opensnitch-ui.

## Install

From the repository root:

```sh
./scripts/install-user.sh --dry-run   # print actions without writing
./scripts/install-user.sh             # apply
```

The script:

- installs the binary to `$HOME/.cargo/bin/informant` (`cargo install --path . --root "$HOME/.cargo" --force`);
- copies `packaging/informant.service` and `packaging/informant.socket` to
  `${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/`;
- copies the three `packaging/io.github.greysquirr3l.informant*.desktop` entries to
  `${XDG_DATA_HOME:-$HOME/.local/share}/applications/` and the icon to
  `${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/scalable/apps/`, plus the five
  tray status icons to `.../icons/hicolor/symbolic/status/`;
- runs `systemctl --user daemon-reload`.

Re-running is safe: files whose contents already match are left untouched. The
script prints the opensnitch-ui commands below but never runs them.

## Replace opensnitch-ui autostart

Run these yourself, after the install (the install script only prints them):

```sh
systemctl --user disable --now opensnitch-ui.service 2>/dev/null || true
systemctl --user mask opensnitch-ui.service
rm -f "$HOME/.config/autostart/opensnitch-ui.desktop"
```

If a session launcher (Noctalia, Hyprland `exec-once`, or a desktop-specific
startup list) starts `opensnitch-ui`, remove it there as well. A running
instance launched through `systemd-run` shows up as a transient unit:

```sh
systemctl --user list-units --type=service 'app-opensnitch_ui@*'
systemctl --user stop app-opensnitch_ui@<hash>.service
```

Do not touch `opensnitchd.service`; it is the root daemon and Informant talks to
it over the UI socket.

## Wayland session environment

The agent spawns the monitor and prompt windows, and they inherit the agent's
environment. `WAYLAND_DISPLAY` must therefore be in the systemd user manager
before the agent starts. Under Hyprland without a session wrapper, put this
first in `hyprland.conf`:

```conf
exec-once = dbus-update-activation-environment --systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP
```

Run `informant doctor` to check this and the rest of the session in one go: the
Wayland socket, the notification server's buttons and activation-token support,
the tray host and the agent. It exits 1 when something stops Informant working.
Or check by hand with `systemctl --user show-environment | grep WAYLAND_DISPLAY`. If a
window never appears, `journalctl --user -u informant` shows the window's
start-up error (the agent passes the child's stderr through).

## Enable and start

```sh
systemctl --user enable --now informant.socket informant.service
```

`informant.socket` holds `/tmp/osui.sock` with mode 0600 and passes the listener
to the agent as fd 3. If the agent restarts, the socket stays up and the
daemon's reconnects queue instead of failing. When run by hand, `informant
agent` binds `/tmp/osui.sock` itself with mode 0600; pass `--socket PATH` to
the `agent` subcommand to bind the daemon-facing socket somewhere else (the
window IPC socket stays at `$XDG_RUNTIME_DIR/informant/agent.sock`).

## Verify

```sh
systemctl --user status informant.socket informant.service
ls -l /tmp/osui.sock                 # srw-------, owned by the user
ss -xl | grep osui.sock              # listener is present while the agent runs
journalctl --user -u informant.service -f
informant status                     # talks to the agent over its local IPC socket
```

Restart resilience: `systemctl --user restart informant.service` must leave
`/tmp/osui.sock` in place (systemd holds it) and the daemon reconnects on its
next retry.

## Uninstall

```sh
systemctl --user disable --now informant.service informant.socket
rm -f "$HOME/.config/systemd/user/informant.service" \
      "$HOME/.config/systemd/user/informant.socket"
rm -f "$HOME/.local/share/applications/io.github.greysquirr3l.informant.desktop" \
      "$HOME/.local/share/applications/io.github.greysquirr3l.informant.monitor.desktop" \
      "$HOME/.local/share/applications/io.github.greysquirr3l.informant.prompt.desktop"
rm -f "$HOME/.local/share/icons/hicolor/scalable/apps/io.github.greysquirr3l.informant.svg" \
      "$HOME"/.local/share/icons/hicolor/symbolic/status/informant-*-symbolic.svg
systemctl --user daemon-reload
cargo uninstall --root "$HOME/.cargo" informant
```

The local SQLite history under `$XDG_STATE_HOME`, config under
`$XDG_CONFIG_HOME` and blocklists under `$XDG_DATA_HOME` are left behind;
delete them by hand if you want a clean slate.

## Optional manual hardening: move the UI socket off /tmp

`/tmp/osui.sock` lives in a world-writable directory. Mode 0600 keeps other
users from connecting to Informant, but opensnitchd runs as root and ignores
file modes, so another local user who wins the bind race before the socket unit
starts still receives prompts and can send notifications. The fix is to move the
daemon's `Server.Address` into the user's private runtime directory.

This step is performed by the user as root. Informant and its install script
never edit `/etc`, never restart opensnitchd and never run anything as root.

1. Point the Informant socket unit at a path inside `/run/user/<uid>/`, for
   example with `%U` (systemd expands it to your uid):

   ```ini
   [Socket]
   ListenStream=/run/user/%U/informant.sock
   SocketMode=0600
   ```

   Apply with `systemctl --user daemon-reload` and restart
   `informant.socket` / `informant.service`. The socket-activated agent follows
   the inherited descriptor, whatever path the unit names. A hand-run
   `informant agent` still defaults to `/tmp/osui.sock`; pass
   `--socket /run/user/<uid>/informant.sock` to point it at the new path.

2. As root, edit `/etc/opensnitchd/default-config.json` and change only
   `Server.Address`:

   ```json
   "Server": {
     "Address": "unix:///run/user/1000/informant.sock"
   }
   ```

   Keep the other keys. The daemon watches the config file and re-dials on
   change; if your setup does not pick it up, restart `opensnitchd` with
   `-ui-socket unix:///run/user/1000/informant.sock` via a systemd drop-in.

3. Roll back by setting `Server.Address` to `unix:///tmp/osui.sock` and
   restoring `ListenStream=/tmp/osui.sock` in the socket unit.

Caveats: the path embeds one uid, so this is for single-user machines. When the
graphical session is not running, `/run/user/<uid>/` does not exist; the daemon
then falls back to its default action for unanswered prompts (the installed
config allows).
