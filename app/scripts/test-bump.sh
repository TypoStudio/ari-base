#!/usr/bin/env bash
# Tests for scripts/bump-version.sh.
#
# A shell test rather than a `cargo test`, because what is under test is a shell script that rewrites
# three files — running it from Rust would only test that Rust can call `bash`. It works on a throwaway
# copy of the three files, so the real tree is never touched, and it is the only way to exercise the
# failure paths (a mismatched tree, a bad version string) without leaving the repo in that state.
#
#   bash desktop/scripts/test-bump.sh
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT="$HERE/bump-version.sh"

PASS=0
FAIL=0

ok() { PASS=$((PASS + 1)); echo "  ok   — $1"; }
no() { FAIL=$((FAIL + 1)); echo "  FAIL — $1"; }
check() { if [ "$2" = "$3" ]; then ok "$1"; else no "$1 (expected '$3', got '$2')"; fi; }

# A throwaway relay tree holding only the three files the script reads, in the shapes it expects.
# The decoy lines matter: `Cargo.toml` has a dependency version above nothing and below `[package]`,
# and both JSON files carry another `"version":` at a different indent, which is exactly what the
# anchored patterns exist to survive.
make_tree() {
  local dir pkg cargo conf
  dir="$(mktemp -d)"
  mkdir -p "$dir/scripts" "$dir/src-tauri"
  cp "$SCRIPT" "$dir/scripts/bump-version.sh"
  pkg="${1:-0.1.1}"; cargo="${2:-$pkg}"; conf="${3:-$pkg}"
  cat > "$dir/package.json" <<EOF
{
  "name": "issue-tracker-desktop",
  "version": "$pkg",
  "dependencies": {
      "version": "not-this-one"
  }
}
EOF
  cat > "$dir/src-tauri/Cargo.toml" <<EOF
[package]
name = "issue-tracker-desktop"
version = "$cargo"
edition = "2021"

[dependencies]
tauri = { version = "2" }
EOF
  cat > "$dir/src-tauri/tauri.conf.json" <<EOF
{
  "productName": "Issue Tracker Desktop",
  "version": "$conf",
  "bundle": {
      "version": "not-this-one"
  }
}
EOF
  echo "$dir"
}

versions_of() {
  local dir="$1"
  sed -n 's/^  "version": "\([^"]*\)",$/\1/p' "$dir/package.json" | head -1
  sed -n 's/^version = "\([^"]*\)"$/\1/p' "$dir/src-tauri/Cargo.toml" | head -1
  sed -n 's/^  "version": "\([^"]*\)",$/\1/p' "$dir/src-tauri/tauri.conf.json" | head -1
}

echo "bump-version.sh"

# ── a plain bump moves all three ────────────────────────────────────────────────────────────────
DIR="$(make_tree 0.1.1)"
bash "$DIR/scripts/bump-version.sh" >/dev/null 2>&1
check "patch +1 moves all three together" "$(versions_of "$DIR" | tr '\n' ' ')" "0.1.2 0.1.2 0.1.2 "
# The decoys must be untouched — that is the whole point of anchoring the patterns.
check "a nested \"version\" in package.json is left alone" \
  "$(grep -c 'not-this-one' "$DIR/package.json")" "1"
check "a dependency version in Cargo.toml is left alone" \
  "$(grep -c 'version = "2"' "$DIR/src-tauri/Cargo.toml")" "1"
check "a nested \"version\" in tauri.conf.json is left alone" \
  "$(grep -c 'not-this-one' "$DIR/src-tauri/tauri.conf.json")" "1"
rm -rf "$DIR"

# ── an explicit version ─────────────────────────────────────────────────────────────────────────
DIR="$(make_tree 0.1.9)"
bash "$DIR/scripts/bump-version.sh" 0.2.0 >/dev/null 2>&1
check "an explicit version is taken verbatim" "$(versions_of "$DIR" | tr '\n' ' ')" "0.2.0 0.2.0 0.2.0 "
rm -rf "$DIR"

# ── the patch part carries past 9 ───────────────────────────────────────────────────────────────
DIR="$(make_tree 0.1.9)"
bash "$DIR/scripts/bump-version.sh" >/dev/null 2>&1
check "patch 9 becomes 10, not 0.2.0" "$(versions_of "$DIR" | head -1)" "0.1.10"
rm -rf "$DIR"

# ── --check ─────────────────────────────────────────────────────────────────────────────────────
DIR="$(make_tree 0.1.1)"
bash "$DIR/scripts/bump-version.sh" --check >/dev/null 2>&1
check "--check passes when the three agree" "$?" "0"
check "--check writes nothing" "$(versions_of "$DIR" | tr '\n' ' ')" "0.1.1 0.1.1 0.1.1 "
rm -rf "$DIR"

DIR="$(make_tree 0.1.1 0.1.1 0.1.0)"
bash "$DIR/scripts/bump-version.sh" --check >/dev/null 2>&1
check "--check fails when tauri.conf.json lags behind" "$?" "1"
rm -rf "$DIR"

DIR="$(make_tree 0.1.1 0.1.0 0.1.1)"
bash "$DIR/scripts/bump-version.sh" --check >/dev/null 2>&1
check "--check fails when the crate version lags behind" "$?" "1"
rm -rf "$DIR"

# ── refusals ────────────────────────────────────────────────────────────────────────────────────
# A mismatched tree must not be bumped: picking one of three numbers and dropping the others is how
# the disagreement this script exists to prevent gets baked in.
DIR="$(make_tree 0.1.1 0.1.0 0.1.1)"
bash "$DIR/scripts/bump-version.sh" >/dev/null 2>&1
check "a bump on a mismatched tree refuses" "$?" "1"
check "and changes nothing" "$(versions_of "$DIR" | tr '\n' ' ')" "0.1.1 0.1.0 0.1.1 "
rm -rf "$DIR"

DIR="$(make_tree 0.1.1)"
bash "$DIR/scripts/bump-version.sh" 1.2 >/dev/null 2>&1
check "a version that is not x.y.z refuses" "$?" "1"
check "and changes nothing" "$(versions_of "$DIR" | tr '\n' ' ')" "0.1.1 0.1.1 0.1.1 "
bash "$DIR/scripts/bump-version.sh" 0.1.1 >/dev/null 2>&1
check "setting the version it is already at refuses" "$?" "1"
bash "$DIR/scripts/bump-version.sh" 0.1.2 0.1.3 >/dev/null 2>&1
check "two arguments refuse" "$?" "1"
rm -rf "$DIR"

# ── the real tree is consistent right now ───────────────────────────────────────────────────────
# The one assertion that looks at the repo. It is read-only (`--check`), and it is what would have
# caught a release where only two of the three files were bumped.
bash "$SCRIPT" --check >/dev/null 2>&1
check "the checked-in relay tree has all three versions in agreement" "$?" "0"

echo
echo "$PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
