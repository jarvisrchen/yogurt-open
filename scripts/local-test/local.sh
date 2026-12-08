#!/usr/bin/env bash
# local.sh [flags] - run the latest release as a process named local-test, with no Homebrew.
#                    Takes `yogurt start` flags other than --port, --data-dir, and --voice-shortcut, which it sets.
# local.sh update  - download the latest release again.
#
# The app and its data live in $LOCAL_TEST_DIR (default ~/local-test), on port 7900,
# so it runs beside the main yogurt without sharing its database or keys.
# Voice answers Option+S, so it shares no shortcut with the main yogurt or a dev worktree.
set -euo pipefail

DIR="${LOCAL_TEST_DIR:-$HOME/local-test}"
NAME=local-test
PORT=7900
mkdir -p "$DIR"
cd "$DIR"

download() {
  local arch tarball base tmp
  arch="$(uname -m)"
  [ "$arch" = arm64 ] && arch=aarch64
  tarball="yogurt-$arch-apple-darwin.tar.gz"
  base=https://github.com/jarvisrchen/yogurt-releases/releases/latest/download
  tmp="$(mktemp -d ./.download.XXXXXX)"
  trap "rm -rf '$tmp'" EXIT
  curl -fL --progress-bar -o "$tmp/$tarball" "$base/$tarball"
  curl -fsSL -o "$tmp/SHA256SUMS" "$base/SHA256SUMS"
  (cd "$tmp" && grep -F "$tarball" SHA256SUMS | shasum -a 256 -c -)
  mkdir "$tmp/app"
  tar xzf "$tmp/$tarball" -C "$tmp/app"
  mv "$tmp/app/yogurt" "$tmp/app/$NAME"
  # The linker's ad-hoc signature carries the identifier yogurt.
  codesign -f -s - -i "$NAME" "$tmp/app/$NAME"
  "$tmp/app/$NAME" --version
  rm -rf app
  mv "$tmp/app" app
  rm -rf "$tmp"
  trap - EXIT
}

if [ "${1:-}" = update ]; then download; exit; fi
[ -x "app/$NAME" ] || download
exec "./app/$NAME" start --port "$PORT" --data-dir "$PWD/data" --voice-shortcut option+s "$@"
