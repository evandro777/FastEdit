#!/usr/bin/env bash
# Renders pages of the app on a private Xvfb display with canned data (FASTEDIT_FIXTURES) and saves PNGs to
# target/ui-snapshots/<page>-<mode>.png. The real system is never scanned or changed.
# Usage: scripts/ui-snapshot.sh [page ...]   (names or numbers; default all)   MODES="empty single many" to narrow.
set -euo pipefail
cd "$(dirname "$0")/.."

# Add one entry per sidebar page, with the number the app's `page` property uses.
declare -A PAGES=([main]=main [view]=view [quick]=quick [find]=find [replace]=replace [types]=types [confirm]=confirm [settings]=settings [about]=about [notice]=notice [grep]=grep [complete]=complete [recording]=recording [repeat]=repeat [problems]=problems [bigfile]=bigfile [rename]=rename [trash]=trash)
MODES=${MODES:-"empty single many"}
# Own settings dir: the real theme, language and window size must not change what the PNGs show (set it to override).
export XDG_DATA_HOME=${XDG_DATA_HOME:-$(mktemp -d)}
OUT=target/ui-snapshots
mkdir -p "$OUT"

cargo build --quiet

# Xvfb picks a free display and reports its number, so the script can never capture someone else's screen.
DISPLAY_FILE=$(mktemp)
Xvfb -displayfd 3 -screen 0 1280x800x24 3>"$DISPLAY_FILE" >/dev/null 2>&1 &
XVFB=$!
APP=
cleanup() { [ -n "$APP" ] && kill "$APP" 2>/dev/null || true; kill "$XVFB" 2>/dev/null || true; rm -f "$DISPLAY_FILE"; }
trap cleanup EXIT
for _ in $(seq 50); do [ -s "$DISPLAY_FILE" ] && break; sleep 0.1; done
[ -s "$DISPLAY_FILE" ] || { echo "Xvfb did not start" >&2; exit 1; }
DISPLAY_NUM=:$(head -n1 "$DISPLAY_FILE")

[ $# -gt 0 ] && names=("$@") || names=("${!PAGES[@]}")

for name in "${names[@]}"; do
  page=${PAGES[$name]:-$name}
  for mode in $MODES; do
    DISPLAY=$DISPLAY_NUM FASTEDIT_FIXTURES=$mode FASTEDIT_PAGE=$page target/debug/fastedit >/dev/null 2>&1 &
    APP=$!
    for _ in $(seq 50); do
      DISPLAY=$DISPLAY_NUM xdotool search --name FastEdit >/dev/null 2>&1 && break
      sleep 0.2
    done
    # The window exists before it is painted: wait until the top-left corner is no longer the black root window.
    for _ in $(seq 100); do
      DISPLAY=$DISPLAY_NUM import -window root -crop 1x1+5+5 txt:- 2>/dev/null | grep -q '#000000' || break
      sleep 0.1
    done
    sleep 0.5
    DISPLAY=$DISPLAY_NUM import -window root "$OUT/$name-$mode.png"
    kill "$APP" 2>/dev/null || true
    wait "$APP" 2>/dev/null || true
    APP=
    echo "$OUT/$name-$mode.png"
  done
done
