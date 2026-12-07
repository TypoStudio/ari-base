#!/usr/bin/env bash
# Tests for scripts/merge-upstream.sh.
#
# Every case builds an "upstream" repository and a "fork" cloned from it in a throwaway directory:
# the fork replaces server/ and web/ with its own files, deletes one upstream file outright and lists
# all three in fork-owned.txt; upstream then edits and adds files in those places and elsewhere. The
# script runs in the fork. Git runs without the user's global or system config, so nothing here
# depends on it, and the real tree is never touched.
#
#   bash scripts/test-merge-upstream.sh
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT="$HERE/merge-upstream.sh"
TMP="$(mktemp -d)"
trap '/bin/rm -rf "$TMP"' EXIT
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
# Git's messages are matched below: in English, whatever the user's locale.
export LC_ALL=C LANG=C

PASS=0
FAIL=0

ok() { PASS=$((PASS + 1)); echo "  ok   — $1"; }
no() { FAIL=$((FAIL + 1)); echo "  FAIL — $1"; }
check() { if [ "$2" = "$3" ]; then ok "$1"; else no "$1 (expected '$3', got '$2')"; fi; }
contains() { case "$2" in *"$3"*) ok "$1" ;; *) no "$1 (no '$3' in: $2)" ;; esac; }

g() { git -C "$1" "${@:2}"; }
local_config() {
  g "$1" config user.name "Test"
  g "$1" config user.email "test@example.invalid"
  g "$1" config commit.gpgsign false
}
put() { mkdir -p "$(dirname "$1")"; printf '%s\n' "$2" > "$1"; }

# <dir>/up and <dir>/fork, with upstream's later commit fetched into the fork as upstream/main.
#   $2 = with-list | no-list   whether the fork has fork-owned.txt
#   $3 = clash | no-clash      whether the fork also edits the line upstream edits in both.txt
make_repos() {
  local dir="$1" list="$2" clash="$3" up fork
  up="$dir/up"; fork="$dir/fork"
  mkdir -p "$up"
  git init -q -b main "$up"; local_config "$up"
  mkdir -p "$up/scripts"; cp "$SCRIPT" "$up/scripts/"
  put "$up/shared.txt" "shared v1"
  put "$up/both.txt" "both v1"
  put "$up/docs/old.md" "old v1"
  put "$up/server/base/a.js" "a v1"
  put "$up/server/start.js" "start v1"
  put "$up/web/src/base/b.ts" "b v1"
  g "$up" add -A; g "$up" commit -qm "upstream: first"

  git clone -q "$up" "$fork"; local_config "$fork"
  g "$fork" remote rename origin upstream
  g "$fork" rm -rq server web docs/old.md
  put "$fork/server/index.cjs" "the fork's server"
  put "$fork/web/app.vue" "the fork's web"
  [ "$clash" = no-clash ] || put "$fork/both.txt" "both fork"
  [ "$list" = no-list ] || printf '# the fork'"'"'s own\n\nserver/\nweb\ndocs/old.md\n' > "$fork/fork-owned.txt"
  g "$fork" add -A; g "$fork" commit -qm "fork: own server and web"

  put "$up/server/base/a.js" "a v2"
  put "$up/server/base/new.js" "new in upstream"
  put "$up/web/src/base/c.ts" "c in upstream"
  put "$up/docs/old.md" "old v2"
  put "$up/shared.txt" "shared v2"
  put "$up/both.txt" "both upstream"
  g "$up" add -A; g "$up" commit -qm "upstream: second"
  g "$fork" fetch -q upstream
}

run() { OUT="$(bash "$1/scripts/merge-upstream.sh" "${@:2}" 2>&1)"; RC=$?; }
tracked() { g "$1" ls-files -- "$2"; }

echo "fork-owned.txt, and a clash in an unlisted file"
D="$TMP/clash"; make_repos "$D" with-list clash; F="$D/fork"
HEAD_BEFORE="$(g "$F" rev-parse HEAD)"
run "$F"
check "exit 1: a conflict is left" "$RC" "1"
check "nothing committed" "$(g "$F" rev-parse HEAD)" "$HEAD_BEFORE"
check "the merge is in progress" "$(g "$F" rev-parse -q --verify MERGE_HEAD >/dev/null && echo yes)" "yes"
check "an upstream edit under a replaced folder is dropped" "$([ -e "$F/server/base/a.js" ] || echo gone)$(tracked "$F" server/base)" "gone"
check "an upstream addition under a replaced folder is dropped" "$([ -e "$F/server/base/new.js" ] || echo gone)" "gone"
check "no folder is left behind for it (server/base would read as the sample)" "$([ -e "$F/server/base" ] || echo gone)" "gone"
check "an upstream addition under the other replaced folder is dropped" "$([ -e "$F/web/src" ] || echo gone)$(tracked "$F" web/src)" "gone"
check "the fork's own server/ is as HEAD had it" "$(tracked "$F" server) $(cat "$F/server/index.cjs")" "server/index.cjs the fork's server"
check "the fork's own web/ is as HEAD had it" "$(tracked "$F" web)" "web/app.vue"
check "an upstream edit to a listed file the fork deleted is dropped" "$([ -e "$F/docs/old.md" ] || echo gone)$(tracked "$F" docs)" "gone"
check "an unlisted file only upstream edited is merged in" "$(cat "$F/shared.txt") $(g "$F" diff --cached --name-only -- shared.txt)" "shared v2 shared.txt"
check "the clash in an unlisted file is listed as conflicted" "$(g "$F" diff --name-only --diff-filter=U)" "both.txt"
contains "the report names the conflicted file" "$OUT" "  both.txt"
contains "the report says how to back out" "$OUT" "git merge --abort"
run "$F"
check "refused mid-merge (exit 2)" "$RC" "2"
contains "says a merge is in progress" "$OUT" "a merge is already in progress"

echo "fork-owned.txt, no clash"
D="$TMP/clean"; make_repos "$D" with-list no-clash; F="$D/fork"
run "$F"
check "exit 0: nothing left conflicted" "$RC" "0"
check "staged: only upstream's edits outside the fork's paths" "$(g "$F" diff --cached --name-only | tr '\n' ' ')" "both.txt shared.txt "
check "still not committed" "$(g "$F" rev-parse -q --verify MERGE_HEAD >/dev/null && echo merging)" "merging"
g "$F" commit -qm "merge upstream"
run "$F"
check "after the commit: already up to date (exit 0)" "$RC" "0"
contains "says so" "$OUT" "already up to date"

echo "no fork-owned.txt: a plain merge"
D="$TMP/plain"; make_repos "$D" no-list no-clash; F="$D/fork"
run "$F"
check "exit 1: upstream's edit to a deleted file conflicts" "$RC" "1"
check "modify/delete conflicts are left as git makes them" "$(g "$F" diff --name-only --diff-filter=U | tr '\n' ' ')" "docs/old.md server/base/a.js "
check "upstream's new file lands in the fork's folder" "$(cat "$F/server/base/new.js")" "new in upstream"

echo "first merge into a product's own repository (no common history)"
# Upstream as above; the product never cloned it. It has its own server/ — start.js also exists
# upstream, with other content (add/add) — lists server in fork-owned.txt, and has committed a copy
# of the script, as a product must before its first merge (an untracked copy would block the merge).
D="$TMP/product"; make_repos "$D" with-list no-clash; P="$D/product"
mkdir -p "$P"
git init -q -b main "$P"; local_config "$P"
put "$P/server/start.js" "the product's start"
put "$P/server/lib/api.cjs" "the product's api"
put "$P/product.txt" "the product's own file"
printf 'server\n' > "$P/fork-owned.txt"
mkdir -p "$P/scripts"; git -C "$D/up" show HEAD:scripts/merge-upstream.sh > "$P/scripts/merge-upstream.sh"
g "$P" add -A; g "$P" commit -qm "product: its own history"
g "$P" remote add upstream "$D/up"; g "$P" fetch -q upstream
SERVER_BEFORE="$(cd "$P" && find server -type f | sort | xargs shasum)"
HEAD_BEFORE="$(g "$P" rev-parse HEAD)"
run "$P"
check "without the flag: refused (exit 2)" "$RC" "2"
contains "says why" "$OUT" "--allow-unrelated-histories"
check "and nothing changed" "$(g "$P" rev-parse HEAD) $(g "$P" status --porcelain) $(g "$P" rev-parse -q --verify MERGE_HEAD || echo none)" "$HEAD_BEFORE  none"
run "$P" --allow-unrelated-histories upstream/main
check "with the flag: exit 0, nothing left conflicted" "$RC" "0"
contains "the merge itself hit add/add on the shared name" "$OUT" "CONFLICT (add/add): Merge conflict in server/start.js"
check "no conflict left at all" "$(g "$P" diff --name-only --diff-filter=U)" ""
check "no server/base is left behind" "$([ -e "$P/server/base" ] || echo gone)" "gone"
check "the product's server/ is byte for byte what it had" "$(cd "$P" && find server -type f | sort | xargs shasum)" "$SERVER_BEFORE"
check "and its index entries are HEAD's" "$(g "$P" diff --cached --name-only -- server)" ""
check "upstream's other folders are staged" "$(g "$P" diff --cached --name-only --diff-filter=A | tr '\n' ' ')" "both.txt docs/old.md shared.txt web/src/base/b.ts web/src/base/c.ts "
run "$P" --allow-unrelated-histories --other
check "any other flag is a usage error (exit 2)" "$RC" "2"
run "$P" --no-ff
check "a flag other than --allow-unrelated-histories is a usage error (exit 2)" "$RC" "2"

echo "a fork that keeps upstream's build settings file as its own"
D="$TMP/build"; make_repos "$D" with-list no-clash; F="$D/fork"; U="$D/up"
put "$F/app/src-tauri/Cargo.toml" "the fork's manifest"
printf 'app/src-tauri/\n' >> "$F/fork-owned.txt"
g "$F" add -A; g "$F" commit -qm "fork: its own manifest"
put "$U/app/src-tauri/Cargo.toml" "upstream's manifest, new build settings"
g "$U" add -A; g "$U" commit -qm "upstream: build settings"
g "$F" fetch -q upstream
run "$F"
contains "warns that upstream's build settings did not come in" "$OUT" "app/src-tauri/Cargo.toml is the fork's own (app/src-tauri)"
contains "and says how to see them" "$OUT" "git diff HEAD upstream/main -- app/src-tauri/Cargo.toml"
check "the fork's manifest is kept" "$(cat "$F/app/src-tauri/Cargo.toml")" "the fork's manifest"
g "$F" merge --abort
D="$TMP/build-unlisted"; make_repos "$D" with-list no-clash; F="$D/fork"
run "$F"
check "no warning when the fork owns neither file" "$(printf '%s' "$OUT" | grep -c warning)" "0"

echo "preconditions"
D="$TMP/dirty"; make_repos "$D" with-list no-clash; F="$D/fork"
put "$F/shared.txt" "an edit not committed"
run "$F"
check "a dirty tree is refused (exit 2)" "$RC" "2"
check "and nothing is merged" "$(g "$F" rev-parse -q --verify MERGE_HEAD || echo none)" "none"
g "$F" checkout -q -- shared.txt
for bad in "../outside" "/etc" "server/../web" "."; do
  printf '%s\n' "$bad" > "$F/fork-owned.txt"; g "$F" commit -qam "bad list"
  run "$F"
  check "a listed path '$bad' is refused (exit 2), before merging" "$RC $(g "$F" rev-parse -q --verify MERGE_HEAD || echo none)" "2 none"
done
run "$F" no/such/ref
check "an unknown ref is refused (exit 2)" "$RC" "2"
run "$F" a b
check "two arguments are refused (exit 2)" "$RC" "2"

echo
echo "$PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
