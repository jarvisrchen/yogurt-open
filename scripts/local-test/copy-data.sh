#!/usr/bin/env bash
# copy-data.sh             - replace the local-test copy's data with a snapshot of ~/.yogurt.
# copy-data.sh --to-yogurt - replace ~/.yogurt's data with a snapshot of the local-test copy's.
#
# Copies the database, the notes folder, and keys.json. It replaces, never merges: what it replaces
# moves to replaced-<time> inside the destination. The test copy keeps its newest one, ~/.yogurt keeps all.
# The source's data is never changed and its app may stay running. The destination's app must be stopped.
# A database from a newer yogurt than the destination's app does not open there, so that copy is refused.
set -euo pipefail

TEST="${LOCAL_TEST_DIR:-$HOME/local-test}/data"
case "${1:-}" in
  "") SRC="$HOME/.yogurt" DST="$TEST" ;;
  --to-yogurt) SRC="$TEST" DST="$HOME/.yogurt" ;;
  *) echo "usage: copy-data.sh [--to-yogurt]" >&2; exit 2 ;;
esac
[ -f "$SRC/db.sqlite" ] || { echo "No database at $SRC" >&2; exit 1; }
mkdir -p "$DST"
# A running app keeps the replaced database open and would go on writing to the moved file.
# The full path, since a bare lsof missing from PATH reads as "not open".
if [ -f "$DST/db.sqlite" ] && /usr/sbin/lsof "$DST/db.sqlite" >/dev/null 2>&1; then
  echo "Stop the app that uses $DST first (Ctrl-C in its terminal)." >&2; exit 1
fi

new="$(mktemp -d "$DST/.copy.XXXXXX")"
trap "rm -rf '$new'" EXIT
# .backup takes a consistent snapshot while the source's app keeps running.
# A read-only open fails on a WAL database whose app exited cleanly, since SQLite cannot recreate its -shm file.
sqlite3 "$SRC/db.sqlite" ".backup '$new/db.sqlite'"
chmod 600 "$new/db.sqlite"
# user_version counts the migrations applied. The destination's own database says how many its app knows,
# and an app refuses a database with more.
if [ -f "$DST/db.sqlite" ]; then
  theirs="$(sqlite3 "$new/db.sqlite" "pragma user_version")"
  ours="$(sqlite3 "$DST/db.sqlite" "pragma user_version")"
  if [ "$theirs" -gt "$ours" ]; then
    echo "Not copied: $SRC is at database version $theirs, and the app that uses $DST only knows version $ours." >&2
    echo "Update that app, start it once, and run this again. Nothing was changed." >&2
    exit 1
  fi
fi
[ -d "$SRC/notes" ] && cp -R "$SRC/notes" "$new/notes"
# Each side keeps its own Cloud entry: Supabase rotates its refresh token on each use, so a second copy signs the first out of Cloud.
(umask 077; python3 - "$SRC/keys.json" "$DST/keys.json" "$new/keys.json" <<'PY'
import json, os, sys
def load(path):
    return json.load(open(path)) if os.path.exists(path) else {}
keys, own = load(sys.argv[1]), load(sys.argv[2])
keys.pop("yogurt-cloud", None)
if "yogurt-cloud" in own:
    keys["yogurt-cloud"] = own["yogurt-cloud"]
json.dump(keys, open(sys.argv[3], "w"))
PY
)

# Each replaced-<time> holds a full keys.json, so the test copy keeps only one.
[ "$DST" = "$TEST" ] && rm -rf "$DST"/replaced-*
old="$DST/replaced-$(date +%Y%m%d-%H%M%S)"
mkdir "$old"
# An interrupt mid-swap would leave the destination with no database, and the next start would create an empty one.
trap - EXIT
trap '' INT TERM HUP
# A -wal or -shm left beside a different db.sqlite corrupts it.
for f in db.sqlite db.sqlite-wal db.sqlite-shm notes keys.json; do
  [ -e "$DST/$f" ] && mv "$DST/$f" "$old/"
done
mv "$new"/* "$DST/" || { echo "Swap failed: the new data is in $new and the old data is in $old" >&2; exit 1; }
rmdir "$new"
echo "Copied $SRC to $DST. What it replaced is in $old"
