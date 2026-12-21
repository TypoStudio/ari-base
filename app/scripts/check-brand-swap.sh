#!/usr/bin/env bash
# The P8 acceptance check (design §11), as far as it goes without a Rust build: build the tree under a
# different brand.json and nothing of this template's identity may be left in it.
#
#   bash app/scripts/check-brand-swap.sh [<path> ...]
#
# Copies the working tree (tracked and unignored files) into a temporary directory, replaces brand.json
# there with a probe product's, regenerates what is generated from it (`scripts/gen-tauri-conf.mjs`),
# and greps the copy for
#   - this template's identifiers: every string value of the real brand.json but the module names,
#     the managed-login runner types and the app feature's name, plus the spellings derived from them (`slug` with `_`,
#     `productName` without spaces), and
#   - the names of the product this code was copied from.
# Every hit is something a fork would ship under someone else's name. With <path> arguments only those
# paths (relative to the repository root) are searched. The real tree is never written to.
# A product with folders of its own (a replaced server/ or web/, say) passes the paths upstream owns,
# e.g. `bash app/scripts/check-brand-swap.sh app packages protocol scripts`: its own folders are its
# own business.
#
# Not searched, because they describe this template rather than build it — a fork rewrites them:
# docs/, the root README.md, README.ko.md and CLAUDE.md, and references elsewhere to a file under docs/. Also
# skipped: brand.json (the probe's), this script, and binary files.
#
# Names that stay on purpose are listed, each with its reason, in `brand-accepted.tsv` beside this
# script: a hit is not counted once the names accepted for its path are taken out of the line and
# nothing else matches. The accepted hits are summarised, not hidden.
#
# Exit 0 when nothing but accepted names is found, 1 when something else is, 2 when the check itself
# could not run.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
SELF="app/scripts/$(basename "${BASH_SOURCE[0]}")"
ACCEPTED="app/scripts/brand-accepted.tsv"

fail() { echo "error: $*" >&2; exit 2; }
for tool in git jq node grep tar; do command -v "$tool" >/dev/null || fail "missing tool: $tool"; done

WORK="$(mktemp -d)"
trap '/bin/rm -rf "$WORK"' EXIT
COPY="$WORK/tree"
mkdir -p "$COPY"

# The working tree as it is, uncommitted changes included; a tracked file deleted on disk is skipped.
git -C "$ROOT" ls-files -z --cached --others --exclude-standard \
  | while IFS= read -r -d '' f; do [ -f "$ROOT/$f" ] && printf '%s\0' "$f"; done \
  | tar -C "$ROOT" --null -T - -cf - | tar -C "$COPY" -xf -

# The patterns come from the real brand.json before the probe replaces it.
# `modules` names this template's optional modules (`scripts/modules.mjs`), the same in every fork,
# `accounts.managedLogin` names runner types such as "claude" (`app/src-tauri/build.rs`), and
# `appFeature` names the feature the tree carries (its folders, window and page), which a fork keeps
# or renames with its feature, and `launch` is one of two words (`scripts/modules.mjs`
# `serverChoices`); none is an identifier.
jq -r 'del(.modules, .accounts.managedLogin, .appFeature, .launch) | .. | strings | select(length > 0)' "$ROOT/brand.json" > "$WORK/patterns"
jq -r '.slug | gsub("-"; "_")' "$ROOT/brand.json" >> "$WORK/patterns"
jq -r '.productName | gsub(" "; "")' "$ROOT/brand.json" >> "$WORK/patterns"
# The source product's names (CLAUDE.md "출발점 코드"): its product name, package and crate names,
# bundle identifier and deep-link scheme.
printf '%s\n' 'issue-tracker' 'issue_tracker' 'Issue Tracker' 'IssueTracker' 'sitk' >> "$WORK/patterns"
# The standalone label is a pair of ordinary words ("My Computer") that a fork may well keep; it is
# not an identifier.
jq -r '.standaloneLabel // {} | .[]' "$ROOT/brand.json" > "$WORK/labels"
grep -vxF -f "$WORK/labels" "$WORK/patterns" | sort -u > "$WORK/patterns.final" || true
[ -s "$WORK/patterns.final" ] || fail "no patterns: is $ROOT/brand.json empty?"

cat > "$COPY/brand.json" <<'JSON'
{
  "productName": "Probe Zeta",
  "slug": "probe-zeta",
  "identifier": "org.example.probe-zeta",
  "keychainService": "probe-zeta",
  "deepLinkScheme": null,
  "tray": false,
  "copyright": "© 2026 Probe Owner",
  "repoUrl": "https://github.com/probe-owner/probe-zeta",
  "tabbingId": "probe-zeta-tab",
  "updateRepo": "probe-owner/probe-zeta-desktop",
  "standaloneRepo": "probe-owner/probe-zeta-standalone",
  "msiUpgradeCode": "6f1d2c7e-0000-4000-8000-000000000001",
  "updaterPubkey": "cHJvYmUtemV0YS1ub3QtYS1rZXk=",
  "standaloneLabel": { "ko": "내 컴퓨터", "en": "My Computer" },
  "accounts": { "managedLogin": [] },
  "modules": []
}
JSON
# The probe builds the tree's own feature.
jq --arg f "$(jq -r '.appFeature' "$ROOT/brand.json")" '.appFeature = $f' "$COPY/brand.json" > "$WORK/probe.json"
mv "$WORK/probe.json" "$COPY/brand.json"
node "$COPY/scripts/gen-tauri-conf.mjs" >/dev/null || fail "scripts/gen-tauri-conf.mjs failed on the probe brand.json"
jq -e '.identifier == "org.example.probe-zeta" and .productName == "Probe Zeta"' \
  "$COPY/app/src-tauri/tauri.conf.json" >/dev/null || fail "the regenerated tauri.conf.json does not carry the probe's identity"

if [ $# -gt 0 ]; then
  for p in "$@"; do [ -e "$COPY/$p" ] || fail "no such path in the tree: $p"; done
  TARGETS=("$@")
else
  TARGETS=(.)
fi

# -I skips binary files; -F fixed strings; -i because "Ari Base" and "ari-base" are the same name.
(cd "$COPY" && grep -rIinF -f "$WORK/patterns.final" \
    --exclude-dir=.git --exclude-dir=node_modules --exclude-dir=target --exclude-dir=dist \
    -- "${TARGETS[@]}" 2>/dev/null || true) \
  | sed 's#^\./##' \
  | grep -vE "^(docs/|README(\.ko)?\.md:|CLAUDE\.md:|brand\.json:|${SELF//./\\.}:|${ACCEPTED//./\\.}:)" > "$WORK/raw" || true
# A reference to one of the template's documents (`docs/public/dev-guide-ari-base.md`) names a file a fork keeps
# under that name, not the product: a line whose only hits are such paths is not counted.
sed -E 's#docs/[A-Za-z0-9_./-]*\.md##g' "$WORK/raw" | grep -niF -f "$WORK/patterns.final" | cut -d: -f1 > "$WORK/keep" || true
awk 'NR == FNR { keep[$1] = 1; next } FNR in keep' "$WORK/keep" "$WORK/raw" > "$WORK/found"

# Split what was found into accepted names (brand-accepted.tsv) and the rest.
[ -f "$ROOT/$ACCEPTED" ] || fail "missing $ACCEPTED"
node - "$ROOT/$ACCEPTED" "$WORK/patterns.final" "$WORK/found" "$WORK/hits" "$WORK/accepted" <<'NODE'
const fs = require('fs')
const [acceptedFile, patternsFile, foundFile, hitsFile, acceptedOut] = process.argv.slice(2)
const entries = fs.readFileSync(acceptedFile, 'utf8').split('\n')
  .filter((l) => l.trim() && !l.startsWith('#'))
  .map((l) => { const [prefix, name, reason] = l.split('\t'); return { prefix, name, reason, lines: 0 } })
for (const e of entries) if (!e.prefix || !e.name || !e.reason) { console.error(`malformed entry: ${JSON.stringify(e)}`); process.exit(2) }
const patterns = fs.readFileSync(patternsFile, 'utf8').split('\n').filter(Boolean).map((p) => p.toLowerCase())
const hits = [], accepted = []
for (const line of fs.readFileSync(foundFile, 'utf8').split('\n').filter(Boolean)) {
  const path = line.slice(0, line.indexOf(':'))
  const mine = entries.filter((e) => path.startsWith(e.prefix))
  let rest = line.slice(path.length)
  for (const e of mine) rest = e.name === '*' ? '' : rest.split(e.name).join('')
  if (mine.length && !patterns.some((p) => rest.toLowerCase().includes(p))) {
    accepted.push(line)
    for (const e of mine) if (e.name === '*' || line.slice(path.length).includes(e.name)) e.lines++
  } else hits.push(line)
}
fs.writeFileSync(hitsFile, hits.map((l) => l + '\n').join(''))
fs.writeFileSync(acceptedOut, entries.filter((e) => e.lines).map((e) => `  ${e.name}  (${e.prefix}, ${e.lines} lines) — ${e.reason}\n`).join(''))
NODE

echo "patterns ($(wc -l < "$WORK/patterns.final" | tr -d ' ')):"
sed 's/^/  /' "$WORK/patterns.final"
echo

if [ -s "$WORK/accepted" ]; then
  echo "accepted names ($ACCEPTED):"
  cat "$WORK/accepted"
  echo
fi

if [ ! -s "$WORK/hits" ]; then
  echo "clean: nothing of the template's identity is left under the probe brand.json but the accepted names"
  exit 0
fi

# Grouped by the part of the tree it is in, so each owner sees their own list.
area() {
  case "$1" in
    app/src-tauri/*) echo "app/src-tauri" ;;
    app/src/*) echo "app/src" ;;
    app/*) echo "app (other)" ;;
    */*) echo "${1%%/*}" ;;
    *) echo "(root)" ;;
  esac
}
cut -c1-200 "$WORK/hits" | while IFS= read -r line; do
  printf '%s\t%s\n' "$(area "${line%%:*}")" "$line"
done | sort -t $'\t' -k1,1 -s > "$WORK/grouped"

current=""
while IFS=$'\t' read -r group line; do
  if [ "$group" != "$current" ]; then
    current="$group"
    echo "── $group ($(awk -F'\t' -v g="$group" '$1 == g' "$WORK/grouped" | wc -l | tr -d ' ') lines)"
  fi
  echo "  $line"
done < "$WORK/grouped"

echo
echo "$(wc -l < "$WORK/hits" | tr -d ' ') lines in $(cut -d: -f1 "$WORK/hits" | sort -u | wc -l | tr -d ' ') files still carry the template's identity"
exit 1
