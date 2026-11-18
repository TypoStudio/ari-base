#!/bin/sh
# Cargo runner: sign the freshly built dev binary, then run it.
#
# Why this exists: macOS decides whether a program may read a keychain item without asking by the
# item's *partition list*, and the partition a program belongs to comes from its signature:
#
#     signed by an Apple-issued team certificate  ->  teamid:<TEAM>    same on every rebuild
#     ad-hoc, or any self-signed certificate      ->  cdhash:<hash>    new on every rebuild
#
# A `cargo build` binary is ad-hoc signed, so every rebuild is a new program to the keychain and the
# app's three secrets (storage key, install id, device identity) are asked for again. The first fix
# here signed with a self-signed certificate; that made the *designated requirement* stable but not
# the partition, which is the part that counts, and the prompts came back after the next rebuild.
# A team certificate is what makes it stop.
#
# Identity, in order:
#   1. RELAY_DEV_SIGN_IDENTITY, if set
#   2. the first valid "Apple Development" identity in the keychain (free: Xcode > Settings >
#      Accounts > Manage Certificates)
#   3. "Relay Dev Signing" from desktop/scripts/dev-signing-setup.sh — keeps the signature stable but,
#      per the table above, still prompts after rebuilds
#
# Wired up by `desktop/src-tauri/.cargo/config.toml`. Cargo calls this with the executable path and
# its arguments; `tauri dev` goes through `cargo run`, which is why a runner reaches it at all.
#
# It never fails the run. With no usable identity — a fresh checkout, another machine, CI — signing
# is skipped and the binary runs as built.
set -eu

BIN="$1"
shift

# The bundle identifier from `brand.json` at the repo root. `sed` rather than `jq`, which a fresh
# machine may lack; the file is flat. Unreadable or absent, signing is skipped (`sign` below).
BRAND_ID=$(sed -n 's/^[[:space:]]*"identifier"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
  "$(dirname "$0")/../../../brand.json" 2>/dev/null || true)
BUNDLE_ID="${RELAY_DEV_SIGN_IDENTIFIER:-$BRAND_ID}"
FALLBACK_IDENTITY="Relay Dev Signing"
FALLBACK_KEYCHAIN="${RELAY_DEV_SIGN_KEYCHAIN:-$HOME/Library/Keychains/relay-dev-signing.keychain-db}"
FALLBACK_PW_FILE="${RELAY_DEV_SIGN_PW_FILE:-$HOME/.config/relay-dev-signing.pw}"

# Test binaries live under `deps/` and use an in-memory secret store, so they never meet the
# keychain. Signing them would add time to every `cargo test`.
case "$BIN" in
  */deps/*) exec "$BIN" "$@" ;;
esac

# Prints "<sha1> <team-or-empty>" for the identity to use, or nothing.
pick_identity() {
  if [ -n "${RELAY_DEV_SIGN_IDENTITY:-}" ]; then
    echo "$RELAY_DEV_SIGN_IDENTITY"
    return
  fi
  # `-v` lists valid identities only, so an expired certificate is never picked.
  security find-identity -v -p codesigning 2>/dev/null \
    | awk '/"Apple Development: /{ print $2; exit }'
}

sign() {
  [ "$(uname -s)" = "Darwin" ] || return 1
  [ -n "$BUNDLE_ID" ] || return 1

  IDENTITY=$(pick_identity)
  if [ -n "$IDENTITY" ]; then
    # Read the team the identity would stamp, so an already-signed binary is left alone.
    WANT_TEAM=$(security find-certificate -a -Z -p 2>/dev/null \
      | awk -v h="$IDENTITY" 'BEGIN{IGNORECASE=1} /^SHA-1 hash:/{keep=(toupper($3)==toupper(h))} keep' \
      | openssl x509 -noout -subject 2>/dev/null | sed -n 's/.*OU *= *\([A-Z0-9]*\).*/\1/p')
    HAVE_TEAM=$(codesign -dv "$BIN" 2>&1 | sed -n 's/^TeamIdentifier=//p')
    if [ -n "$WANT_TEAM" ] && [ "$HAVE_TEAM" = "$WANT_TEAM" ]; then
      return 0
    fi
    # `--timestamp=none`: a development signature needs no timestamp, and asking Apple's server for
    # one would put a network round trip in front of every launch.
    codesign --force --timestamp=none --sign "$IDENTITY" --identifier "$BUNDLE_ID" "$BIN" >/dev/null 2>&1
    return
  fi

  # Fallback: the self-signed identity. Stable signature, but see the table above.
  [ -f "$FALLBACK_KEYCHAIN" ] || return 1
  if codesign -d -r- "$BIN" 2>/dev/null | grep -q "identifier \"$BUNDLE_ID\" and certificate leaf"; then
    return 0
  fi
  # A locked keychain would put up a password box, which is the thing being removed here.
  if [ -f "$FALLBACK_PW_FILE" ]; then
    security unlock-keychain -p "$(cat "$FALLBACK_PW_FILE")" "$FALLBACK_KEYCHAIN" 2>/dev/null || return 1
  fi
  codesign --force --sign "$FALLBACK_IDENTITY" --identifier "$BUNDLE_ID" "$BIN" >/dev/null 2>&1
  echo "[relay] Apple Development 인증서가 없어 자체 서명으로 대체합니다 — Rust 를 다시 빌드하면 키체인이 또 묻습니다." >&2
  echo "[relay] Xcode > Settings > Accounts > Manage Certificates 에서 Apple Development 인증서를 받으면 멈춥니다." >&2
}

if ! sign; then
  echo "[relay] dev 서명을 건너뜁니다 — 키체인 확인 창이 빌드마다 다시 뜹니다." >&2
fi

exec "$BIN" "$@"
