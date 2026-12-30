#!/usr/bin/env bash
# Run from the repo after cargo build --profile fast:
# bash scripts/wayland-workspace-smoke.sh
# Requires Cinnamon, Xvfb, X11 input tools, and /usr/bin/python3 with PyGObject and GTK 4.
set -eu

if test "${1-}" != "--nested"; then
    exec env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET xvfb-run -a \
        dbus-run-session -- timeout 90 bash "$0" --nested
fi

root=$(mktemp -d)
export XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_STATE_HOME="$root/state"
export XDG_SESSION_TYPE=wayland XDG_CURRENT_DESKTOP= GSETTINGS_BACKEND=memory
unset XDG_ACTIVATION_TOKEN DESKTOP_STARTUP_ID FASTEDIT_FIXTURES
mkdir -m 700 "$XDG_RUNTIME_DIR"

app=
launcher=
cinnamon --wayland --nested --sm-disable >"$root/cinnamon.log" 2>&1 &
compositor=$!
cleanup() {
    for pid in "$app" "$launcher" "$compositor"; do
        if test -n "$pid"; then kill "$pid" 2>/dev/null || true; fi
    done
    echo "Smoke test logs in $root"
}
trap cleanup EXIT

wait_for() {
    for attempt in $(seq 1 160); do
        if "$@"; then return; fi
        sleep .1
    done
    echo "Timed out checking $*" >&2
    return 1
}

focus_nested() {
    for window in $(xwininfo -root -tree | awk '/"(muffin|cinnamon)"/ {print $1}'); do
        if xwininfo -id "$window" | rg -q 'Map State: IsViewable'; then
            xdotool windowfocus "$window"
            return
        fi
    done
    return 1
}

switch_workspace() {
    gdbus call --session --dest org.Cinnamon --object-path /org/Cinnamon \
        --method "org.Cinnamon.switchWorkspace$1" >/dev/null
}

refocused() {
    test "$(rg -c 'wl_keyboard.*enter' "$1")" -ge 2
}

wait_for test -S "$XDG_RUNTIME_DIR/wayland-0"
export WAYLAND_DISPLAY=wayland-0
printf 'old contents\n' >"$root/smoke.txt"

GDK_BACKEND=wayland WAYLAND_DEBUG=1 /usr/bin/python3 - "$PWD/target/fast/fastedit" "$root/new.txt" "$root/smoke.txt" \
    >"$root/launcher.log" 2>&1 <<'PY' &
import shlex
import sys

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import Gio, Gtk

app = Gtk.Application(application_id="org.example.FastEditSmokeLauncher")


def activate(application):
    window = Gtk.ApplicationWindow(application=application, title="FastEdit smoke launcher")
    window.set_default_size(450, 220)
    keys = Gtk.EventControllerKey()

    def launch(controller, key, *_):
        if key != 65293:  # Return
            return False
        context = window.get_display().get_app_launch_context()
        context.set_timestamp(controller.get_current_event_time())
        info = Gio.AppInfo.create_from_commandline(
            shlex.join(sys.argv[1:]),
            "FastEdit",
            Gio.AppInfoCreateFlags.SUPPORTS_STARTUP_NOTIFICATION,
        )
        info.launch([], context)
        return True

    keys.connect("key-pressed", launch)
    window.add_controller(keys)
    window.present()


app.connect("activate", activate)
app.run([sys.argv[0]])
PY
launcher=$!

wait_for focus_nested
wait_for rg -q 'wl_keyboard.*enter' "$root/launcher.log"
switch_workspace Right
wait_for rg -q 'wl_keyboard.*leave' "$root/launcher.log"
WAYLAND_DEBUG=1 target/fast/fastedit "$root/smoke.txt" >"$root/editor.log" 2>&1 &
app=$!
wait_for compgen -G "$XDG_RUNTIME_DIR/fastedit-ew*.sock" >/dev/null
wait_for rg -q 'wl_keyboard.*enter' "$root/editor.log"
xdotool key --clearmodifiers ctrl+a
xdotool type --clearmodifiers 'reopened edit'
test "$(cat "$root/smoke.txt")" = 'old contents'
switch_workspace Left
wait_for refocused "$root/launcher.log"
xdotool key Return
wait_for rg -q 'xdg_activation_v1.*activate\(' "$root/editor.log"
wait_for refocused "$root/editor.log"
xdotool key --clearmodifiers ctrl+s
wait_for rg -qx 'reopened edit' "$root/smoke.txt"
test "$(find "$XDG_RUNTIME_DIR" -name 'fastedit-ew*.sock' | wc -l)" -eq 1
launcher_enter_count=$(rg -c 'wl_keyboard.*enter' "$root/launcher.log")
switch_workspace Left
launcher_refocused() {
    test "$(rg -c 'wl_keyboard.*enter' "$root/launcher.log")" -gt "$launcher_enter_count"
}
wait_for launcher_refocused
echo 'Native Wayland restored the original workspace and saved the unsaved edit from the reused tab'
