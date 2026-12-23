#!/bin/sh
# User-level install for Informant.
#
# Never needs root: writes only under $HOME/.cargo,
# ${XDG_CONFIG_HOME:-$HOME/.config} and ${XDG_DATA_HOME:-$HOME/.local/share}.
# It never stops, disables or masks opensnitch-ui or opensnitchd; the commands
# for that are printed at the end for the user to run deliberately.
set -eu

usage() {
    cat <<'EOF'
Usage: scripts/install-user.sh [--dry-run]

Install informant for the current user:
  - cargo install --path . --root "$HOME/.cargo" --force
  - copy packaging/informant.{service,socket} to $XDG_CONFIG_HOME/systemd/user
  - copy packaging/io.github.greysquirr3l.informant*.desktop to $XDG_DATA_HOME/applications
  - copy the icon to $XDG_DATA_HOME/icons/hicolor/scalable/apps
  - copy the tray status icons to $XDG_DATA_HOME/icons/hicolor/symbolic/status
  - run: systemctl --user daemon-reload

--dry-run prints every action without writing or calling cargo/systemctl.
The script never starts, stops, masks or disables opensnitch-ui or opensnitchd.
EOF
}

dry_run=0
for arg in "$@"; do
    case "$arg" in
        --dry-run) dry_run=1 ;;
        -h|--help) usage; exit 0 ;;
        *)
            printf 'install-user.sh: unknown option: %s\n' "$arg" >&2
            usage >&2
            exit 2
            ;;
    esac
done

script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
repo_root=$(CDPATH='' cd -- "$script_dir/.." && pwd)

: "${HOME:?HOME must be set}"
config_home=${XDG_CONFIG_HOME:-$HOME/.config}
data_home=${XDG_DATA_HOME:-$HOME/.local/share}
unit_dir=$config_home/systemd/user
app_dir=$data_home/applications
icon_dir=$data_home/icons/hicolor/scalable/apps
icon_dst=$icon_dir/io.github.greysquirr3l.informant.svg
status_icon_dir=$data_home/icons/hicolor/symbolic/status

say() {
    printf '%s\n' "$*"
}

install_file() {
    _src=$1
    _dst=$2
    if [ -f "$_dst" ] && cmp -s "$_src" "$_dst"; then
        say "unchanged: $_dst"
        return 0
    fi
    if [ "$dry_run" -eq 1 ]; then
        say "[dry-run] would install: $_src -> $_dst"
        return 0
    fi
    _dir=$(dirname -- "$_dst")
    mkdir -p "$_dir"
    _tmp="$_dst.tmp.$$"
    if cp "$_src" "$_tmp" && chmod 0644 "$_tmp" && mv -f "$_tmp" "$_dst"; then
        say "installed: $_dst"
    else
        rm -f "$_tmp"
        return 1
    fi
}

# Install into $HOME/.cargo so the binary lands at the path the shipped
# informant.service expects (%h/.cargo/bin/informant), even when CARGO_HOME
# points somewhere else.
if [ "$dry_run" -eq 1 ]; then
    say "[dry-run] would run: (cd \"$repo_root\" && cargo install --path . --root \"$HOME/.cargo\" --force)"
else
    if ! command -v cargo >/dev/null 2>&1; then
        printf 'install-user.sh: cargo not found in PATH\n' >&2
        exit 1
    fi
    say "installing binary into $HOME/.cargo/bin"
    (cd "$repo_root" && cargo install --path . --root "$HOME/.cargo" --force)
fi

install_file "$repo_root/packaging/informant.service" "$unit_dir/informant.service"
install_file "$repo_root/packaging/informant.socket" "$unit_dir/informant.socket"
install_file "$repo_root/packaging/io.github.greysquirr3l.informant.desktop" "$app_dir/io.github.greysquirr3l.informant.desktop"
install_file "$repo_root/packaging/io.github.greysquirr3l.informant.monitor.desktop" "$app_dir/io.github.greysquirr3l.informant.monitor.desktop"
install_file "$repo_root/packaging/io.github.greysquirr3l.informant.prompt.desktop" "$app_dir/io.github.greysquirr3l.informant.prompt.desktop"
install_file "$repo_root/assets/informant_logo.svg" "$icon_dst"
for svg in "$repo_root"/packaging/icons/*.svg; do
    install_file "$svg" "$status_icon_dir/$(basename "$svg")"
done

if [ "$dry_run" -eq 1 ]; then
    say '[dry-run] would run: systemctl --user daemon-reload'
else
    systemctl --user daemon-reload
    say 'reloaded systemd --user units'
fi

cat <<EOF

Next steps (not run by this script):

  # Enable and start Informant with the graphical session:
  systemctl --user enable --now informant.socket informant.service

  # Stop opensnitch-ui from starting with the session. Run these yourself;
  # this script never stops, disables or masks opensnitch-ui or opensnitchd:
  systemctl --user disable --now opensnitch-ui.service 2>/dev/null || true
  systemctl --user mask opensnitch-ui.service
  rm -f "\$HOME/.config/autostart/opensnitch-ui.desktop"
  # If a session launcher (Noctalia, Hyprland exec-once, etc.) starts
  # opensnitch-ui, remove it there too. A running transient instance appears as
  # app-opensnitch_ui@<hash>.service; stop it by name, e.g.:
  #   systemctl --user list-units --type=service 'app-opensnitch_ui@*'
  #   systemctl --user stop app-opensnitch_ui@<hash>.service

See docs/runbook.md for verification, uninstall and optional hardening.
EOF
