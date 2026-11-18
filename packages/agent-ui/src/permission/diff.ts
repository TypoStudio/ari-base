// Lines of a change, numbered like a unified diff.
//  - `parseUnifiedDiff` ports DiffLines.vue: skip the file headers, take line numbers from each
//    `@@ -a,b +c,d @@` header, number context and removed lines on the old side and context and added
//    lines on the new side. Unlike the original, a hunk is read for exactly the line counts its header
//    gives (so content that looks like `--- ` / `+++ ` is not mistaken for a file header), and
//    `\ No newline at end of file` and mode lines are unnumbered meta lines rather than context.
//  - `diffTexts` makes the same lines from an old/new pair (an Edit call's old_string/new_string, an
//    ACP diff block), which the permission box used to show as all-old-then-all-new.

export type DiffLineKind = 'hunk' | 'add' | 'del' | 'ctx' | 'meta'

export interface DiffLine {
  kind: DiffLineKind
  text: string
  oldNo?: number
  newNo?: number
}

const HUNK = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/

export function parseUnifiedDiff(raw: string): DiffLine[] {
  const out: DiffLine[] = []
  let oldNo = 0
  let newNo = 0
  // Lines still owed to the current hunk, from its header. Inside a hunk every line is content —
  // a removed `-- comment` or an added `++ x` looks like a file header but is not one.
  let oldLeft = 0
  let newLeft = 0
  for (const line of raw.replace(/\r\n/g, '\n').split('\n')) {
    const inHunk = oldLeft > 0 || newLeft > 0
    if (line.startsWith('\\')) {
      out.push({ kind: 'meta', text: line })
      continue
    }
    if (inHunk) {
      const first = line.charAt(0)
      if (first === '+') {
        out.push({ kind: 'add', text: line.slice(1), newNo: newNo++ })
        newLeft--
      } else if (first === '-') {
        out.push({ kind: 'del', text: line.slice(1), oldNo: oldNo++ })
        oldLeft--
      } else {
        out.push({ kind: 'ctx', text: line.slice(1), oldNo: oldNo++, newNo: newNo++ })
        oldLeft--
        newLeft--
      }
      continue
    }
    const m = HUNK.exec(line)
    if (m) {
      oldNo = Number(m[1])
      newNo = Number(m[3])
      oldLeft = m[2] === undefined ? 1 : Number(m[2])
      newLeft = m[4] === undefined ? 1 : Number(m[4])
      out.push({ kind: 'hunk', text: line })
      continue
    }
    // Between hunks: file headers are skipped; mode and rename lines are kept as meta.
    if (/^(diff --git|index |--- |\+\+\+ )/.test(line) || !line) continue
    out.push({ kind: 'meta', text: line })
  }
  return out
}

/** Above this many cells the LCS table is not built and the change is shown as remove-all/add-all. */
const MAX_CELLS = 4_000_000

/** Unified-diff lines between two texts, `context` unchanged lines around each change. */
export function diffTexts(oldText: string, newText: string, context = 3): DiffLine[] {
  const a = oldText === '' ? [] : oldText.replace(/\r\n/g, '\n').split('\n')
  const b = newText === '' ? [] : newText.replace(/\r\n/g, '\n').split('\n')
  const ops = lineOps(a, b)
  // Normalising hides a line-ending-only change; say so rather than report "no change".
  if (oldText !== newText && ops.every(([k]) => k === 'ctx')) return [{ kind: 'meta', text: 'Line endings changed' }]
  // Number every op, then keep changes plus `context` lines either side, with a header per hunk.
  type Op = { kind: 'add' | 'del' | 'ctx'; text: string; oldNo?: number; newNo?: number }
  let o = 1
  let n = 1
  const numbered: Op[] = ops.map(([k, text]) => (k === 'ctx' ? { kind: k, text, oldNo: o++, newNo: n++ } : k === 'del' ? { kind: k, text, oldNo: o++ } : { kind: k, text, newNo: n++ }))
  const keep = numbered.map(() => false)
  numbered.forEach((op, i) => {
    if (op.kind === 'ctx') return
    for (let j = Math.max(0, i - context); j <= Math.min(numbered.length - 1, i + context); j++) keep[j] = true
  })
  const out: DiffLine[] = []
  let i = 0
  while (i < numbered.length) {
    if (!keep[i]) {
      i++
      continue
    }
    let end = i
    while (end < numbered.length && keep[end]) end++
    const hunk = numbered.slice(i, end)
    const oldStart = hunk.find((h) => h.oldNo !== undefined)?.oldNo ?? Math.max(0, o - 1)
    const newStart = hunk.find((h) => h.newNo !== undefined)?.newNo ?? Math.max(0, n - 1)
    const oldLen = hunk.filter((h) => h.kind !== 'add').length
    const newLen = hunk.filter((h) => h.kind !== 'del').length
    out.push({ kind: 'hunk', text: `@@ -${oldStart},${oldLen} +${newStart},${newLen} @@` })
    for (const h of hunk) out.push(h) // not push(...hunk): a long hunk overflows the argument limit
    i = end
  }
  return out
}

/** Shortest edit script by LCS: common prefix/suffix trimmed first, since edits are usually local. */
function lineOps(a: string[], b: string[]): Array<['add' | 'del' | 'ctx', string]> {
  let pre = 0
  while (pre < a.length && pre < b.length && a[pre] === b[pre]) pre++
  let suf = 0
  while (suf < a.length - pre && suf < b.length - pre && a[a.length - 1 - suf] === b[b.length - 1 - suf]) suf++
  const ma = a.slice(pre, a.length - suf)
  const mb = b.slice(pre, b.length - suf)
  const head = a.slice(0, pre).map((t) => ['ctx', t] as ['ctx', string])
  const tail = a.slice(a.length - suf).map((t) => ['ctx', t] as ['ctx', string])
  let mid: Array<['add' | 'del' | 'ctx', string]>
  if ((ma.length + 1) * (mb.length + 1) > MAX_CELLS) {
    mid = [...ma.map((t) => ['del', t] as ['del', string]), ...mb.map((t) => ['add', t] as ['add', string])]
  } else {
    const w = mb.length + 1
    const len = new Uint32Array((ma.length + 1) * w)
    for (let i = ma.length - 1; i >= 0; i--)
      for (let j = mb.length - 1; j >= 0; j--)
        len[i * w + j] = ma[i] === mb[j] ? len[(i + 1) * w + j + 1]! + 1 : Math.max(len[(i + 1) * w + j]!, len[i * w + j + 1]!)
    mid = []
    let i = 0
    let j = 0
    while (i < ma.length && j < mb.length) {
      if (ma[i] === mb[j]) {
        mid.push(['ctx', ma[i]!])
        i++
        j++
      } else if (len[(i + 1) * w + j]! >= len[i * w + j + 1]!) mid.push(['del', ma[i++]!])
      else mid.push(['add', mb[j++]!])
    }
    while (i < ma.length) mid.push(['del', ma[i++]!])
    while (j < mb.length) mid.push(['add', mb[j++]!])
  }
  return [...head, ...mid, ...tail]
}

/** Added and removed line counts — the `+n −m` beside a tool row. */
export function diffStats(lines: readonly DiffLine[]): { additions: number; deletions: number } {
  let additions = 0
  let deletions = 0
  for (const l of lines) {
    if (l.kind === 'add') additions++
    else if (l.kind === 'del') deletions++
  }
  return { additions, deletions }
}
