#!/bin/sh
# Fallback dev signing identity for machines without an Apple Development certificate.
#
# It does NOT stop the keychain prompts after a rebuild. macOS matches keychain access by partition,
# and a self-signed (or ad-hoc) binary's partition is its cdhash, which changes on every build. Only an
# Apple-issued team certificate gives a stable `teamid:` partition — `src-tauri/scripts/dev-sign-run.sh`
# uses one automatically when it is in the keychain (Xcode > Settings > Accounts > Manage Certificates).
# What this identity still buys is a stable designated requirement.
#
# Original note, kept for context:
#
# The problem it solves: macOS ties a keychain item's "Always Allow" to the *code signature* of the
# program that asked. `tauri dev` produces an ad-hoc signed binary, whose designated requirement is
# `cdhash H"…"` — the hash of the binary itself — so every rebuild is a different program as far as
# the keychain is concerned and the saved permission no longer matches. Signing with a stable
# certificate instead makes the requirement `identifier "…" and certificate leaf H"…"`, which does
# not change when the code does.
#
# What this creates, all on this machine only:
#   - a dedicated keychain (not the login one, so nothing here can touch your real passwords)
#   - a self-signed code-signing certificate inside it
#   - the keychain's password, in a file only you can read
#
# The certificate is a *development* identity. macOS does not trust it, and it is not meant to be:
# it exists to give the dev binary one stable name, not to vouch for it. Release builds are signed
# by the product's own key (`app/README-release.md`) and never come near this.
#
# Idempotent — running it again when everything is in place does nothing. `--reset` throws the
# keychain away and starts over (the app will ask for the keychain three more times, once).
set -eu

IDENTITY="Relay Dev Signing"
KEYCHAIN="$HOME/Library/Keychains/relay-dev-signing.keychain-db"
KEYCHAIN_SHORT="relay-dev-signing.keychain"
PW_FILE="$HOME/.config/relay-dev-signing.pw"

if [ "${1:-}" = "--reset" ]; then
  security delete-keychain "$KEYCHAIN_SHORT" 2>/dev/null || true
  rm -f "$PW_FILE"
  echo "지웠습니다. 인자 없이 다시 실행하세요."
  exit 0
fi

if [ "${1:-}" = "--check" ]; then
  [ -f "$PW_FILE" ] || { echo "미설정: 비밀번호 파일이 없습니다 ($PW_FILE)"; exit 1; }
  [ -f "$KEYCHAIN" ] || { echo "미설정: 키체인이 없습니다 ($KEYCHAIN)"; exit 1; }
  security find-certificate -c "$IDENTITY" "$KEYCHAIN" >/dev/null 2>&1 \
    || { echo "미설정: '$IDENTITY' 인증서가 없습니다"; exit 1; }
  echo "설정됨: $IDENTITY · $KEYCHAIN"
  exit 0
fi

# The password guards a keychain that holds one throwaway dev certificate and nothing else, so it
# is written to disk on purpose: the alternative is being asked for it after every reboot, which is
# the problem this script exists to remove. 0600, and generated rather than fixed so two machines
# never share one.
if [ ! -f "$PW_FILE" ]; then
  mkdir -p "$(dirname "$PW_FILE")"
  LC_ALL=C tr -dc 'A-Za-z0-9' < /dev/urandom | head -c 32 > "$PW_FILE"
  chmod 600 "$PW_FILE"
  echo "· 키체인 비밀번호를 만들었습니다: $PW_FILE"
fi
PW=$(cat "$PW_FILE")

if [ ! -f "$KEYCHAIN" ]; then
  security create-keychain -p "$PW" "$KEYCHAIN_SHORT"
  echo "· 키체인을 만들었습니다: $KEYCHAIN"
fi

# No idle timeout and no lock on sleep, so a day of work needs one unlock at most. The runner
# unlocks it anyway; this just keeps that from happening on every build.
security set-keychain-settings "$KEYCHAIN" 2>/dev/null || true
security unlock-keychain -p "$PW" "$KEYCHAIN"

if security find-certificate -c "$IDENTITY" "$KEYCHAIN" >/dev/null 2>&1; then
  echo "· 인증서가 이미 있습니다: $IDENTITY"
else
  TMP=$(mktemp -d)
  trap 'rm -rf "$TMP"' EXIT

  # `codeSigning` in the extended key usage is what makes codesign accept it; `CA:false` keeps it
  # from being usable to sign anything else.
  openssl req -x509 -newkey rsa:2048 -sha256 -days 3650 -nodes \
    -keyout "$TMP/key.pem" -out "$TMP/cert.pem" \
    -subj "/CN=$IDENTITY" \
    -addext "basicConstraints=critical,CA:false" \
    -addext "keyUsage=critical,digitalSignature" \
    -addext "extendedKeyUsage=critical,codeSigning" 2>/dev/null

  # `security import` cannot read OpenSSL 3's default PKCS#12 encryption, so the old algorithms are
  # named explicitly. Without this the import fails with a bare "MAC verification failure".
  openssl pkcs12 -export -legacy \
    -inkey "$TMP/key.pem" -in "$TMP/cert.pem" -name "$IDENTITY" \
    -keypbe PBE-SHA1-3DES -certpbe PBE-SHA1-3DES -macalg sha1 \
    -out "$TMP/identity.p12" -passout "pass:$PW" 2>/dev/null

  security import "$TMP/identity.p12" -k "$KEYCHAIN" -P "$PW" -T /usr/bin/codesign -A
  # Since Sierra, a key a script imported still prompts the first time a tool uses it unless the
  # partition list says which tools may. This is the line that makes the whole thing silent.
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$PW" "$KEYCHAIN" >/dev/null
  echo "· 인증서를 만들어 넣었습니다: $IDENTITY"
fi

echo
echo "끝났습니다. Apple Development 인증서가 없을 때 'yarn dev' 가 이 인증서로 서명합니다."
echo "주의: 자체 서명으로는 Rust 를 다시 빌드할 때마다 키체인이 또 묻습니다(파티션이 cdhash)."
echo "멈추려면 Xcode > Settings > Accounts > Manage Certificates 에서 Apple Development 인증서를 받으세요."
