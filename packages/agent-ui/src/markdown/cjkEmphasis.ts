// Bold and italic next to Korean, Chinese or Japanese text.
//
// CommonMark lets a run of `*` open or close emphasis by the characters on its two sides, and its
// rule is made for words set apart by spaces: a run with punctuation inside it and a letter outside
// it is not a closer. Korean puts its particles straight after the word, so what a model writes all
// the time — `**'오케스트레이터'**가`, `**굵게(영문)**입니다`, `이것은**"중요"**합니다` — stays on
// screen with its asterisks.
//
// The parser cannot be told otherwise, so the text is: where such a run stands between punctuation
// and a CJK letter, and the paragraph's other runs say which it was meant to be (a closer when one
// is open, an opener when none is), a word joiner (U+2060, written as a character reference) is put
// on its letter side. The parser judges a run by the source characters beside it, so the reference's
// `&` or `;` makes the run one that may both open and close, and the parser's own pairing does the
// rest. The joiner draws nothing and allows no line break. Runs that already work are not touched.

const JOINER = '&#8288;'
const FENCE = /^ {0,3}(`{3,}|~{3,})/
const LIST_ITEM = /^\s*([-*+]|\d{1,9}[.)])\s/
/** A line that starts a block of its own: emphasis does not carry over into it. */
const NEW_BLOCK = /^\s*([-*+]\s|\d{1,9}[.)]\s|#{1,6}(\s|$)|>|\|)/
const SPACE = /^[\t\n\f\r\p{Zs}]$/u
const PUNCTUATION = /^[\p{P}\p{S}]$/u
const CJK = /^[\p{Script=Hangul}\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}]$/u

/** The character (a whole code point) before index `i`, and the one at it. */
const before = (s: string, i: number) => (i <= 0 ? undefined : String.fromCodePoint(s.codePointAt(i >= 2 && /[\uDC00-\uDFFF]/.test(s[i - 1]!) ? i - 2 : i - 1)!))
const at = (s: string, i: number) => (i >= s.length ? undefined : String.fromCodePoint(s.codePointAt(i)!))

/** Where the code span opened by `n` backticks closes: the next run of exactly `n`, or -1. */
function closingTicks(line: string, from: number, n: number): number {
  for (let i = from; i < line.length; i++) {
    if (line[i] !== '`') continue
    let m = 1
    while (line[i + m] === '`') m++
    if (m === n) return i
    i += m - 1
  }
  return -1
}

/** One line. `open` is the runs of `*` open in the paragraph so far, by length — a small model of the parser's pairing. */
function fixLine(line: string, open: number[]): string {
  let out = ''
  let i = 0
  while (i < line.length) {
    const c = line[i]!
    if (c === '\\') {
      out += line.slice(i, i + 2)
      i += 2
      continue
    }
    if (c === '`') {
      // A code span: its text is not Markdown.
      let n = 1
      while (line[i + n] === '`') n++
      const close = closingTicks(line, i + n, n)
      const end = close < 0 ? i + n : close + n
      out += line.slice(i, end)
      i = end
      continue
    }
    if (c === '|') open.length = 0 // a table cell ends
    if (c !== '*') {
      out += c
      i++
      continue
    }
    let n = 1
    while (line[i + n] === '*') n++
    const b = before(line, i)
    const a = at(line, i + n)
    const spaceBefore = b === undefined || SPACE.test(b)
    const spaceAfter = a === undefined || SPACE.test(a)
    const punctBefore = b !== undefined && PUNCTUATION.test(b)
    const punctAfter = a !== undefined && PUNCTUATION.test(a)
    // CommonMark's left- and right-flanking, which for `*` are "may open" and "may close".
    const canOpen = !spaceAfter && (!punctAfter || spaceBefore || punctBefore)
    const canClose = !spaceBefore && (!punctBefore || spaceAfter || punctAfter)
    const pending = open.lastIndexOf(n)
    const run = line.slice(i, i + n)
    if (canOpen && !canClose && pending >= 0 && punctBefore && a !== undefined && CJK.test(a)) {
      // Meant to close what is open: `**'말'**이`.
      out += run + JOINER
      open.splice(pending)
    } else if (canClose && !canOpen && pending < 0 && punctAfter && b !== undefined && CJK.test(b)) {
      // Nothing to close, so meant to open: `이것은**'말'…`.
      out += JOINER + run
      open.push(n)
    } else {
      out += run
      if (canClose && pending >= 0) open.splice(pending)
      else if (canOpen) open.push(n)
    }
    i += n
  }
  return out
}

export function withCjkEmphasis(text: string): string {
  if (!text.includes('*')) return text
  const lines = text.split('\n')
  let fence: string | null = null
  let inList = false
  let indentedCode = false
  const open: number[] = []
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!
    const run = FENCE.exec(line)?.[1]
    if (fence) {
      // A fence closes on a run of the same character at least as long as the one that opened it.
      if (run && run[0] === fence[0] && run.length >= fence.length && !line.trim().slice(run.length).trim()) fence = null
      continue
    }
    if (run) {
      fence = run
      open.length = 0
      continue
    }
    if (!line.trim()) {
      open.length = 0
      continue
    }
    // An indented code block: four spaces in, after a blank line, and not the body of a list item.
    if (LIST_ITEM.test(line)) inList = true
    else if (!/^\s/.test(line)) inList = false
    indentedCode = /^(?: {4}|\t)/.test(line) && !inList && (indentedCode || i === 0 || !lines[i - 1]!.trim())
    if (indentedCode) continue
    if (NEW_BLOCK.test(line)) open.length = 0
    if (line.includes('*')) lines[i] = fixLine(line, open)
  }
  return lines.join('\n')
}
