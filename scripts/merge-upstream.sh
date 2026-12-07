#!/usr/bin/env bash
# Takes upstream's changes into a fork that has replaced some of upstream's paths with its own (for
# example the whole server/ and web/ slots). A plain `git merge upstream/main` there leaves a
# modify/delete conflict for every upstream edit to a file the fork deleted, and silently lays files
# upstream adds under such a folder into the fork's own folder — a new server/base/… would even make
# the tooling take the slot for the sample again.
#
#   bash scripts/merge-upstream.sh [--allow-unrelated-histories] [<ref>]      # default: upstream/main
#
# --allow-unrelated-histories is for the first merge into a product's own repository, which shares
# no history with upstream; it is passed on to `git merge`.
#
# The fork lists what it owns in fork-owned.txt at the repository root: one path per line, a file or
# a folder, relative to the root; blank lines and lines starting with # are ignored (a # after a path
# is not a comment). Upstream does not
# ship that file; without it this is a plain `git merge --no-commit --no-ff <ref>`. After the merge
# every listed path is put back, in the index and the working tree, to exactly what HEAD had: a path
# in HEAD gets HEAD's files (anything the merge added under it is removed), a path not in HEAD is
# removed. Then what is still conflicted is listed. Nothing is committed: finish with `git commit`, or
# back out with `git merge --abort`.
#
# Exit 0 when nothing is left conflicted, 1 when something is, 2 on a usage or precondition error.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

usage() { echo "usage: bash scripts/merge-upstream.sh [--allow-unrelated-histories] [<ref>]   (default: upstream/main)" >&2; exit 2; }
fail() { echo "merge-upstream: $*" >&2; exit 2; }

UNRELATED=()
if [ "${1:-}" = --allow-unrelated-histories ]; then UNRELATED=(--allow-unrelated-histories); shift; fi
[ $# -le 1 ] || usage
REF="${1:-upstream/main}"
case "$REF" in -*) usage ;; esac

git rev-parse --is-inside-work-tree >/dev/null 2>&1 || fail "not in a git working tree: $ROOT"
! git rev-parse -q --verify MERGE_HEAD >/dev/null || fail "a merge is already in progress: finish it (git commit) or back out (git merge --abort)"
[ -z "$(git status --porcelain --untracked-files=no)" ] || fail "the working tree has changes: commit or stash them first"
git rev-parse -q --verify "$REF^{commit}" >/dev/null || fail "no such commit: $REF (add the remote and fetch: git remote add upstream <url>; git fetch upstream)"
git merge-base "$REF" HEAD >/dev/null || [ ${#UNRELATED[@]} -gt 0 ] \
  || fail "$REF and HEAD share no history: for the first merge into a repository of your own, add --allow-unrelated-histories"

# The fork's own paths, checked before anything is merged.
OWNED=()
LIST="fork-owned.txt"
if [ -f "$LIST" ]; then
  while IFS= read -r line || [ -n "$line" ]; do
    line="${line%$'\r'}"
    line="$(printf '%s' "$line" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')"
    case "$line" in ''|'#'*) continue ;; esac
    path="$line"
    while [ "${path%/}" != "$path" ]; do path="${path%/}"; done
    case "/$path/" in
      //*|*/../*|*/./*) fail "$LIST: not a relative path inside the repository: $line" ;;
    esac
    OWNED+=("$path")
  done < "$LIST"
fi

if git merge-base --is-ancestor "$REF" HEAD; then
  echo "merge-upstream: already up to date with $REF"
  exit 0
fi

git merge --no-commit --no-ff ${UNRELATED[@]+"${UNRELATED[@]}"} "$REF" || true
git rev-parse -q --verify MERGE_HEAD >/dev/null || fail "git merge did not start (above); nothing was changed"

# Literal paths: a listed name is never read as a glob.
export GIT_LITERAL_PATHSPECS=1
for path in ${OWNED[@]+"${OWNED[@]}"}; do
  [ -n "$(git ls-tree -r --name-only HEAD -- "$path")$(git ls-files -- "$path")" ] || { echo "merge-upstream: nothing at a listed path (neither side has it): $path"; continue; }
  # What the merge brought in that HEAD lacks leaves the working tree, with any folder it empties
  # (an empty server/base left behind would still read as the sample's).
  while IFS= read -r -d '' file; do
    ! git cat-file -e "HEAD:$file" 2>/dev/null || continue
    rm -f -- "$file"
    dir="$(dirname -- "$file")"
    while [ "$dir" != . ] && rmdir -- "$dir" 2>/dev/null; do dir="$(dirname -- "$dir")"; done
  done < <(git ls-files -z -- "$path")
  # Then the index: every entry under the path dropped (conflicted ones too), and HEAD's put back.
  git rm -r -q -f --cached --ignore-unmatch -- "$path"
  [ -z "$(git ls-tree -r --name-only HEAD -- "$path")" ] || git checkout HEAD -- "$path"
  echo "merge-upstream: kept the fork's own: $path"
done

# Upstream's build settings live in files a fork may have listed as its own. Kept, they keep the
# fork's old settings: say so, with the command that shows what upstream changed in them.
for file in app/src-tauri/Cargo.toml app/src-tauri/tests/integration.rs; do
  for path in ${OWNED[@]+"${OWNED[@]}"}; do
    case "$file/" in
      "$path"/*)
        if ! git diff --quiet HEAD "$REF" -- "$file" 2>/dev/null; then
          echo "merge-upstream: warning: $file is the fork's own ($path), so upstream's build settings in it did not come in"
          echo "  see what upstream changed: git diff HEAD $REF -- $file"
        fi
        break ;;
    esac
  done
done

CONFLICTED="$(git diff --name-only --diff-filter=U)"
echo
if [ -n "$CONFLICTED" ]; then
  echo "merge-upstream: still conflicted — resolve, then git add each file:"
  printf '%s\n' "$CONFLICTED" | sed 's/^/  /'
  echo "Then finish with: git commit    (or back out with: git merge --abort)"
  exit 1
fi
echo "merge-upstream: merged $REF without conflicts; nothing is committed yet."
echo "Check it (git diff --cached), then: git commit    (or back out with: git merge --abort)"
