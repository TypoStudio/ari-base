#!/usr/bin/env bash
# Tests that the release scripts take everything product-specific from brand.json: they publish to
# its `updateRepo` and nowhere else (S-04), name the bundles and assets after its `productName` and
# `slug`, and refuse bundles built under another brand.json.
#
# Every case runs a copy of the script in a throwaway tree with its own brand.json (a product called
# "Acme Notes", whose feature is "ledger"), and with `curl`, `gh`, `git`, `lipo`, `yarn` and the Tauri CLI replaced by stubs that
# only record their arguments, so nothing here touches the network, the real tree, a signing key or a
# release — not even the `--publish` cases.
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
lacks() { case "$2" in *"$3"*) no "$1 ('$3' in: $2)" ;; *) ok "$1" ;; esac; }

OTHER="https://github.com/Other/other-desktop/releases/download/ui"
PRODUCT="Acme Notes"
IDENT="com.example.acme-notes"

# <root>/brand.json and <root>/app/scripts/<the two scripts>, plus a stub bin directory whose commands
# append their arguments to <root>/calls. By default every network stub fails (exit 22); a tree made
# with STUB=ok answers like a working GitHub with nothing published yet.
make_tree() { # <updateRepo as JSON> [<more brand.json fields as JSON object>]
  local dir repo="$1" extra="${2:-}" stub
  [ -n "$extra" ] || extra='{}'
  dir="$(mktemp -d)"
  mkdir -p "$dir/app/scripts" "$dir/app/node_modules/.bin" "$dir/bin" "$dir/scripts"
  cp "$HERE/build-ui-bundle.sh" "$HERE/publish-github.sh" "$dir/app/scripts/"
  cp "$HERE/../../scripts/modules.mjs" "$dir/scripts/"
  jq -n --argjson repo "$repo" --argjson extra "$extra" --arg p "$PRODUCT" --arg i "$IDENT" \
    '{ productName: $p, slug: "acme-notes", identifier: $i, updateRepo: $repo, appFeature: "ledger", modules: [] } + $extra' > "$dir/brand.json"
  printf '{ "api": 1, "build": 1 }\n' > "$dir/app/ui-version.json"
  : > "$dir/calls"
  for stub in curl gh tauri yarn; do
    cat > "$dir/bin/$stub" <<EOF
#!/bin/sh
echo "$stub \$*" >> "$dir/calls"
[ "\${STUB:-}" = ok ] || exit 22
case "$stub \$1 \$2" in
  "curl "*) # -o <file> … -w '%{http_code}' <url>: nothing published yet
    echo 404; exit 0 ;;
  "yarn -s vite:build")
    mkdir -p dist
    for page in \$(node ../scripts/modules.mjs --pages); do echo '<!doctype html>' > dist/\$page.html; done
    [ "\${STUB_EXTRA_PAGE:-}" != 1 ] || echo '<!doctype html>' > dist/gallery.html
    exit 0 ;;
  "tauri signer sign")
    echo "stub-signature" > "\$3.sig"; exit 0 ;;
  "gh api "*)
    echo "\${STUB_LATEST:-v0.3.3}"; exit 0 ;;
  "gh release download"|"gh release view")
    exit 1 ;;
esac
exit 0
EOF
  done
  printf '#!/bin/sh\necho "git $*" >> "%s/calls"\ncase "$1" in -C) shift 2 ;; esac\n[ "$1" = rev-parse ] && echo 0000000\nexit 0\n' "$dir" > "$dir/bin/git"
  printf '#!/bin/sh\necho "x86_64 arm64"\n' > "$dir/bin/lipo"
  chmod +x "$dir/bin/"*
  ln -s "$dir/bin/tauri" "$dir/app/node_modules/.bin/tauri"
  echo "$dir"
}

ui_bundle() { # <tree> [env assignments...]
  local dir="$1"; shift
  env -u UI_PUBLISH_BASE -u UI_FIRST_PUBLISH -u STUB -u ARI_MODULES PATH="$dir/bin:$PATH" \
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

# A whole build against the stubs: nothing published yet, so it needs UI_FIRST_PUBLISH=1.
DIR="$(make_tree '"Acme/acme-desktop"')"
OUTPUT="$(ui_bundle "$DIR" STUB=ok)"
check "with nothing published and no UI_FIRST_PUBLISH, the build refuses" "$?" "1"
contains "  and says why" "$OUTPUT" "set UI_FIRST_PUBLISH=1"
lacks "  before building or signing anything" "$(cat "$DIR/calls")" "tauri signer"
OUTPUT="$(ui_bundle "$DIR" STUB=ok UI_FIRST_PUBLISH=1)"
check "a first build against the stubs succeeds" "$?" "0"
check "  and writes the bundle for build 2" "$(ls "$DIR/app/dist-ui" | tr '\n' ' ')" "ui-2.tar.xz ui-2.tar.xz.sig ui-latest.json "
check "  whose manifest carries the stub signature" \
  "$(jq -r '"\(.api) \(.build) \(.file) \(.signature)"' "$DIR/app/dist-ui/ui-latest.json")" "1 2 ui-2.tar.xz stub-signature"
check "  and whose archive holds ui.json and the screens" \
  "$(xz -dc "$DIR/app/dist-ui/ui-2.tar.xz" | tar -tf - | sort | tr '\n' ' ')" "dist/ dist/agent.html dist/chat.html dist/confirm.html dist/guide.html dist/ledger.html dist/logs.html dist/settings.html ui.json "
check "  and raises build in ui-version.json" "$(jq -c . "$DIR/app/ui-version.json")" '{"api":1,"build":2}'
OUTPUT="$(ui_bundle "$DIR" STUB=ok UI_FIRST_PUBLISH=1 STUB_EXTRA_PAGE=1)"
check "  a gallery or unknown page refuses packaging" "$?" "1"
contains "  and names the page-set error" "$OUTPUT" "Unexpected UI page set"
contains "  and signed with the checkout's own Tauri CLI" "$(cat "$DIR/calls")" "tauri signer sign $DIR/app/dist-ui/ui-2.tar.xz"
rm -rf "$DIR"

# The page set follows the modules: brand.json's, or ARI_MODULES over them.
DIR="$(make_tree '"Acme/acme-desktop"' '{"modules": ["servers", "standalone"]}')"
OUTPUT="$(ui_bundle "$DIR" STUB=ok UI_FIRST_PUBLISH=1)"
check "with brand.json's modules on, the build succeeds" "$?" "0"
check "  and its archive holds their pages too" \
  "$(xz -dc "$DIR/app/dist-ui/ui-2.tar.xz" | tar -tf - | grep html | sort | tr '\n' ' ')" "dist/agent.html dist/chat.html dist/confirm.html dist/guide.html dist/home.html dist/ledger.html dist/logs.html dist/settings.html dist/standalone.html "
rm -rf "$DIR"
DIR="$(make_tree '"Acme/acme-desktop"' '{"modules": ["standalone"]}')"
OUTPUT="$(ui_bundle "$DIR" STUB=ok UI_FIRST_PUBLISH=1)"
check "modules that do not resolve refuse" "$?" "1"
contains "  and say why" "$OUTPUT" "could not resolve the modules"
lacks "  before building anything" "$(cat "$DIR/calls")" "yarn"
rm -rf "$DIR"
DIR="$(make_tree '"Acme/acme-desktop"')"
OUTPUT="$(ui_bundle "$DIR" STUB=ok UI_FIRST_PUBLISH=1 ARI_MODULES=all)"
check "ARI_MODULES=all over brand.json's none builds" "$?" "0"
check "  every module's pages" \
  "$(xz -dc "$DIR/app/dist-ui/ui-2.tar.xz" | tar -tf - | grep -c html)" "9"
rm -rf "$DIR"

echo "publish-github.sh"

# Stand-in artifacts named the way tauri names them under brand.json's productName. The executable
# inside the bundle is named by its Info.plist, deliberately unlike anything in brand.json.
artifacts() { # <dir> [productName] [identifier] [plist version] [dmg version]
  local in="$1" product="${2:-$PRODUCT}" ident="${3:-$IDENT}" pver="${4:-0.3.3}" dver="${5:-0.3.3}"
  local app="$product.app"
  mkdir -p "$in/$app/Contents/MacOS"
  echo binary > "$in/$app/Contents/MacOS/some-cargo-package"
  python3 -c '
import plistlib, sys
plistlib.dump({"CFBundleExecutable": "some-cargo-package", "CFBundleIdentifier": sys.argv[2],
               "CFBundleShortVersionString": sys.argv[3]}, open(sys.argv[1], "wb"))
' "$in/$app/Contents/Info.plist" "$ident" "$pver"
  tar -czf "$in/$app.tar.gz" -C "$in" "$app"
  echo sig > "$in/$app.tar.gz.sig"
  echo x > "$in/${product}_${dver}_universal.dmg"
  echo x > "$in/${product}_0.3.3_x64-setup.exe"
  echo sig > "$in/${product}_0.3.3_x64-setup.exe.sig"
  echo x > "$in/notes.md"
}

publish() { # <tree> <artifact dir> [productName for the file names] [extra args...]
  local dir="$1" in="$2" product="$3"; shift 3
  PATH="$dir/bin:$PATH" bash "$dir/app/scripts/publish-github.sh" \
    --dmg "$in/${product}_0.3.3_universal.dmg" --mac-tar "$in/$product.app.tar.gz" \
    --notes "$in/notes.md" --out "$dir/out" "$@" 2>&1
}

DIR="$(make_tree '"Acme/acme-desktop"')"
artifacts "$DIR/in"
OUTPUT="$(publish "$DIR" "$DIR/in" "$PRODUCT")"
check "a macOS-only dry run succeeds" "$?" "0"
contains "it would create the release in brand.json's repository, on github.com" "$OUTPUT" "+ gh release create v0.3.3 --repo github.com/Acme/acme-desktop "
contains "  titled with brand.json's productName" "$OUTPUT" "--title Acme Notes 0.3.3"
check "  staging assets named after brand.json's slug" "$(ls "$DIR/out/v0.3.3" | tr '\n' ' ')" \
  "acme-notes_0.3.3_macOS_universal.app.tar.gz acme-notes_0.3.3_macOS_universal.dmg latest-darwin.json latest.json "
contains "  and the manifests point there" "$(cat "$DIR/out/v0.3.3/latest.json")" "https://github.com/Acme/acme-desktop/releases/latest/download/acme-notes_0.3.3_macOS_universal.app.tar.gz"
check "  for both Mac targets and nothing else" "$(jq -r '.platforms | keys | join(" ")' "$DIR/out/v0.3.3/latest.json")" "darwin-aarch64 darwin-x86_64"
check "  and no repository is named but that one" "$(grep -c -- '--repo ' <<<"$OUTPUT")" "$(grep -c -- '--repo github.com/Acme/acme-desktop ' <<<"$OUTPUT")"
check "  and a dry run calls nothing" "$(cat "$DIR/calls")" ""
rm -rf "$DIR"

DIR="$(make_tree '"Acme/acme-desktop"')"
artifacts "$DIR/in"
OUTPUT="$(publish "$DIR" "$DIR/in" "$PRODUCT" --exe "$DIR/in/${PRODUCT}_0.3.3_x64-setup.exe")"
check "with --exe (Windows, unverified) the dry run also stages the setup" "$?" "0"
check "  and a Windows manifest" "$(jq -r '.platforms | keys | join(" ")' "$DIR/out/v0.3.3/latest.json")" "darwin-aarch64 darwin-x86_64 windows-x86_64"
contains "  under the slug's name" "$(ls "$DIR/out/v0.3.3")" "acme-notes_0.3.3_Windows_x64-setup.exe"
rm -rf "$DIR"

DIR="$(make_tree '"Acme/acme-desktop"')"
artifacts "$DIR/in" "Other Product"
OUTPUT="$(publish "$DIR" "$DIR/in" "Other Product")"
check "installers named for another productName refuse" "$?" "1"
contains "  and say why" "$OUTPUT" "built under another brand.json?"
check "  and stage nothing" "$(ls "$DIR/out" 2>/dev/null)" ""
rm -rf "$DIR"

DIR="$(make_tree '"Acme/acme-desktop"')"
artifacts "$DIR/in" "$PRODUCT" "com.example.someone-else"
OUTPUT="$(publish "$DIR" "$DIR/in" "$PRODUCT")"
check "a macOS bundle with another bundle identifier refuses" "$?" "1"
contains "  and says why" "$OUTPUT" "not brand.json's identifier $IDENT"
check "  and stages nothing" "$(ls "$DIR/out" 2>/dev/null)" ""
rm -rf "$DIR"

DIR="$(make_tree '"Acme/acme-desktop"')"
artifacts "$DIR/in" "$PRODUCT" "$IDENT" "0.3.2"
OUTPUT="$(publish "$DIR" "$DIR/in" "$PRODUCT")"
check "a macOS bundle of another version than the installers refuses" "$?" "1"
contains "  and says why" "$OUTPUT" "is version 0.3.2 but the installers are 0.3.3"
rm -rf "$DIR"

DIR="$(make_tree '"Acme/acme-desktop"')"
artifacts "$DIR/in"
mv "$DIR/in/${PRODUCT}_0.3.3_x64-setup.exe" "$DIR/in/${PRODUCT}_0.3.4_x64-setup.exe"
mv "$DIR/in/${PRODUCT}_0.3.3_x64-setup.exe.sig" "$DIR/in/${PRODUCT}_0.3.4_x64-setup.exe.sig"
OUTPUT="$(publish "$DIR" "$DIR/in" "$PRODUCT" --exe "$DIR/in/${PRODUCT}_0.3.4_x64-setup.exe")"
check "a setup of another version refuses" "$?" "1"
rm -rf "$DIR"

DIR="$(make_tree 'null')"
artifacts "$DIR/in"
OUTPUT="$(publish "$DIR" "$DIR/in" "$PRODUCT")"
check "no valid updateRepo refuses" "$?" "1"
contains "  and says why" "$OUTPUT" "no valid \"updateRepo\""
rm -rf "$DIR"

DIR="$(make_tree '"Acme/acme-desktop"' '{"slug": "Acme Notes"}')"
artifacts "$DIR/in"
OUTPUT="$(publish "$DIR" "$DIR/in" "$PRODUCT")"
check "a slug that is not a plain name refuses" "$?" "1"
contains "  and says why" "$OUTPUT" "no valid \"slug\""
rm -rf "$DIR"

# --publish against the stubs: what would go out, and where. The stub GitHub has no ui release yet.
DIR="$(make_tree '"Acme/acme-desktop"')"
artifacts "$DIR/in"
mkdir -p "$DIR/ui"
echo bundle > "$DIR/ui/ui-2.tar.xz"
printf '{ "api": 1, "build": 2, "file": "ui-2.tar.xz", "size": 7, "signature": "s" }\n' > "$DIR/ui/ui-latest.json"
OUTPUT="$(STUB=ok publish "$DIR" "$DIR/in" "$PRODUCT" --ui-dir "$DIR/ui" --publish)"
check "--publish of a first screen bundle without UI_FIRST_PUBLISH refuses" "$?" "1"
lacks "  before creating any release" "$(cat "$DIR/calls")" "gh release create"
: > "$DIR/calls"
OUTPUT="$(STUB=ok UI_FIRST_PUBLISH=1 publish "$DIR" "$DIR/in" "$PRODUCT" --ui-dir "$DIR/ui" --publish)"
check "--publish against the stubs succeeds" "$?" "0"
CALLS="$(cat "$DIR/calls")"
contains "  it creates the app release as Latest" "$CALLS" "gh release create v0.3.3 --repo github.com/Acme/acme-desktop --latest --title Acme Notes 0.3.3"
contains "  the ui release as not Latest" "$CALLS" "gh release create ui --repo github.com/Acme/acme-desktop --latest=false --title Acme Notes UI bundles"
contains "  uploads the bundle" "$CALLS" "gh release upload ui $DIR/out/ui/ui-2.tar.xz --repo github.com/Acme/acme-desktop --clobber"
check "  before its manifest" "$(grep '^gh release upload' <<<"$CALLS" | awk '{ print $5 }' | xargs -n1 basename | tr '\n' ' ')" "ui-2.tar.xz ui-latest.json "
contains "  and checks Latest on github.com" "$CALLS" "gh api --hostname github.com repos/Acme/acme-desktop/releases/latest --jq .tag_name"
check "  every gh call names brand.json's repository and nothing else" \
  "$(grep -c '^gh ' <<<"$CALLS")" "$(grep -cE '^gh .*(--repo github\.com/Acme/acme-desktop( |$)|--hostname github\.com repos/Acme/acme-desktop/)' <<<"$CALLS")"
: > "$DIR/calls"
OUTPUT="$(STUB=ok STUB_LATEST=ui UI_FIRST_PUBLISH=1 publish "$DIR" "$DIR/in" "$PRODUCT" --ui-dir "$DIR/ui" --publish)"
check "--publish fails loudly when Latest is not the new app release" "$?" "1"
contains "  and says so" "$OUTPUT" "Latest release is ui, not v0.3.3"
rm -rf "$DIR"

# ── the real tree ───────────────────────────────────────────────────────────────────────────────
# Read-only: no script left here names a release repository of its own.
check "no release script in app/scripts carries a repository constant" \
  "$(grep -lE 'github\.com/[A-Za-z0-9._-]+/|REPO="[A-Za-z0-9._-]+/' "$HERE"/*.sh | grep -vE '/(test-release-target|check-brand-swap)\.sh$')" ""
# And nothing of this template's identity: the brand-swap check over this directory alone.
OUTPUT="$(bash "$HERE/check-brand-swap.sh" app/scripts 2>&1)"
RC=$?
check "app/scripts carries nothing of the template's identity under another brand.json" "$RC" "0"
[ "$RC" = 0 ] || echo "$OUTPUT" | sed -n '/^──/,$p'

echo
echo "$PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
