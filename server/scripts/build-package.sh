#!/usr/bin/env bash
# Builds the Standalone server package on macOS, for macOS or Windows (design §6.4).
#
#   server/scripts/build-package.sh [--platform darwin|windows] [--arch arm64|x64|all] [--out DIR] [--work DIR] [--no-web]
#
#   --platform  default darwin. windows is x64 only (Windows on Arm runs it emulated); nothing in it
#               runs here, it only needs a download
#   --arch      default all (darwin-arm64 and darwin-x64)
#   --out       archives + manifests, default /tmp/<slug>-standalone-out
#   --work      download cache, default /tmp/<slug>-standalone-work
#   --no-web    leave web/dist out even if it is built: the server shows its placeholder page
#
# The web build is not made here. web/dist is packaged when it exists (build it first), and checked
# for anything it would load from outside this computer; without it the server's placeholder page
# is what the window shows.
#
# Output per arch, with <name> = <slug>-standalone-<version>-<platform>-<arch>:
#   <out>/<name>.tar.xz                       the package (flat: node/ server/ web/dist/ brand.json manifest.json)
#   <out>/<name>.json                         manifest with the archive's sha256, size and signature
#   <out>/standalone-<platform>-<arch>.json   the same manifest under the fixed name the app asks a release for
#   <out>/stage/<platform>-<arch>/            the unpacked package (run it with scripts/run-package.mjs --pkg)
#
# Signing: only when TAURI_SIGNING_PRIVATE_KEY is set (the key itself, as `tauri signer` takes it), and
# then with this checkout's own Tauri CLI, called by path (security review S-21). Otherwise the
# archive is unsigned (signature: null) and only a debug build of the app installs it, from a file.
set -euo pipefail

NODE_VERSION=26.13.0
# Pinned from https://nodejs.org/dist/v26.13.0/SHASUMS256.txt (2026-11-09); also re-checked
# against the live SHASUMS256.txt on every download.
NODE_SHA256_arm64=6f5b3187d9df9fc007e881167905bc7d69ad26450ddc377c83d63256a2495b6e
NODE_SHA256_x64=8bd636bc981a92e1ab930c02340eece2076eb1aaf94d14e421cdeeddc1292298
NODE_SHA256_WIN_x64=dcc60d59a0746999f99064a01c020445d54d84228c691cdbf25b49ac3b59150a

HERE=$(cd "$(dirname "$0")/.." && pwd)        # server
ROOT=$(cd "$HERE/.." && pwd)                  # repository root
SLUG=$(node -p "require('$ROOT/brand.json').slug")
[[ "$SLUG" =~ ^[a-z0-9-]+$ ]] || { echo "brand.json slug is not a plain name: $SLUG" >&2; exit 1; }

ARCHES=(arm64 x64)
PLATFORM=darwin
OUT=/tmp/$SLUG-standalone-out
WORK=/tmp/$SLUG-standalone-work
WITH_WEB=1
while [ $# -gt 0 ]; do
  case "$1" in
    --platform) case "$2" in darwin|windows) PLATFORM=$2 ;; *) echo "bad --platform $2" >&2; exit 2 ;; esac; shift 2 ;;
    --arch) case "$2" in all) ARCHES=(arm64 x64) ;; arm64|x64) ARCHES=("$2") ;; *) echo "bad --arch $2" >&2; exit 2 ;; esac; shift 2 ;;
    --out) OUT=$2; shift 2 ;;
    --work) WORK=$2; shift 2 ;;
    --no-web) WITH_WEB=0; shift ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
[ "$PLATFORM" = darwin ] || ARCHES=(x64)

pkg() { node -p "const p = require('$HERE/package.json'); $1"; }
VERSION=$(pkg "p.version")
# Security review S-33: the app refuses any package below the version it was built knowing of.
FLOOR=$(node -p "require('$ROOT/app/standalone-floor.json').version || ''")
if [ -n "$FLOOR" ] && node -e '
  const [a, b] = process.argv.slice(1).map((v) => v.split(".").map(Number))
  process.exit((a[0] - b[0] || a[1] - b[1] || a[2] - b[2]) < 0 ? 0 : 1)' "$VERSION" "$FLOOR"; then
  echo "server/package.json version $VERSION is below app/standalone-floor.json $FLOOR: the app would refuse it" >&2; exit 1
fi
RUN_CONTRACT=$(pkg "p.standalone.runContract")
APP_RANGE=$(pkg "p.standalone.appVersionRange")
[ "$(pkg "p.standalone.nodeVersion")" = "$NODE_VERSION" ] \
  || { echo "package.json standalone.nodeVersion differs from NODE_VERSION in this script" >&2; exit 1; }
# Nothing is installed into the package: a runtime dependency would be missing from it.
[ "$(pkg "Object.keys(p.dependencies || {}).length")" = 0 ] \
  || { echo "server/package.json has runtime dependencies; this script does not install any" >&2; exit 1; }

say() { printf '\n== %s\n' "$*"; }
mb() { du -sk "$1" | awk '{printf "%.1f MB", $1/1024}'; }

[ "$(uname -s)" = Darwin ] || { echo "macOS only (lipo, codesign, stat -f)" >&2; exit 1; }
for t in lipo codesign shasum xz unzip curl node git; do command -v "$t" >/dev/null || { echo "missing tool: $t" >&2; exit 1; }; done
for f in LICENSE NOTICE; do [ -f "$ROOT/$f" ] || { echo "no $f at the repository root: the package carries it" >&2; exit 1; }; done

WEB_DIST=""
if [ "$WITH_WEB" = 1 ] && [ -f "$ROOT/web/dist/index.html" ]; then
  WEB_DIST="$ROOT/web/dist"
  for f in .env .env.local .env.production .env.production.local; do
    [ -e "$ROOT/web/$f" ] && { echo "web/$f exists; its values may be baked into web/dist. Build from a clean worktree." >&2; exit 1; }
  done
fi

mkdir -p "$OUT" "$WORK/cache"
GIT_COMMIT=$(git -C "$ROOT" rev-parse --short HEAD)
GIT_DIRTY=$([ -z "$(git -C "$ROOT" status --porcelain -- server brand.json web/src)" ] && echo false || echo true)

for ARCH in "${ARCHES[@]}"; do
  NAME="$SLUG-standalone-$VERSION-$PLATFORM-$ARCH"
  STAGE="$OUT/stage/$PLATFORM-$ARCH"
  rm -rf "$STAGE" && mkdir -p "$STAGE/node/bin" "$STAGE/server"

  # ── node ──────────────────────────────────────────────────────────────────
  say "$PLATFORM-$ARCH: node v$NODE_VERSION"
  if [ "$PLATFORM" = windows ]; then
    TARBALL="node-v$NODE_VERSION-win-$ARCH.zip"
    PINNED_VAR="NODE_SHA256_WIN_$ARCH"
  else
    TARBALL="node-v$NODE_VERSION-darwin-$ARCH.tar.xz"
    PINNED_VAR="NODE_SHA256_$ARCH"
  fi
  [ -f "$WORK/cache/$TARBALL" ] || curl -fsSL -o "$WORK/cache/$TARBALL" "https://nodejs.org/dist/v$NODE_VERSION/$TARBALL"
  curl -fsSL -o "$WORK/cache/SHASUMS256-$NODE_VERSION.txt" "https://nodejs.org/dist/v$NODE_VERSION/SHASUMS256.txt"
  ACTUAL=$(shasum -a 256 "$WORK/cache/$TARBALL" | awk '{print $1}')
  PUBLISHED=$(awk -v f="$TARBALL" '$2 == f {print $1}' "$WORK/cache/SHASUMS256-$NODE_VERSION.txt")
  if [ "$ACTUAL" != "${!PINNED_VAR}" ] || [ "$ACTUAL" != "$PUBLISHED" ]; then
    echo "node tarball sha256 mismatch: actual $ACTUAL pinned ${!PINNED_VAR} published $PUBLISHED" >&2
    rm -f "$WORK/cache/$TARBALL"; exit 1
  fi
  echo "  sha256 ok ($ACTUAL)"
  NODE_X="$WORK/node-$PLATFORM-$ARCH" && rm -rf "$NODE_X" && mkdir -p "$NODE_X"
  if [ "$PLATFORM" = windows ]; then
    NODE_ENTRY=node/bin/node.exe
    unzip -q -j "$WORK/cache/$TARBALL" "node-v$NODE_VERSION-win-$ARCH/node.exe" "node-v$NODE_VERSION-win-$ARCH/LICENSE" -d "$NODE_X"
    cp "$NODE_X/node.exe" "$STAGE/$NODE_ENTRY"
  else
    NODE_ENTRY=node/bin/node
    tar -xJf "$WORK/cache/$TARBALL" -C "$NODE_X" --strip-components 1 "node-v$NODE_VERSION-darwin-$ARCH/bin/node" "node-v$NODE_VERSION-darwin-$ARCH/LICENSE"
    cp "$NODE_X/bin/node" "$STAGE/$NODE_ENTRY"
    LIPO_ARCH=$([ "$ARCH" = x64 ] && echo x86_64 || echo arm64)
    [ "$(lipo -archs "$STAGE/$NODE_ENTRY")" = "$LIPO_ARCH" ] || { echo "node binary is not $LIPO_ARCH" >&2; exit 1; }
    codesign --verify --strict "$STAGE/$NODE_ENTRY" || { echo "node binary signature invalid" >&2; exit 1; }
    echo "  lipo $LIPO_ARCH, codesign --verify --strict ok"
  fi
  cp "$NODE_X/LICENSE" "$STAGE/node/LICENSE"

  # ── server ────────────────────────────────────────────────────────────────
  # What the server consists of, and nothing of its tests, build scripts or dev dependencies.
  # start.js reads ../brand.json, and serves ../web/dist by default.
  cp "$HERE"/*.js "$HERE/package.json" "$STAGE/server/"
  for d in base notes; do cp -R "$HERE/$d" "$STAGE/server/$d"; done
  cp "$ROOT/brand.json" "$STAGE/brand.json"
  # The repository's licence travels with the package; node/LICENSE (above) covers Node and what it bundles.
  cp "$ROOT/LICENSE" "$STAGE/LICENSE"
  cp "$ROOT/NOTICE" "$STAGE/NOTICE"

  # ── web ───────────────────────────────────────────────────────────────────
  if [ -n "$WEB_DIST" ]; then
    mkdir -p "$STAGE/web" && cp -R "$WEB_DIST" "$STAGE/web/dist"
    # The build stops here if the package's web still needs anything from outside.
    node "$HERE/scripts/check-package-web.mjs" "$STAGE/web/dist"
    echo "  web/dist $(mb "$STAGE/web/dist")"
  else
    echo "  no web/dist: the server serves its placeholder page"
  fi

  if [ "$PLATFORM" = windows ]; then
    # Creating a symlink on Windows needs a privilege most users lack.
    LINKS=$(find "$STAGE" -type l | head -5)
    [ -z "$LINKS" ] || { echo "symlinks in the Windows package:" >&2; echo "$LINKS" >&2; exit 1; }
  fi

  # ── manifest + archive ────────────────────────────────────────────────────
  # The fields `package.rs` reads: name (<slug>-standalone), version, platform, arch, runContract,
  # appVersionRange, entry; the rest is for people.
  node -e '
    const [file, name, version, platform, arch, contract, appRange, nodeV, commit, dirty, nodeEntry, web] = process.argv.slice(1);
    const m = {
      name, version, platform, arch,
      runContract: Number(contract), appVersionRange: appRange,
      entry: { node: nodeEntry, script: "server/start.js" },
      node: nodeV, web: web === "1",
      source: { commit, dirty: dirty === "true" }, builtAt: new Date().toISOString(),
    };
    require("fs").writeFileSync(file, JSON.stringify(m, null, 2) + "\n");
  ' "$STAGE/manifest.json" "$SLUG-standalone" "$VERSION" "$PLATFORM" "$ARCH" "$RUN_CONTRACT" "$APP_RANGE" "$NODE_VERSION" "$GIT_COMMIT" "$GIT_DIRTY" "$NODE_ENTRY" "$([ -n "$WEB_DIST" ] && echo 1 || echo 0)"

  say "$PLATFORM-$ARCH: archive"
  for p in node server web; do [ ! -d "$STAGE/$p" ] || printf '  %-8s %s\n' "$p/" "$(mb "$STAGE/$p")"; done
  printf '  %-8s %s\n' "total" "$(mb "$STAGE")"
  ARCHIVE="$OUT/$NAME.tar.xz"
  # No macOS metadata or xattrs (quarantine, provenance) in the archive; owner normalised.
  COPYFILE_DISABLE=1 tar -C "$STAGE" --no-mac-metadata --no-xattrs --uid 0 --gid 0 --uname root --gname root -cf - . \
    | xz -9e -T0 > "$ARCHIVE"
  SHA=$(shasum -a 256 "$ARCHIVE" | awk '{print $1}')
  SIZE=$(stat -f %z "$ARCHIVE")
  UNPACKED=$(du -sk "$STAGE" | awk '{print $1 * 1024}')

  SIGNATURE=""
  # Left over from an earlier build it would read as a signature of this archive.
  rm -f "$ARCHIVE.sig"
  if [ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ]; then
    TAURI_CLI="$ROOT/node_modules/@tauri-apps/cli/tauri.js"
    [ -f "$TAURI_CLI" ] || { echo "no Tauri CLI at $TAURI_CLI; run yarn install at the repository root" >&2; exit 1; }
    TAURI_SIGNING_PRIVATE_KEY_PASSWORD="${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-}" node "$TAURI_CLI" signer sign "$ARCHIVE"
    [ -s "$ARCHIVE.sig" ] || { echo "signing produced no $ARCHIVE.sig" >&2; exit 1; }
    SIGNATURE=$(cat "$ARCHIVE.sig")
    rm -f "$ARCHIVE.sig"
    echo "  signed"
  else
    echo "  not signed (TAURI_SIGNING_PRIVATE_KEY is not set): the app will not install this from a release"
  fi
  # Two copies: the versioned name beside the archive, and the fixed name the app asks a release for.
  node -e '
    const [file, stable, stageManifest, archive, sha, size, unpacked, signature] = process.argv.slice(1);
    const fs = require("fs");
    const m = JSON.parse(fs.readFileSync(stageManifest, "utf8"));
    Object.assign(m, { archive: { file: require("path").basename(archive), format: "tar.xz", sha256: sha, size: Number(size), unpackedSize: Number(unpacked) }, signature: signature || null });
    for (const f of [file, stable]) fs.writeFileSync(f, JSON.stringify(m, null, 2) + "\n");
  ' "$OUT/$NAME.json" "$OUT/standalone-$PLATFORM-$ARCH.json" "$STAGE/manifest.json" "$ARCHIVE" "$SHA" "$SIZE" "$UNPACKED" "$SIGNATURE"
  printf '  %s  %s MB  sha256 %s\n' "$(basename "$ARCHIVE")" "$(awk -v s="$SIZE" 'BEGIN{printf "%.1f", s/1048576}')" "$SHA"
done

say "done: $OUT"
