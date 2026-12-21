#!/bin/sh
# T17 packaging checks: lint the units/entries/script, prove --dry-run writes
# nothing, and prove a second install run changes nothing. Runs against a
# temporary HOME with stub cargo/systemctl, never the real user session.
set -eu

script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
repo_root=$(CDPATH='' cd -- "$script_dir/.." && pwd)
installer=$repo_root/scripts/install-user.sh

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT HUP INT TERM

failures=0
pass() { printf 'ok   %s\n' "$*"; }
fail() { printf 'FAIL %s\n' "$*" >&2; failures=$((failures + 1)); }
skip() { printf 'skip %s\n' "$*"; }

run_tool() {
    _label=$1
    shift
    if command -v "$1" >/dev/null 2>&1; then
        if output=$("$@" 2>&1); then
            pass "$_label"
        else
            fail "$_label"
            printf '%s\n' "$output" >&2
        fi
    else
        skip "$_label ($1 not installed)"
    fi
}

# --- Script and syntax -------------------------------------------------------

if sh -n "$installer"; then
    pass "sh -n scripts/install-user.sh"
else
    fail "sh -n scripts/install-user.sh"
fi

run_tool "shellcheck scripts/install-user.sh" shellcheck -s sh "$installer"

# Static safety: the script must not reach for root or system directories, and
# must not call systemctl on opensnitch units.
if grep -nE '(^|[^a-zA-Z])(sudo|su[[:space:]]+-|/etc/|/usr/)' "$installer" >/dev/null; then
    fail "install script contains root/system paths"
else
    pass "install script has no root/system paths"
fi
executable_lines=$(sed '/^cat <<EOF$/,/^EOF$/d' "$installer" | grep -v '^[[:space:]]*#' || true)
if printf '%s\n' "$executable_lines" | grep -qE 'systemctl.*(stop|disable|mask|start|restart|opensnitch)'; then
    fail "install script executes an opensnitch systemctl command"
else
    pass "install script only prints opensnitch-ui stop commands"
fi

# --- Units and desktop entries ---------------------------------------------

if command -v systemd-analyze >/dev/null 2>&1; then
    verify_home=$tmp/verify-home
    mkdir -p "$verify_home/.cargo/bin"
    printf '#!/bin/sh\nexit 0\n' > "$verify_home/.cargo/bin/informant"
    chmod 0755 "$verify_home/.cargo/bin/informant"
    if output=$(HOME="$verify_home" systemd-analyze --user verify \
        "$repo_root/packaging/informant.service" \
        "$repo_root/packaging/informant.socket" 2>&1); then
        pass "systemd-analyze --user verify units"
    else
        fail "systemd-analyze --user verify units"
        printf '%s\n' "$output" >&2
    fi
else
    skip "systemd-analyze --user verify (systemd-analyze not installed)"
fi

if command -v desktop-file-validate >/dev/null 2>&1; then
    if output=$(desktop-file-validate \
        "$repo_root/packaging/io.github.greysquirr3l.informant.desktop" \
        "$repo_root/packaging/io.github.greysquirr3l.informant.monitor.desktop" \
        "$repo_root/packaging/io.github.greysquirr3l.informant.prompt.desktop" 2>&1); then
        pass "desktop-file-validate entries"
    else
        fail "desktop-file-validate entries"
        printf '%s\n' "$output" >&2
    fi
else
    skip "desktop-file-validate (desktop-file-validate not installed)"
fi

# --- Socket path, mode, binary path and app_id agreement --------------------

socket_unit=$repo_root/packaging/informant.socket
service_unit=$repo_root/packaging/informant.service

if grep -qx 'ListenStream=/tmp/osui.sock' "$socket_unit" \
    && grep -q 'unix:///tmp/osui.sock' "$repo_root/docs/protocol.md" \
    && grep -q 'mode 0600' "$repo_root/src/adapters/primary/grpc/socket.rs"; then
    pass "socket path /tmp/osui.sock agrees with protocol.md and socket.rs"
else
    fail "socket path agreement"
fi

if grep -qx 'SocketMode=0600' "$socket_unit" \
    && grep -q 'from_activation' "$repo_root/src/adapters/primary/grpc/socket.rs" \
    && grep -q '0o600' "$repo_root/src/adapters/primary/grpc/socket.rs"; then
    pass "socket mode 0600 agrees with the hand-run bind"
else
    fail "socket mode agreement"
fi

if grep -qx 'ExecStart=%h/.cargo/bin/informant agent' "$service_unit" \
    && grep -Fq -- '--root "$HOME/.cargo"' "$installer"; then
    pass "service ExecStart matches the install script binary path"
else
    fail "binary path agreement"
fi

desktop_entry=$(sed -n 's/^pub const DESKTOP_ENTRY: &str = "\(.*\)";$/\1/p' \
    "$repo_root/src/application/prompt_notify.rs")
if [ -n "$desktop_entry" ] && [ -f "$repo_root/packaging/$desktop_entry.desktop" ]; then
    pass "notification desktop-entry hint '$desktop_entry' has a .desktop file"
else
    fail "notification desktop-entry hint has no matching .desktop file"
fi

monitor_app=$(sed -n 's/^pub const APP_ID: &str = "\(.*\)";$/\1/p' \
    "$repo_root/src/adapters/primary/gui/gallery.rs")
if [ "$monitor_app" = "io.github.greysquirr3l.informant.monitor" ] \
    && [ -f "$repo_root/packaging/$monitor_app.desktop" ]; then
    pass "monitor APP_ID '$monitor_app' has a matching .desktop file"
else
    fail "monitor APP_ID desktop entry mismatch"
fi

prompt_app=io.github.greysquirr3l.informant.prompt
if [ -f "$repo_root/src/adapters/primary/gui/prompt/mod.rs" ]; then
    parsed=$(sed -n 's/^pub const APP_ID: &str = "\(.*\)";$/\1/p' \
        "$repo_root/src/adapters/primary/gui/prompt/mod.rs")
    if [ -n "$parsed" ]; then
        prompt_app=$parsed
    fi
fi
prompt_class=$(printf '%s' "$prompt_app" | sed 's/[.]/\\./g')
if [ -f "$repo_root/packaging/$prompt_app.desktop" ] \
    && grep -Fq "$prompt_class" "$repo_root/docs/hyprland.md"; then
    pass "prompt app_id has a .desktop file and Hyprland rule"
else
    fail "prompt app_id desktop/Hyprland mismatch"
fi

# --- Stubs and temporary HOME ----------------------------------------------

stub_bin=$tmp/stub-bin
mkdir -p "$stub_bin"

cat > "$stub_bin/cargo" <<'EOF'
#!/bin/sh
printf 'cargo %s\n' "$*" >> "$STUB_LOG_DIR/cargo.log"
root=""
prev=""
for arg in "$@"; do
    if [ "$prev" = "--root" ]; then
        root=$arg
    fi
    prev=$arg
done
if [ -z "$root" ]; then
    printf 'stub cargo: missing --root\n' >&2
    exit 1
fi
if [ ! -x "$root/bin/informant" ]; then
    mkdir -p "$root/bin"
    printf '#!/bin/sh\nexit 0\n' > "$root/bin/informant"
    chmod 0755 "$root/bin/informant"
fi
exit 0
EOF

cat > "$stub_bin/systemctl" <<'EOF'
#!/bin/sh
printf 'systemctl %s\n' "$*" >> "$STUB_LOG_DIR/systemctl.log"
exit 0
EOF

chmod 0755 "$stub_bin/cargo" "$stub_bin/systemctl"

snapshot() {
    find "$1" -mindepth 1 -printf '%y %P %s %T@ %m\n' | LC_ALL=C sort
}

# --- Dry run writes nothing --------------------------------------------------

dry_home=$tmp/dry-home
dry_logs=$tmp/dry-logs
mkdir -p "$dry_home" "$dry_logs"
before=$(snapshot "$dry_home")
if HOME="$dry_home" \
    XDG_CONFIG_HOME="$dry_home/.config" \
    XDG_DATA_HOME="$dry_home/.local/share" \
    STUB_LOG_DIR="$dry_logs" \
    PATH="$stub_bin:$PATH" \
    "$installer" --dry-run > "$tmp/dry.out" 2>&1; then
    after=$(snapshot "$dry_home")
    if [ "$before" = "$after" ] && [ -z "$(find "$dry_home" -mindepth 1 -print)" ] \
        && [ ! -e "$dry_logs/cargo.log" ] && [ ! -e "$dry_logs/systemctl.log" ]; then
        pass "dry run writes nothing and calls no external command"
    else
        fail "dry run changed the filesystem or called a stub"
    fi
    if grep -q '\[dry-run\]' "$tmp/dry.out" \
        && grep -q 'opensnitch-ui' "$tmp/dry.out"; then
        pass "dry run prints planned actions and opensnitch-ui guidance"
    else
        fail "dry run output incomplete"
    fi
else
    fail "dry run exited non-zero"
    cat "$tmp/dry.out" >&2
fi

# --- Two real runs: second changes nothing ----------------------------------

run_home=$tmp/run-home
run_logs=$tmp/run-logs
mkdir -p "$run_home" "$run_logs"

if HOME="$run_home" \
    XDG_CONFIG_HOME="$run_home/.config" \
    XDG_DATA_HOME="$run_home/.local/share" \
    STUB_LOG_DIR="$run_logs" \
    PATH="$stub_bin:$PATH" \
    "$installer" > "$tmp/run1.out" 2>&1; then
    pass "first install run succeeds"
else
    fail "first install run failed"
    cat "$tmp/run1.out" >&2
fi

first=$(snapshot "$run_home")
installed_count=$(grep -c '^installed: ' "$tmp/run1.out" || true)
if [ "$installed_count" -eq 6 ] \
    && [ -f "$run_home/.config/systemd/user/informant.service" ] \
    && [ -f "$run_home/.config/systemd/user/informant.socket" ] \
    && [ -f "$run_home/.local/share/applications/io.github.greysquirr3l.informant.desktop" ] \
    && [ -f "$run_home/.local/share/applications/io.github.greysquirr3l.informant.monitor.desktop" ] \
    && [ -f "$run_home/.local/share/applications/io.github.greysquirr3l.informant.prompt.desktop" ] \
    && [ -f "$run_home/.local/share/icons/hicolor/scalable/apps/io.github.greysquirr3l.informant.svg" ]; then
    pass "first run installs all six files under the temporary HOME"
else
    fail "first run did not install the expected files"
fi

if HOME="$run_home" \
    XDG_CONFIG_HOME="$run_home/.config" \
    XDG_DATA_HOME="$run_home/.local/share" \
    STUB_LOG_DIR="$run_logs" \
    PATH="$stub_bin:$PATH" \
    "$installer" > "$tmp/run2.out" 2>&1; then
    pass "second install run succeeds"
else
    fail "second install run failed"
    cat "$tmp/run2.out" >&2
fi

second=$(snapshot "$run_home")
if [ "$first" = "$second" ]; then
    pass "second run changes nothing (same files, modes and mtimes)"
else
    fail "second run changed the installed tree"
    printf '%s\n' "$first" > "$tmp/snap1"
    printf '%s\n' "$second" > "$tmp/snap2"
    diff -u "$tmp/snap1" "$tmp/snap2" >&2 || true
fi

if grep -q '^unchanged: ' "$tmp/run2.out" \
    && ! grep -q '^installed: ' "$tmp/run2.out"; then
    pass "second run reports every file unchanged"
else
    fail "second run did not report unchanged files"
fi

if [ "$(grep -c '^cargo install --path \. --root ' "$run_logs/cargo.log")" -eq 2 ] \
    && [ "$(grep -c '^systemctl --user daemon-reload$' "$run_logs/systemctl.log")" -eq 2 ] \
    && ! grep -Eq 'opensnitch|disable|mask|stop|start' "$run_logs/systemctl.log"; then
    pass "only cargo install and daemon-reload ran; opensnitch-ui commands were printed only"
else
    fail "unexpected commands invoked by the install script"
    cat "$run_logs/cargo.log" "$run_logs/systemctl.log" >&2
fi

if grep -q 'systemctl --user disable --now opensnitch-ui.service' "$tmp/run1.out" \
    && grep -q 'systemctl --user mask opensnitch-ui.service' "$tmp/run1.out" \
    && grep -q 'systemctl --user stop app-opensnitch_ui@<hash>.service' "$tmp/run1.out"; then
    pass "install output prints the opensnitch-ui stop commands"
else
    fail "install output is missing the opensnitch-ui stop commands"
fi

# --- Report ------------------------------------------------------------------

if [ "$failures" -ne 0 ]; then
    printf '%d check(s) failed\n' "$failures" >&2
    exit 1
fi
printf 'all checks passed\n'
