#!/usr/bin/env bash
# The app's version lives in three files and they have to agree:
#
#   app/package.json               the release version (and what `tauri` reads for the npm side)
#   app/src-tauri/Cargo.toml       the crate version — what `env!("CARGO_PKG_VERSION")` reports,
#                                  which is the number the settings window and the updater compare
#   app/src-tauri/tauri.conf.json  the bundle version — what the installer and `latest-*.json` carry
#
# When they disagree, the app reports one number, the installer another and the update manifest a
# third, and there is no way to tell which build is running. So: one script bumps all three.
#
#   app/scripts/bump-version.sh            patch +1 on all three (the per-build rule)
#   app/scripts/bump-version.sh 0.2.0      set an explicit version
#   app/scripts/bump-version.sh --check    print the three and fail if they differ (no writes)
#
# Run it from anywhere; paths are resolved from the script's own location.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP="$(cd "$HERE/.." && pwd)"

PKG="$APP/package.json"
CARGO="$APP/src-tauri/Cargo.toml"
CONF="$APP/src-tauri/tauri.conf.json"

die() { echo "error: $*" >&2; exit 1; }

# Each file is read with a pattern anchored to its own shape, so a version string that happens to
# appear elsewhere in the file (a dependency's, an example's) cannot be mistaken for the app's.
read_pkg() { sed -n 's/^  "version": "\([^"]*\)",$/\1/p' "$PKG" | head -1; }
# `[package]`'s own version is the first `version = ` line in the file; every dependency's comes later.
read_cargo() { sed -n 's/^version = "\([^"]*\)"$/\1/p' "$CARGO" | head -1; }
read_conf() { sed -n 's/^  "version": "\([^"]*\)",$/\1/p' "$CONF" | head -1; }

PKG_VER="$(read_pkg)"
CARGO_VER="$(read_cargo)"
CONF_VER="$(read_conf)"

[ -n "$PKG_VER" ] || die "no version found in $PKG"
[ -n "$CARGO_VER" ] || die "no version found in $CARGO"
[ -n "$CONF_VER" ] || die "no version found in $CONF"

report() {
  echo "  package.json    : $1"
  echo "  Cargo.toml      : $2"
  echo "  tauri.conf.json : $3"
}

if [ "${1:-}" = "--check" ]; then
  report "$PKG_VER" "$CARGO_VER" "$CONF_VER"
  if [ "$PKG_VER" = "$CARGO_VER" ] && [ "$PKG_VER" = "$CONF_VER" ]; then
    echo "ok: all three at $PKG_VER"
    exit 0
  fi
  die "the three versions disagree — run $0 to set them together"
fi

# A bump starts from an agreed state. Bumping a mismatched tree would pick one of the three numbers
# arbitrarily and silently drop the others.
if [ "$PKG_VER" != "$CARGO_VER" ] || [ "$PKG_VER" != "$CONF_VER" ]; then
  report "$PKG_VER" "$CARGO_VER" "$CONF_VER"
  die "the three versions disagree — set them explicitly: $0 <version>"
fi

if [ $# -gt 1 ]; then
  die "usage: $0 [--check | <version>]"
fi

if [ $# -eq 1 ]; then
  NEXT="$1"
  [[ "$NEXT" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "not a x.y.z version: $NEXT"
else
  [[ "$PKG_VER" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]] || die "not a x.y.z version: $PKG_VER"
  NEXT="${BASH_REMATCH[1]}.${BASH_REMATCH[2]}.$(( BASH_REMATCH[3] + 1 ))"
fi

if [ "$NEXT" = "$PKG_VER" ]; then
  die "already at $NEXT"
fi

# Written with the same anchored patterns used to read them, through a temporary file rather than
# `sed -i`, whose spelling differs between BSD sed (macOS) and GNU sed (Linux, Git Bash on Windows).
sedi() { local expr="$1" file="$2"; sed "$expr" "$file" > "$file.tmp" && mv "$file.tmp" "$file"; }
sedi "1,/^  \"version\": \"$PKG_VER\",$/s/^  \"version\": \"$PKG_VER\",$/  \"version\": \"$NEXT\",/" "$PKG"
sedi "1,/^version = \"$CARGO_VER\"$/s/^version = \"$CARGO_VER\"$/version = \"$NEXT\"/" "$CARGO"
sedi "1,/^  \"version\": \"$CONF_VER\",$/s/^  \"version\": \"$CONF_VER\",$/  \"version\": \"$NEXT\",/" "$CONF"

report "$(read_pkg)" "$(read_cargo)" "$(read_conf)"
[ "$(read_pkg)" = "$NEXT" ] && [ "$(read_cargo)" = "$NEXT" ] && [ "$(read_conf)" = "$NEXT" ] \
  || die "the rewrite did not take — check the three files by hand"
echo "ok: $PKG_VER -> $NEXT"
echo
echo "next: cargo build (so Cargo.lock follows), then commit as"
echo "  chore(release): $NEXT"
