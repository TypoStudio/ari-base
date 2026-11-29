#!/usr/bin/env bash
# The base does not know the sample. The sample (every `notes/` folder) calls the base; nothing
# under a `base/` folder, in the shared packages, or in the base's capability files names the
# sample — not by import, identifier, window or page name, command, tool, table, text or comment.
# A fork replaces `notes/` and edits the composition points, and leaves the base as it is:
#   app/src-tauri/src/lib.rs (APP_FEATURE, the command list), build.rs (the feature's command file),
#   capabilities/<feature>.json, src/acl_tests.rs, the feature's page and entry module beside it
#   (app/src/<feature>/<page>.html, main.tsx), app/gallery/main.tsx, server/start.js,
#   web/src/main.tsx. The feature's name (window, page, capability file) is brand.json `appFeature`.
#
#   yarn check:base        # exits 1 and lists every line that names the sample
#
# A word that only looks like the sample's name ("note that …") is reworded. A name fixed by a file
# format the base does not own is listed, with its reason, in scripts/base-apart-accepted.tsv.
#
# A fork may replace the server/ or web/ slot with its own: a slot without its base folder
# (server/base, web/src/base) is the product's own, and its two folders here are skipped.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

BASE=(
  app/src/base
  app/test/base
  app/src-tauri/src/base
  packages/agent-client/src
  packages/agent-ui/src
)
OWN=()
if [ -d server/base ]; then BASE+=(server/base server/test/base); else OWN+=(server/); fi
if [ -d web/src/base ]; then BASE+=(web/src/base web/test/base); else OWN+=(web/); fi
for d in "${BASE[@]}"; do [ -d "$d" ] || { echo "check-base-apart: no such folder: $d" >&2; exit 2; }; done
# The base's capability files: every one but the app feature's own (brand.json `appFeature`).
FEATURE="$(node scripts/modules.mjs --app-feature)" || exit 2
while IFS= read -r f; do BASE+=("$f"); done < <(find app/src-tauri/capabilities app/src-tauri/modules -name '*.json' ! -name "$FEATURE.json" | sort)

# The sample's name in any form — note, notes, Notes…, openNotes, NOTES_…, memo, 메모 — but not a
# longer word that only contains it (NotebookEdit, denoted, useMemo, InMemory).
NAME='(^|[^a-z])notes?([^a-z]|$)|Notes?([^a-z]|$)|(^|[^A-Z])NOTES?([^A-Za-z]|$)'
# Lower-case "memo" only as prose ("the memo window"): React's own `memo(` is not the sample.
NAME="$NAME"'|(^|[^A-Za-z])Memos?([^a-z]|$)|(^|[^A-Za-z])memos?( [a-z]|[.’])|(^|[^A-Z])MEMOS?([^A-Za-z]|$)|메모'
# The system grep where there is one: a grep replacement on PATH may read the pattern another way.
GREP=grep; [ -x /usr/bin/grep ] && GREP=/usr/bin/grep
HITS="$("$GREP" -rnIE "$NAME" "${BASE[@]}" || true)"
ACCEPTED="$ROOT/scripts/base-apart-accepted.tsv"
while IFS=$'\t' read -r file text why; do
  case "$file" in ''|'#'*) continue ;; esac
  [ -n "$text" ] && [ -n "$why" ] || { echo "check-base-apart: malformed line in $ACCEPTED: $file" >&2; exit 2; }
  KEPT="$(printf '%s\n' "$HITS" | "$GREP" -vF -- "$text" || true)"
  [ "$KEPT" != "$HITS" ] || { echo "check-base-apart: nothing matches the accepted entry for $file — remove it from $ACCEPTED" >&2; exit 2; }
  HITS="$(printf '%s\n' "$HITS" | awk -v f="$file:" -v t="$text" 'index($0, f) == 1 && index($0, t) { next } { print }')"
done < "$ACCEPTED"
if [ -n "$HITS" ]; then
  echo "$HITS"
  echo
  echo "check-base-apart: $(printf '%s\n' "$HITS" | wc -l | tr -d ' ') line(s) under the base name the sample (above)." >&2
  echo "The sample calls the base, never the reverse: hand it in at a composition point instead." >&2
  exit 1
fi
SKIPPED=""
case ${#OWN[@]} in
  1) SKIPPED=" (${OWN[0]} is this product's own: skipped)" ;;
  2) SKIPPED=" (${OWN[0]} and ${OWN[1]} are this product's own: skipped)" ;;
esac
echo "check-base-apart: the base does not name the sample (${#BASE[@]} folders and files)$SKIPPED"
