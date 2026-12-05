#!/usr/bin/env bash
# Builds Flock for macOS: a release .app bundle plus a .dmg, into
# src-tauri/target/release/bundle/{macos,dmg}.
#
# Usage: scripts/build-macos.sh [extra tauri build args]
#   scripts/build-macos.sh                                      # app + dmg, this Mac's arch
#   scripts/build-macos.sh --bundles app                        # app only, faster
#   scripts/build-macos.sh --target x86_64-apple-darwin         # Intel build from an Apple Silicon Mac
#                                                               # (needs: rustup target add x86_64-apple-darwin)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "build-macos.sh only runs on macOS (this is $(uname -s))." >&2
  exit 1
fi

if [[ ! -d node_modules ]]; then
  echo "==> Installing npm dependencies"
  npm install
fi

# `createUpdaterArtifacts` makes the bundler sign the update archive, so a release build
# needs the private key. CI supplies it as a secret; locally it lives in ~/.tauri/flock.key.
if [[ -z "${TAURI_SIGNING_PRIVATE_KEY:-}" && -f "$HOME/.tauri/flock.key" ]]; then
  export TAURI_SIGNING_PRIVATE_KEY="$(cat "$HOME/.tauri/flock.key")"
fi

VERSION="$(node -p "require('$ROOT/package.json').version")"
echo "==> Building Flock $VERSION for $(uname -m) (release)"
npm run tauri -- build "$@"

# `tauri build --target <triple>` writes under target/<triple>/release instead of target/release.
TARGET=""
PROFILE="release"
previous=""
for arg in "$@"; do
  case "$arg" in
    --target=*) TARGET="${arg#--target=}" ;;
    --debug|-d) PROFILE="debug" ;;
    *)
      if [[ "$previous" == "--target" ]]; then TARGET="$arg"; fi
      ;;
  esac
  previous="$arg"
done

BUNDLE_DIR="$ROOT/src-tauri/target/$PROFILE/bundle"
if [[ -n "$TARGET" ]]; then
  BUNDLE_DIR="$ROOT/src-tauri/target/$TARGET/$PROFILE/bundle"
fi

APP="$BUNDLE_DIR/macos/Flock.app"
DMG_DIR="$BUNDLE_DIR/dmg"

echo
if [[ -d "$APP" ]]; then
  echo "App:  $APP"
else
  echo "App:  not found at $APP" >&2
  exit 1
fi

shopt -s nullglob
for dmg in "$DMG_DIR"/*.dmg; do
  # The timestamp shows whether this dmg came from the current build or an older one.
  echo "DMG:  $dmg (modified $(date -r "$dmg" '+%Y-%m-%d %H:%M'))"
done

echo
echo "Install it with scripts/reinstall-macos.sh (or copy the .app to /Applications)."
