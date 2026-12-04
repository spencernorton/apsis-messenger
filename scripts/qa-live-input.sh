#!/bin/sh
# qa-live-input.sh — real-input QA (APSIS_QA_ONLY=chat-live): run inside
#   <sandboxed GNOME Shell launcher> -- scripts/qa-live-input.sh <out-dir> <apsis-binary> <meson-build-dir>
# The app shows the chat fixture full screen and writes <out-dir>/live_script.txt
# (touchpad swipe, vertical scroll, right-click, click); qa-remote-input.py plays it
# through Mutter. Each phase is checked by the app; the report is <out-dir>/qa_report.json.
set -u
OUT="$1"; BIN="$2"; B="$3"
HERE="$(cd "$(dirname "$0")" && pwd)"
T="$(mktemp -d)"
mkdir -p "$OUT" "$T/cfg" "$T/data" "$T/cache" "$T/schemas"
cp "$B/data/com.norvitech.ApsisMessenger.gschema.xml" "$T/schemas/" && glib-compile-schemas "$T/schemas"
rm -f "$OUT/qa_report.json"
printf 'waitfile %s/live_script.txt\nexec %s/live_script.txt\n' "$OUT" "$OUT" > "$T/main.txt"
python3 "$HERE/qa-remote-input.py" script "$T/main.txt" > "$OUT/injector.log" 2>&1 &
INJ=$!
env GSK_RENDERER=cairo GST_PLUGIN_FEATURE_RANK="fakeaudiosink:MAX" \
  GSETTINGS_BACKEND=memory GSETTINGS_SCHEMA_DIR="$T/schemas" \
  XDG_CONFIG_HOME="$T/cfg" XDG_DATA_HOME="$T/data" XDG_CACHE_HOME="$T/cache" \
  APSIS_UI_RESOURCES_FILE="$B/src/ui/ui-resources.gresource" APSIS_RESOURCES_FILE="$B/data/resources/resources.gresource" \
  APSIS_QA_ONLY=chat-live TG_API_ID=1 TG_API_HASH=00000000000000000000000000000000 \
  timeout 300 "$BIN" --test-dc --qa-sandbox "$OUT" >"$OUT/stdout.log" 2>"$OUT/stderr.log"
RC=$?
kill $INJ 2>/dev/null; wait $INJ 2>/dev/null
rm -rf "$T"
python3 -c 'import json,sys; sys.exit(0 if json.load(open(sys.argv[1])).get("all_passed") is True else 1)' "$OUT/qa_report.json" 2>/dev/null || { echo "live input QA failed (rc=$RC): see $OUT/qa_report.json" >&2; exit 1; }
exit $RC
