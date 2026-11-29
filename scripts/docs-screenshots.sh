#!/usr/bin/env bash
# Writes the screenshots the README, the metainfo and the landing page use: docs/screenshots/<page>-light|dark.png.
# Same private Xvfb and canned data as ui-snapshot.sh; a scratch settings file fixes theme and window size.
set -euo pipefail
cd "$(dirname "$0")/.."

W=860
PAGES=(main quick settings)
for theme in light dark; do
  for p in "${PAGES[@]}"; do
    # Preferences needs a taller window to show without scrolling.
    H=640
    [ "$p" = settings ] && H=700
    data=$(mktemp -d)
    mkdir -p "$data/FastEdit"
    printf 'theme = "%s"\nwidth = %d\nheight = %d\n' "$theme" "$W" "$H" >"$data/FastEdit/settings.toml"
    XDG_DATA_HOME=$data MODES=many LC_ALL=C LANGUAGE= scripts/ui-snapshot.sh "$p" >/dev/null
    # The snapshot is the whole 1280x800 screen; the window sits at the top left.
    convert "target/ui-snapshots/$p-many.png" -crop "${W}x${H}+0+0" +repage "docs/screenshots/$p-$theme.png"
    rm -rf "$data"
  done
done
ls docs/screenshots
