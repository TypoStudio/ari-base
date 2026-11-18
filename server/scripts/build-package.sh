#!/usr/bin/env bash
# Builds the Issue Tracker Standalone add-on package on macOS, for macOS or Windows (IST-86-5).
#
#   standalone/server/scripts/build-package.sh [--platform darwin|windows] [--arch arm64|x64|all] [--out DIR] [--work DIR] [--skip-web]
#
#   --platform  default darwin. windows is x64 only: embedded-postgres ships no Windows arm64 binaries,
#               and nothing in the package runs here, it only needs downloads
#   --arch      default all (darwin-arm64 and darwin-x64; x64 only needs downloads, nothing runs)
#   --out       archives + manifests, default /tmp/ist86-5-out
#   --work      download cache and staging, default /tmp/ist86-5-work
#   --skip-web  reuse web/dist as it is (still checked for VITE_API_URL=/api)
#
# Output per arch:
#   <out>/issue-tracker-standalone-<ver>-<platform>-<arch>.tar.xz    the package (flat: node/ api/ web/ server/ manifest.json)
#   <out>/issue-tracker-standalone-<ver>-<platform>-<arch>.json      manifest with the archive's sha256 and size
#   <out>/stage/<platform>-<arch>/                                   the unpacked package (run it with scripts/run-package.mjs)
#
# Package layout and the run contract: standalone/server/README.md.
set -euo pipefail

NODE_VERSION=26.13.0
# Pinned from https://nodejs.org/dist/v26.13.0/SHASUMS256.txt (2026-11-09); also re-checked
# against the live SHASUMS256.txt on every download.
NODE_SHA256_arm64=6f5b3187d9df9fc007e881167905bc7d69ad26450ddc377c83d63256a2495b6e
NODE_SHA256_x64=8bd636bc981a92e1ab930c02340eece2076eb1aaf94d14e421cdeeddc1292298
NODE_SHA256_WIN_x64=dcc60d59a0746999f99064a01c020445d54d84228c691cdbf25b49ac3b59150a

ARCHES=(arm64 x64)
PLATFORM=darwin
OUT=/tmp/ist86-5-out
WORK=/tmp/ist86-5-work
SKIP_WEB=0
while [ $# -gt 0 ]; do
  case "$1" in
    --platform) case "$2" in darwin|windows) PLATFORM=$2 ;; *) echo "bad --platform $2" >&2; exit 2 ;; esac; shift 2 ;;
    --arch) case "$2" in all) ARCHES=(arm64 x64) ;; arm64|x64) ARCHES=("$2") ;; *) echo "bad --arch $2" >&2; exit 2 ;; esac; shift 2 ;;
    --out) OUT=$2; shift 2 ;;
    --work) WORK=$2; shift 2 ;;
    --skip-web) SKIP_WEB=1; shift ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done

[ "$PLATFORM" = darwin ] || ARCHES=(x64)

HERE=$(cd "$(dirname "$0")/.." && pwd)        # standalone/server
ROOT=$(cd "$HERE/../.." && pwd)               # repository root
VERSION=$(node -p "require('$HERE/package.json').version")
RUN_CONTRACT=$(node -p "require('$HERE/package.json').standalone.runContract")
APP_RANGE=$(node -p "require('$HERE/package.json').standalone.appVersionRange")
EP_VERSION=$(node -p "require('$HERE/package.json').dependencies['embedded-postgres']")
[ "$(node -p "require('$HERE/package.json').standalone.nodeVersion")" = "$NODE_VERSION" ] \
  || { echo "package.json standalone.nodeVersion differs from NODE_VERSION in this script" >&2; exit 1; }

# What changed, for the app to show. Before anything slow: no entry for this version is a stop.
NOTES=$(node "$HERE/scripts/changelog-notes.mjs" "$HERE/CHANGELOG.md" "$VERSION")

say() { printf '\n== %s\n' "$*"; }
mb() { du -sk "$1" | awk '{printf "%.1f MB", $1/1024}'; }

[ "$(uname -s)" = Darwin ] || { echo "macOS only (lipo, codesign)" >&2; exit 1; }
for t in lipo codesign shasum xz unzip curl npm yarn; do command -v "$t" >/dev/null || { echo "missing tool: $t" >&2; exit 1; }; done
FREE_GB=$(df -g /tmp | awk 'NR==2 {print $4}')
[ "$FREE_GB" -ge 15 ] || { echo "only ${FREE_GB}GB free under /tmp; need 15GB" >&2; exit 1; }

mkdir -p "$OUT" "$WORK/cache"

# ── web ─────────────────────────────────────────────────────────────────────
# Same origin as the api, so the bundle must call /api — never an absolute host.
if [ "$SKIP_WEB" = 0 ]; then
  for f in .env .env.local .env.production .env.production.local; do
    [ -e "$ROOT/web/$f" ] && { echo "web/$f exists; its values would be baked into the public package. Build from a clean worktree." >&2; exit 1; }
  done
  say "web: yarn build (VITE_API_URL=/api)"
  (cd "$ROOT/web" && VITE_API_URL=/api yarn build >"$WORK/web-build.log" 2>&1) || { tail -30 "$WORK/web-build.log"; exit 1; }
fi
WELLKNOWN="$ROOT/web/dist/.well-known/issue-tracker-agent.json"
node -e "const j=require('$WELLKNOWN'); if (j.api.baseUrl !== '/api') { console.error('web/dist was not built with VITE_API_URL=/api: ' + j.api.baseUrl); process.exit(1) }"

# ── api (arch independent) ──────────────────────────────────────────────────
say "api: production dependencies"
API_STAGE="$WORK/api-prod"
rm -rf "$API_STAGE" && mkdir -p "$API_STAGE"
cp -R "$ROOT/api/src" "$API_STAGE/src"
cp "$ROOT/api/package.json" "$ROOT/api/package-lock.json" "$API_STAGE/"
(cd "$API_STAGE" && npm ci --omit=dev --ignore-scripts --no-audit --no-fund >/dev/null)
rm -f "$API_STAGE/package-lock.json"
# A native addon would tie the shared api/ to one arch.
NATIVE=$(find "$API_STAGE/node_modules" -name '*.node' | head -5)
[ -z "$NATIVE" ] || { echo "api has native addons, cannot share api/ across arches:" >&2; echo "$NATIVE" >&2; exit 1; }
echo "  api/ $(mb "$API_STAGE")"

# ── fonts (arch independent) ────────────────────────────────────────────────
# web/index.html takes these from CDNs on a normal deployment; the package carries them instead.
say "fonts: pinned npm packages"
FONTS="$WORK/fonts"
if ! cmp -s "$HERE/fonts/package-lock.json" "$FONTS/package-lock.json" || [ ! -d "$FONTS/node_modules" ]; then
  rm -rf "$FONTS" && mkdir -p "$FONTS"
  cp "$HERE/fonts/package.json" "$HERE/fonts/package-lock.json" "$FONTS/"
  (cd "$FONTS" && npm ci --ignore-scripts --no-audit --no-fund >/dev/null)
fi

GIT_COMMIT=$(git -C "$ROOT" rev-parse --short HEAD)
GIT_DIRTY=$([ -z "$(git -C "$ROOT" status --porcelain -- api web/src standalone/server)" ] && echo false || echo true)

for ARCH in "${ARCHES[@]}"; do
  LIPO_ARCH=$([ "$ARCH" = x64 ] && echo x86_64 || echo arm64)
  NAME="issue-tracker-standalone-$VERSION-$PLATFORM-$ARCH"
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
  NODE_X="$WORK/node-$ARCH" && rm -rf "$NODE_X" && mkdir -p "$NODE_X"
  if [ "$PLATFORM" = windows ]; then
    NODE_ENTRY=node/bin/node.exe
    unzip -q -j "$WORK/cache/$TARBALL" "node-v$NODE_VERSION-win-$ARCH/node.exe" "node-v$NODE_VERSION-win-$ARCH/LICENSE" -d "$NODE_X"
    cp "$NODE_X/node.exe" "$STAGE/$NODE_ENTRY"
  else
    NODE_ENTRY=node/bin/node
    tar -xJf "$WORK/cache/$TARBALL" -C "$NODE_X" --strip-components 1 "node-v$NODE_VERSION-darwin-$ARCH/bin/node" "node-v$NODE_VERSION-darwin-$ARCH/LICENSE"
    cp "$NODE_X/bin/node" "$STAGE/$NODE_ENTRY"
    [ "$(lipo -archs "$STAGE/$NODE_ENTRY")" = "$LIPO_ARCH" ] || { echo "node binary is not $LIPO_ARCH" >&2; exit 1; }
  fi
  cp "$NODE_X/LICENSE" "$STAGE/node/LICENSE"

  # ── api + web ─────────────────────────────────────────────────────────────
  cp -R "$API_STAGE" "$STAGE/api"
  cp -R "$ROOT/web/dist" "$STAGE/web"
  cp "$ROOT/LICENSE" "$STAGE/LICENSE"
  node "$HERE/scripts/bundle-fonts.mjs" "$FONTS/node_modules" "$STAGE/web"
  echo "  web/fonts $(mb "$STAGE/web/fonts")"
  # The build stops here if the package's web still needs anything from outside.
  node "$HERE/scripts/check-package-web.mjs" "$STAGE/web"

  # ── server + Postgres ─────────────────────────────────────────────────────
  say "$PLATFORM-$ARCH: server + embedded-postgres $EP_VERSION"
  cp "$HERE/start.js" "$HERE/local-s3.js" "$HERE/package.json" "$HERE/package-lock.json" "$STAGE/server/"
  # --os/--cpu pick the one platform package even when building x64 on arm64. --ignore-scripts:
  # the platform package's only script rehydrates symlinks from an empty list.
  NPM_OS=$([ "$PLATFORM" = windows ] && echo win32 || echo darwin)
  (cd "$STAGE/server" && npm ci --omit=dev --ignore-scripts --os="$NPM_OS" --cpu="$ARCH" --no-audit --no-fund >/dev/null)
  rm -f "$STAGE/server/package-lock.json"
  PGPKG="$STAGE/server/node_modules/@embedded-postgres/$PLATFORM-$ARCH"
  [ -d "$PGPKG/native/bin" ] || { echo "missing $PGPKG" >&2; exit 1; }
  ls "$STAGE/server/node_modules/@embedded-postgres" | grep -qvx "$PLATFORM-$ARCH" && { echo "other platform packages installed" >&2; exit 1; }
  echo "  postgres native/ before: $(mb "$PGPKG/native")"

  if [ "$PLATFORM" = darwin ]; then
  # The EDB binaries are universal (x86_64 + arm64) and signed per slice by EnterpriseDB with the
  # hardened runtime. Thinning keeps the remaining slice's signature intact; verified below.
  THINNED=0
  while IFS= read -r -d '' f; do
    if lipo -info "$f" 2>/dev/null | grep -q '^Architectures in the fat file'; then
      lipo "$f" -thin "$LIPO_ARCH" -output "$f.thin" && mv "$f.thin" "$f" && THINNED=$((THINNED + 1))
    fi
  done < <(find "$PGPKG/native/bin" "$PGPKG/native/lib" -type f -print0)
  # npm unpacks the dylib aliases (libicudata.dylib = libicudata.68.dylib = libicudata.68.2.dylib …)
  # as separate copies. Keep the longest name, link the rest to it.
  while IFS= read -r -d '' dir; do
    (cd "$dir" && for f in *; do
      [ -f "$f" ] && [ ! -L "$f" ] || continue
      for g in *; do
        if [ "$f" != "$g" ] && [ -f "$g" ] && [ ! -L "$g" ] && [ ${#g} -gt ${#f} ] && cmp -s "$f" "$g"; then
          rm "$f" && ln -s "$g" "$f" && break
        fi
      done
    done)
  done < <(find "$PGPKG/native/lib" -type d -print0)
  DEDUPED=$(find "$PGPKG/native/lib" -type l | wc -l | tr -d ' ')
  echo "  thinned $THINNED Mach-O files to $LIPO_ARCH, $DEDUPED dylib aliases are symlinks; native/ now $(mb "$PGPKG/native")"

  # Every remaining Mach-O must still carry a valid signature for this slice.
  BAD=0
  while IFS= read -r -d '' f; do
    if lipo -archs "$f" >/dev/null 2>&1; then
      codesign --verify --strict "$f" 2>/dev/null || { echo "  signature invalid: $f" >&2; BAD=$((BAD + 1)); }
    fi
  done < <(find "$PGPKG/native" "$STAGE/node/bin" -type f -print0)
  [ "$BAD" = 0 ] || exit 1
  echo "  codesign --verify --strict: all Mach-O files ok"
  fi

  if [ "$PLATFORM" = windows ]; then
    # npm's .bin links and any other symlink: creating one on Windows needs a privilege most users lack.
    find "$STAGE" -type d -name .bin -prune -exec rm -rf {} +
    LINKS=$(find "$STAGE" -type l | head -5)
    [ -z "$LINKS" ] || { echo "symlinks left in the Windows package:" >&2; echo "$LINKS" >&2; exit 1; }

    # Procedural-language modules for Perl, Python and Tcl, whose runtimes are not in the package:
    # they could never load, and nothing here creates those languages.
    for m in plperl bool_plperl hstore_plperl jsonb_plperl plpython3 hstore_plpython3 jsonb_plpython3 ltree_plpython3 pltcl; do
      rm "$PGPKG/native/lib/$m.dll"
    done

    # The build stops here if the package needs anything from Windows beyond the VC++ runtime.
    node "$HERE/scripts/check-windows-imports.mjs" "$STAGE"
  fi

  # ── manifest + archive ────────────────────────────────────────────────────
  PG_VERSION=$(echo "$EP_VERSION" | cut -d. -f1-2)
  node -e '
    const [file, version, platform, arch, contract, appRange, nodeV, pgV, epV, commit, dirty, nodeEntry] = process.argv.slice(1);
    const m = {
      name: "ari-base-standalone", version, platform, arch,
      runContract: Number(contract), appVersionRange: appRange,
      entry: { node: nodeEntry, script: "server/start.js" },
      node: nodeV, postgres: pgV, embeddedPostgres: epV,
      source: { commit, dirty: dirty === "true" }, builtAt: new Date().toISOString(),
    };
    require("fs").writeFileSync(file, JSON.stringify(m, null, 2) + "\n");
  ' "$STAGE/manifest.json" "$VERSION" "$PLATFORM" "$ARCH" "$RUN_CONTRACT" "$APP_RANGE" "$NODE_VERSION" "$PG_VERSION" "$EP_VERSION" "$GIT_COMMIT" "$GIT_DIRTY" "$NODE_ENTRY"

  say "$PLATFORM-$ARCH: archive"
  for p in node api web server; do printf '  %-8s %s\n' "$p/" "$(mb "$STAGE/$p")"; done
  printf '  %-8s %s\n' "total" "$(mb "$STAGE")"
  ARCHIVE="$OUT/$NAME.tar.xz"
  # No macOS metadata or xattrs (quarantine, provenance) in the archive; owner normalised.
  COPYFILE_DISABLE=1 tar -C "$STAGE" --no-mac-metadata --no-xattrs --uid 0 --gid 0 --uname root --gname root -cf - . \
    | xz -9e -T0 > "$ARCHIVE"
  SHA=$(shasum -a 256 "$ARCHIVE" | awk '{print $1}')
  SIZE=$(stat -f %z "$ARCHIVE")
  UNPACKED=$(du -sk "$STAGE" | awk '{print $1 * 1024}')
  # The app refuses a network install without a signature from the updater key (design §4.4). This
  # script never reads a key file itself: the key comes in through the environment, or the package
  # is unsigned (signature: null) and only a debug build can install it from a local path.
  SIGNATURE=""
  if [ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ]; then
    # Left over from an earlier build it would read as a signature of this archive.
    rm -f "$ARCHIVE.sig"
    (cd "$ROOT/standalone" && TAURI_SIGNING_PRIVATE_KEY_PASSWORD="${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-}" npx tauri signer sign "$ARCHIVE")
    [ -s "$ARCHIVE.sig" ] || { echo "signing produced no $ARCHIVE.sig" >&2; exit 1; }
    SIGNATURE=$(cat "$ARCHIVE.sig")
    rm -f "$ARCHIVE.sig"
    echo "  signed"
  else
    echo "  not signed (TAURI_SIGNING_PRIVATE_KEY is not set): the app will not install this from a release"
  fi
  # Two copies: the versioned name beside the archive, and the fixed name the app asks a release for.
  node -e '
    const [file, stable, stageManifest, archive, sha, size, unpacked, signature, notes] = process.argv.slice(1);
    const fs = require("fs");
    const m = JSON.parse(fs.readFileSync(stageManifest, "utf8"));
    Object.assign(m, { archive: { file: require("path").basename(archive), format: "tar.xz", sha256: sha, size: Number(size), unpackedSize: Number(unpacked) }, signature: signature || null, notes: JSON.parse(notes) });
    for (const f of [file, stable]) fs.writeFileSync(f, JSON.stringify(m, null, 2) + "\n");
  ' "$OUT/$NAME.json" "$OUT/standalone-$PLATFORM-$ARCH.json" "$STAGE/manifest.json" "$ARCHIVE" "$SHA" "$SIZE" "$UNPACKED" "$SIGNATURE" "$NOTES"
  printf '  %s  %s MB  sha256 %s\n' "$(basename "$ARCHIVE")" "$(awk -v s="$SIZE" 'BEGIN{printf "%.1f", s/1048576}')" "$SHA"
done

say "done: $OUT"
