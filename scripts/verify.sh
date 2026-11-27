#!/usr/bin/env bash
# Every check of one build configuration, in one command (dev guide §5.3).
#
#   yarn verify                 # the modules brand.json names (the template: none)
#   yarn verify:all-modules     # every optional module on (ARI_MODULES=all)
#
# The configuration is `node scripts/modules.mjs`: ARI_MODULES when set, else brand.json `modules`.
# Cargo gets the matching `--features`; the "all modules" build uses its own target directory so the
# two configurations do not rebuild each other. Rust compiler warnings fail the run (dev guide §7 rule 1).
# Needs `yarn install` at the root, and `npm ci --ignore-scripts` in server/ when standalone is on.
# The server/ and web/ slots are reached by folder, not by package name: whatever a product puts
# there, server/ answers `npm test` and web/ answers `yarn test`.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
MODULES="$(node scripts/modules.mjs)"
FEATURES="$(node scripts/modules.mjs --features)"
has() { [[ ",$MODULES," == *",$1,"* ]]; }
step() { printf '\n== %s\n' "$*"; }

if [ -n "$MODULES" ]; then
  export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/app/src-tauri/target/modules-${MODULES//,/-}}"
fi
echo "configuration: modules [${MODULES:-none}]${FEATURES:+ ($FEATURES)}"

step "generated tauri.conf.json matches brand.json"
node scripts/gen-tauri-conf.mjs >/dev/null
git diff --exit-code -- app/src-tauri/tauri.conf.json

step "bundled screens: test, type-check, build"
yarn --cwd app test
yarn --cwd app type-check
yarn --cwd app vite:build
node app/scripts/test-boot.mjs

step "packages"
yarn check-fixtures
yarn test:relay
yarn workspace @ari/agent-client type-check
yarn workspace @ari/agent-ui test

if has standalone; then
  step "standalone module: server and web"
  (cd server && npm test)
  yarn --cwd web test
fi

step "scripts and brand"
yarn test:scripts
yarn check:brand
yarn check:base

step "cargo check --all-targets (warnings fail)"
LOG="$(mktemp)"
trap '/bin/rm -f "$LOG"' EXIT
# shellcheck disable=SC2086
(cd app/src-tauri && CARGO_TERM_COLOR=never cargo check --all-targets $FEATURES 2>&1 | tee "$LOG")
if grep -q '^warning' "$LOG"; then
  echo "error: the Rust compiler warned (above)" >&2
  exit 1
fi

step "cargo test"
# shellcheck disable=SC2086
(cd app/src-tauri && cargo test --no-fail-fast $FEATURES)

echo
echo "verify: modules [${MODULES:-none}] — all green"
