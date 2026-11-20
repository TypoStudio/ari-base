#!/usr/bin/env bash
# Builds a signed screen bundle: the Vite output of `app/src`, which installed apps pick up at their
# next launch without being reinstalled (`src-tauri/src/base/ui_update.rs`).
#
#   TAURI_SIGNING_PRIVATE_KEY=<private key> TAURI_SIGNING_PRIVATE_KEY_PASSWORD=<its password> \
#     app/scripts/build-ui-bundle.sh
#
# Both come from the caller's environment; the script has no default for either.
#
# Writes dist-ui/ui-<build>.tar.xz and dist-ui/ui-latest.json, the two files to publish (see
# README-release.md), and only after that raises `build` in ui-version.json. Commit that change
# on the branch app releases are cut from: an app built without it embeds a lower `build` than the
# published bundle, and that bundle then outranks the newer screens the app has built in.
#
# Refuses a dirty tree, so the commit id recorded in the bundle says exactly what it contains, and
# refuses a `build` not above the published one, looked up in the fixed `ui` release of brand.json's
# `updateRepo` (`updater::UI_UPDATE_BASE`). UI_PUBLISH_BASE may only restate that address: anything
# else is refused before the build starts. No manifest there stops the build too, because a wrong
# address looks the same as a first release: UI_FIRST_PUBLISH=1 says this really is the first one.
#
# Raise `api` in ui-version.json by hand whenever a screen needs native commands an already installed
# app does not have. Old apps then ignore the new bundles and wait for an app update.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION_FILE="$ROOT/ui-version.json"
OUT="$ROOT/dist-ui"
TAURI="$ROOT/node_modules/.bin/tauri"

die() { echo "error: $*" >&2; exit 1; }

# The release comes from brand.json and nowhere else. A fork starts with the `ui-version.json` of the
# product it forked, so a bundle compared against (and published to) an address left over from that
# product would be measured against, or go to, that product's installed copies.
BRAND="$ROOT/../brand.json"
UPDATE_REPO="$(jq -er '.updateRepo | select(type == "string" and test("^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$") and (split("/") | all(. != "." and . != "..")))' "$BRAND")" \
  || die "$BRAND has no valid \"updateRepo\""
BASE="https://github.com/$UPDATE_REPO/releases/download/ui"
[ -z "${UI_PUBLISH_BASE:-}" ] || [ "$UI_PUBLISH_BASE" = "$BASE" ] \
  || die "UI_PUBLISH_BASE is $UI_PUBLISH_BASE but brand.json's updateRepo publishes to $BASE: refusing to build for anywhere else"

# Compared with nothing, any build number passes, so this has to be asked for.
first_publish() {
  [ "${UI_FIRST_PUBLISH:-}" = "1" ] \
    || die "$BASE/ui-latest.json has no manifest ($1): check brand.json's updateRepo, or set UI_FIRST_PUBLISH=1 if nothing has been published there yet"
  PUBLISHED=0
}

# The pages this build has: the app's own, plus those of the modules it carries (scripts/modules.mjs,
# the resolver Vite uses too). A bundle is for apps built with the same modules.
PAGES="$(node "$ROOT/../scripts/modules.mjs" --pages)" || die "could not resolve the modules of this build"

# An unsigned bundle is refused by every app, so there is no point in producing one.
[ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ] || die "TAURI_SIGNING_PRIVATE_KEY is not set"
[ -n "${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-}" ] || die "TAURI_SIGNING_PRIVATE_KEY_PASSWORD is not set"
[ -x "$TAURI" ] || die "$TAURI is missing: run yarn install at the repository root"
for tool in node tar xz yarn git curl; do command -v "$tool" >/dev/null || die "missing tool: $tool"; done
[ -z "$(git -C "$ROOT" status --porcelain)" ] || die "the working tree is not clean: commit first"
COMMIT=$(git -C "$ROOT" rev-parse HEAD)

API=$(node -p "JSON.parse(require('fs').readFileSync(process.argv[1])).api" "$VERSION_FILE")
BUILD=$(node -p "JSON.parse(require('fs').readFileSync(process.argv[1])).build + 1" "$VERSION_FILE")
ARCHIVE="$OUT/ui-$BUILD.tar.xz"

PUBLISHED_JSON="$(mktemp)"
trap '/bin/rm -f "$PUBLISHED_JSON"' EXIT
# A fetch failure must not read as "nothing published": that is how an older build would go out.
STATUS=$(curl -sS -L --retry 3 --max-time 60 -o "$PUBLISHED_JSON" -w '%{http_code}' "$BASE/ui-latest.json") \
  || die "could not read $BASE/ui-latest.json"
case "$STATUS" in
  404) first_publish "HTTP 404" ;;
  200)
    if [ "$(head -c 1 "$PUBLISHED_JSON")" = "<" ]; then
      # A self-hosted CloudFront answers a missing file with its web page and 200.
      first_publish "a web page answered"
    else
      PUBLISHED=$(node -p "const b = JSON.parse(require('fs').readFileSync(process.argv[1])).build; if (!Number.isInteger(b)) throw new Error('no build'); b" "$PUBLISHED_JSON") \
        || die "$BASE/ui-latest.json is not a manifest"
    fi
    ;;
  *) die "$BASE/ui-latest.json answered HTTP $STATUS" ;;
esac
[ "$BUILD" -gt "$PUBLISHED" ] || die "build $BUILD is not above the published build $PUBLISHED: bring ui-version.json up to date"

# Only this build's shipping pages enter the signed bundle; the gallery has a separate build.
(cd "$ROOT" && yarn -s vite:build)
node --input-type=module - "$ROOT/dist" $PAGES <<'NODE'
import { readdirSync } from 'node:fs';
const pages = process.argv.slice(3).map(p => `${p}.html`).sort();
const actual = readdirSync(process.argv[2], { recursive: true }).filter(p => p.endsWith('.html')).sort();
if (JSON.stringify(actual) !== JSON.stringify(pages)) {
  console.error('Unexpected UI page set:', actual);
  process.exit(1);
}
NODE

STAGE="$(mktemp -d)"
trap '/bin/rm -rf "$STAGE" "$PUBLISHED_JSON"' EXIT
/bin/cp -R "$ROOT/dist" "$STAGE/dist"
printf '{ "api": %d, "build": %d, "commit": "%s" }\n' "$API" "$BUILD" "$COMMIT" > "$STAGE/ui.json"

mkdir -p "$OUT"
/bin/rm -f "$OUT"/ui-*
# COPYFILE_DISABLE: macOS tar would otherwise add `._*` entries for extended attributes.
COPYFILE_DISABLE=1 tar -C "$STAGE" -cf - ui.json dist | xz -6 > "$ARCHIVE"

# The old signature was removed above, so anything here now came from this run.
"$TAURI" signer sign "$ARCHIVE"
[ -s "$ARCHIVE.sig" ] || die "signing produced no $ARCHIVE.sig"

node -e '
  const fs = require("fs");
  const [out, archive, api, build] = process.argv.slice(1);
  fs.writeFileSync(out + "/ui-latest.json", JSON.stringify({
    api: Number(api),
    build: Number(build),
    file: require("path").basename(archive),
    size: fs.statSync(archive).size,
    signature: fs.readFileSync(archive + ".sig", "utf8").trim(),
  }, null, 2) + "\n");
' "$OUT" "$ARCHIVE" "$API" "$BUILD"

printf '{ "api": %d, "build": %d }\n' "$API" "$BUILD" > "$VERSION_FILE"
echo "built $ARCHIVE (api $API, build $BUILD)"
echo "publish: $ARCHIVE and $OUT/ui-latest.json. Commit ui-version.json."
