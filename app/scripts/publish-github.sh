#!/usr/bin/env bash
# Publish the app to its public GitHub repository, brand.json's `updateRepo` (IST-86): the app
# release, and the fixed `ui` release that carries screen bundles.
#
#   desktop/scripts/publish-github.sh \
#     --dmg <universal .dmg> --mac-tar <.app.tar.gz> --exe <setup.exe> \
#     --notes <release notes .md> --out <staging dir> [--ui-dir <dist-ui>] [--publish]
#
# Without --publish this only stages: it writes the renamed installers and the update manifests to
# <out>/v<version>/, copies the screen bundle to <out>/ui/, and prints the commands it would run.
# The repository must already exist with at least one commit, because a tag needs one. The first
# --publish of a screen bundle needs UI_FIRST_PUBLISH=1, as build-ui-bundle.sh does.
#
# Asset names have no spaces because GitHub rewrites them, and a manifest URL would then miss.
set -euo pipefail

die() { echo "error: $*" >&2; exit 1; }

# The repository comes from brand.json and nowhere else. These scripts started as another product's,
# which shares this one's signing key and version numbers, so a stale constant here would publish
# into that product's update channel. Every `gh` call names github.com itself, so GH_HOST cannot move it.
BRAND="$(cd "$(dirname "$0")/../.." && pwd)/brand.json"
REPO="$(jq -er '.updateRepo | select(type == "string" and test("^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$") and (split("/") | all(. != "." and . != "..")))' "$BRAND")" \
  || die "$BRAND has no valid \"updateRepo\""
# The same address as `updater::UPDATE_BASE`, which is what installed apps read.
BASE="https://github.com/$REPO/releases/latest/download"
PRODUCT="Simple Issue Tracker"
BINARY="issue-tracker-desktop"
ASSET="Simple-Issue-Tracker"
UI_TAG="ui"

DMG=""; MAC_TAR=""; EXE=""; NOTES=""; OUT=""; UI_DIR=""; PUBLISH=0

while [ $# -gt 0 ]; do
  case "$1" in
    --dmg) DMG="${2:-}"; shift 2 ;;
    --mac-tar) MAC_TAR="${2:-}"; shift 2 ;;
    --exe) EXE="${2:-}"; shift 2 ;;
    --notes) NOTES="${2:-}"; shift 2 ;;
    --out) OUT="${2:-}"; shift 2 ;;
    --ui-dir) UI_DIR="${2:-}"; shift 2 ;;
    --publish) PUBLISH=1; shift ;;
    *) die "unknown argument: $1" ;;
  esac
done
[ -n "$DMG" ] && [ -n "$MAC_TAR" ] && [ -n "$EXE" ] && [ -n "$NOTES" ] && [ -n "$OUT" ] \
  || die "usage: $0 --dmg <dmg> --mac-tar <app.tar.gz> --exe <setup.exe> --notes <md> --out <dir> [--ui-dir <dir>] [--publish]"
for f in "$DMG" "$MAC_TAR" "$MAC_TAR.sig" "$EXE" "$EXE.sig" "$NOTES"; do
  [ -s "$f" ] || die "missing or empty: $f"
done

# The version comes out of the file names tauri produced, so it cannot disagree with the bundles, and
# the tag can only ever be v<semver>, never the `ui` tag.
version_of() { basename "$1" | sed -nE 's/^[^_]+_([0-9]+\.[0-9]+\.[0-9]+)_.*/\1/p'; }
VERSION="$(version_of "$DMG")"
[ -n "$VERSION" ] || die "cannot read a version out of $(basename "$DMG")"
[ "$(version_of "$EXE")" = "$VERSION" ] || die "macOS is $VERSION but the setup is $(version_of "$EXE"): latest.json carries one version"
TAG="v$VERSION"

# A signature left over from an earlier build verifies against the wrong bundle and breaks every update.
[ "$(stat -f %m "$MAC_TAR.sig")" -ge "$(stat -f %m "$MAC_TAR")" ] || die "$(basename "$MAC_TAR").sig is older than the bundle"

WORK="$(mktemp -d)"
trap '/bin/rm -rf "$WORK"' EXIT
tar -xzf "$MAC_TAR" -C "$WORK" "$PRODUCT.app/Contents/MacOS/$BINARY" || die "$(basename "$MAC_TAR") does not contain $PRODUCT.app"
lipo -archs "$WORK/$PRODUCT.app/Contents/MacOS/$BINARY" | grep -q x86_64 || die "the macOS bundle is not universal"
lipo -archs "$WORK/$PRODUCT.app/Contents/MacOS/$BINARY" | grep -q arm64 || die "the macOS bundle is not universal"

DMG_NAME="${ASSET}_${VERSION}_macOS_universal.dmg"
TAR_NAME="${ASSET}_${VERSION}_macOS_universal.app.tar.gz"
EXE_NAME="${ASSET}_${VERSION}_Windows_x64-setup.exe"

STAGE="$OUT/$TAG"
mkdir -p "$STAGE"
/bin/cp -f "$DMG" "$STAGE/$DMG_NAME"
/bin/cp -f "$MAC_TAR" "$STAGE/$TAR_NAME"
/bin/cp -f "$EXE" "$STAGE/$EXE_NAME"

STAGE="$STAGE" VERSION="$VERSION" \
MAC_URL="$BASE/$TAR_NAME" MAC_SIG="$(cat "$MAC_TAR.sig")" \
WIN_URL="$BASE/$EXE_NAME" WIN_SIG="$(cat "$EXE.sig")" python3 <<'PY'
import datetime, json, os

env = os.environ
now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
mac = {"signature": env["MAC_SIG"], "url": env["MAC_URL"]}
win = {"signature": env["WIN_SIG"], "url": env["WIN_URL"]}

def save(name, platforms):
    manifest = {"version": env["VERSION"], "notes": "", "pub_date": now, "platforms": platforms}
    with open(f"{env['STAGE']}/{name}", "w") as f:
        json.dump(manifest, f, indent=2)
        f.write("\n")

# One universal bundle serves both Macs, so both keys point at the same file.
darwin = {"darwin-aarch64": mac, "darwin-x86_64": mac}
windows = {"windows-x86_64": win}
save("latest-darwin.json", darwin)
save("latest-windows.json", windows)
save("latest.json", {**darwin, **windows})
PY

UI_TAR=""
if [ -n "$UI_DIR" ]; then
  [ -s "$UI_DIR/ui-latest.json" ] || die "missing or empty: $UI_DIR/ui-latest.json"
  UI_NAME="$(python3 -c "import json,sys; print(json.load(open(sys.argv[1]))['file'])" "$UI_DIR/ui-latest.json")"
  [ -s "$UI_DIR/$UI_NAME" ] || die "ui-latest.json names $UI_NAME, which is not in $UI_DIR"
  mkdir -p "$OUT/$UI_TAG"
  /bin/cp -f "$UI_DIR/$UI_NAME" "$UI_DIR/ui-latest.json" "$OUT/$UI_TAG/"
  UI_TAR="$OUT/$UI_TAG/$UI_NAME"
fi

run() { echo "+ $*"; [ "$PUBLISH" = 0 ] || "$@"; }

# The same guard as build-ui-bundle.sh, here too because dist-ui can be older than what is published
# and --clobber would replace the newer bundle. Before the app release, so a refusal publishes nothing.
if [ "$PUBLISH" = 1 ] && [ -n "$UI_TAR" ]; then
  if gh release download "$UI_TAG" --repo "github.com/$REPO" -p ui-latest.json -O "$WORK/published-ui.json" 2>/dev/null; then
    read -r UI_BUILD PUBLISHED_BUILD < <(python3 -c "import json,sys; print(json.load(open(sys.argv[1]))['build'], json.load(open(sys.argv[2]))['build'])" "$OUT/$UI_TAG/ui-latest.json" "$WORK/published-ui.json")
    [ "$UI_BUILD" -gt "$PUBLISHED_BUILD" ] || die "ui build $UI_BUILD is not above the published build $PUBLISHED_BUILD"
  else
    [ "${UI_FIRST_PUBLISH:-}" = "1" ] || die "could not read ui-latest.json from the $UI_TAG release: check the repository, or set UI_FIRST_PUBLISH=1 if no bundle has been published yet"
  fi
fi

[ "$PUBLISH" = 1 ] && echo "=== publishing to $REPO ===" || echo "=== dry run: staged in $OUT, nothing is published ==="

# --latest is what releases/latest/download follows. gh attaches the assets to a draft and only then
# publishes it, so no one sees a manifest whose installer is not there yet.
run gh release create "$TAG" --repo "github.com/$REPO" --latest \
  --title "$PRODUCT $VERSION" --notes-file "$NOTES" \
  "$OUT/$TAG/$DMG_NAME" "$OUT/$TAG/$TAR_NAME" "$OUT/$TAG/$EXE_NAME" \
  "$OUT/$TAG/latest-darwin.json" "$OUT/$TAG/latest-windows.json" "$OUT/$TAG/latest.json"

if [ -n "$UI_TAR" ]; then
  # Never without --latest=false: if `ui` became Latest, releases/latest/download would lose the app
  # manifests and every installed app would stop finding updates.
  if [ "$PUBLISH" = 0 ] || ! gh release view "$UI_TAG" --repo "github.com/$REPO" >/dev/null 2>&1; then
    run gh release create "$UI_TAG" --repo "github.com/$REPO" --latest=false \
      --title "$PRODUCT UI bundles" \
      --notes "Signed screen bundles for $PRODUCT. Not an app or Standalone package release."
  fi
  # The bundle first: an app that reads the manifest early would otherwise fetch a missing bundle.
  run gh release upload "$UI_TAG" "$UI_TAR" --repo "github.com/$REPO" --clobber
  run gh release upload "$UI_TAG" "$OUT/$UI_TAG/ui-latest.json" --repo "github.com/$REPO" --clobber
fi

if [ "$PUBLISH" = 1 ]; then
  LATEST="$(gh api --hostname github.com "repos/$REPO/releases/latest" --jq .tag_name)"
  [ "$LATEST" = "$TAG" ] || die "the repository's Latest release is $LATEST, not $TAG: fix this before apps look for updates"
  echo "Latest release: $LATEST"
fi
