#!/usr/bin/env bash
# Tests that the release scripts publish to brand.json's `updateRepo` and nowhere else (S-04).
#
# Every case runs a copy of the script in a throwaway tree with its own brand.json, and with `curl`,
# `gh`, `git` and `lipo` replaced by stubs that only record their arguments, so nothing here touches
# the network, the real tree or a release.
#
#   bash app/scripts/test-release-target.sh
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

PASS=0
FAIL=0

ok() { PASS=$((PASS + 1)); echo "  ok   — $1"; }
no() { FAIL=$((FAIL + 1)); echo "  FAIL — $1"; }
check() { if [ "$2" = "$3" ]; then ok "$1"; else no "$1 (expected '$3', got '$2')"; fi; }
contains() { case "$2" in *"$3"*) ok "$1" ;; *) no "$1 (no '$3' in: $2)" ;; esac; }

OTHER="https://github.com/TypoStudio/issue-tracker-desktop/releases/download/ui"

# <root>/brand.json and <root>/app/scripts/<the two scripts>, plus a stub bin directory whose
# commands append their arguments to <root>/calls.
make_tree() {
  local dir="$(mktemp -d)" repo="$1" stub
  mkdir -p "$dir/app/scripts" "$dir/app/node_modules/.bin" "$dir/bin"
  cp "$HERE/build-ui-bundle.sh" "$HERE/publish-github.sh" "$dir/app/scripts/"
  printf '{ "slug": "x", "updateRepo": %s }\n' "$repo" > "$dir/brand.json"
  printf '{ "api": 1, "build": 1 }\n' > "$dir/app/ui-version.json"
  : > "$dir/calls"
  for stub in curl gh tauri; do
    printf '#!/bin/sh\necho "%s $*" >> "%s/calls"\nexit 22\n' "$stub" "$dir" > "$dir/bin/$stub"
  done
  printf '#!/bin/sh\necho "git $*" >> "%s/calls"\ncase "$1" in -C) shift 2 ;; esac\n[ "$1" = rev-parse ] && echo 0000000\nexit 0\n' "$dir" > "$dir/bin/git"
  printf '#!/bin/sh\necho "x86_64 arm64"\n' > "$dir/bin/lipo"
  chmod +x "$dir/bin/"*
  ln -s "$dir/bin/tauri" "$dir/app/node_modules/.bin/tauri"
  echo "$dir"
}

ui_bundle() { # <tree> [env assignments...]
  local dir="$1"; shift
  env -u UI_PUBLISH_BASE -u UI_FIRST_PUBLISH PATH="$dir/bin:$PATH" \
    TAURI_SIGNING_PRIVATE_KEY=dummy TAURI_SIGNING_PRIVATE_KEY_PASSWORD=dummy "$@" \
    bash "$dir/app/scripts/build-ui-bundle.sh" 2>&1
}

echo "build-ui-bundle.sh"

DIR="$(make_tree '"Acme/acme-desktop"')"
OUTPUT="$(ui_bundle "$DIR" UI_PUBLISH_BASE="$OTHER")"
check "an override pointing at another repository refuses" "$?" "1"
contains "and says why" "$OUTPUT" "refusing to build for anywhere else"
check "and reaches nothing: no curl, no git, no tauri" "$(cat "$DIR/calls")" ""
rm -rf "$DIR"

DIR="$(make_tree '"Acme/acme-desktop"')"
ui_bundle "$DIR" >/dev/null
contains "without an override, the published build is read from brand.json's repository" \
  "$(cat "$DIR/calls")" "curl -sS -L --retry 3 --max-time 60 -o "
contains "at its fixed ui release" "$(cat "$DIR/calls")" "https://github.com/Acme/acme-desktop/releases/download/ui/ui-latest.json"
rm -rf "$DIR"

DIR="$(make_tree '"Acme/acme-desktop"')"
ui_bundle "$DIR" UI_PUBLISH_BASE="https://github.com/Acme/acme-desktop/releases/download/ui" >/dev/null
contains "an override that restates brand.json's address is accepted" \
  "$(cat "$DIR/calls")" "https://github.com/Acme/acme-desktop/releases/download/ui/ui-latest.json"
rm -rf "$DIR"

DIR="$(make_tree '"Acme/acme-desktop"')"
OUTPUT="$(ui_bundle "$DIR" TAURI_SIGNING_PRIVATE_KEY_PASSWORD=)"
check "no key password in the environment refuses (no empty default)" "$?" "1"
contains "  and says why" "$OUTPUT" "TAURI_SIGNING_PRIVATE_KEY_PASSWORD is not set"
check "  and reaches nothing" "$(cat "$DIR/calls")" ""
rm -rf "$DIR"

for bad in 'null' '""' '"acme-desktop"' '"Acme/acme desktop"' '"Acme/../x/y"' '"Acme/.."' '"../acme"'; do
  DIR="$(make_tree "$bad")"
  OUTPUT="$(ui_bundle "$DIR")"
  check "updateRepo $bad refuses" "$?" "1"
  contains "  and says why" "$OUTPUT" "no valid \"updateRepo\""
  check "  and reaches nothing" "$(cat "$DIR/calls")" ""
  rm -rf "$DIR"
done

echo "publish-github.sh"

# A dry run on stand-in artifacts: the commands it prints are the ones --publish would run.
stage() { # <tree> → prints the dry run's output
  local dir="$1" in="$1/in" app="Simple Issue Tracker.app/Contents/MacOS"
  mkdir -p "$in/$app"
  echo binary > "$in/$app/issue-tracker-desktop"
  tar -czf "$in/x_0.3.3_universal.app.tar.gz" -C "$in" "Simple Issue Tracker.app"
  for f in x_0.3.3_universal.dmg x_0.3.3_x64-setup.exe notes.md; do echo x > "$in/$f"; done
  echo sig > "$in/x_0.3.3_universal.app.tar.gz.sig"
  echo sig > "$in/x_0.3.3_x64-setup.exe.sig"
  PATH="$dir/bin:$PATH" bash "$dir/app/scripts/publish-github.sh" \
    --dmg "$in/x_0.3.3_universal.dmg" --mac-tar "$in/x_0.3.3_universal.app.tar.gz" \
    --exe "$in/x_0.3.3_x64-setup.exe" --notes "$in/notes.md" --out "$dir/out" 2>&1
}

DIR="$(make_tree '"Acme/acme-desktop"')"
OUTPUT="$(stage "$DIR")"
check "a dry run succeeds" "$?" "0"
contains "it would create the release in brand.json's repository, on github.com" "$OUTPUT" "+ gh release create v0.3.3 --repo github.com/Acme/acme-desktop "
contains "and the manifests point there" "$(cat "$DIR/out/v0.3.3/latest.json")" "https://github.com/Acme/acme-desktop/releases/latest/download/"
check "and no repository is named but that one" "$(grep -c -- '--repo ' <<<"$OUTPUT")" "$(grep -c -- '--repo github.com/Acme/acme-desktop ' <<<"$OUTPUT")"
check "and a dry run calls nothing" "$(cat "$DIR/calls")" ""
rm -rf "$DIR"

DIR="$(make_tree 'null')"
OUTPUT="$(stage "$DIR")"
check "no valid updateRepo refuses" "$?" "1"
contains "and says why" "$OUTPUT" "no valid \"updateRepo\""
rm -rf "$DIR"

# ── the real tree ───────────────────────────────────────────────────────────────────────────────
# Read-only: no script left here names a release repository of its own.
check "no release script in app/scripts carries a repository constant" \
  "$(grep -lE 'github\.com/[A-Za-z0-9._-]+/|REPO="[A-Za-z0-9._-]+/' "$HERE"/*.sh | grep -v "/test-release-target.sh$")" ""

echo
echo "$PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
