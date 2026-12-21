# informant

Replacement front-end for the OpenSnitch firewall daemon.

## Install and run

Informant installs for the current user only; it never writes under `/etc` or
`/usr` and never runs as root.

```sh
./scripts/install-user.sh --dry-run
./scripts/install-user.sh
systemctl --user enable --now informant.socket informant.service
```

The install script prints, but never runs, the commands that stop opensnitch-ui
from starting with the session. The full procedure (install, enable, verify,
uninstall and optional socket hardening) is in [docs/runbook.md](docs/runbook.md).

Hyprland float, size and centre rules for the prompt and monitor windows are in
[docs/hyprland.md](docs/hyprland.md).
