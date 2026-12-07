// What a person types is shown as they typed it: every line break they made is a line break on
// screen. Markdown joins a single newline into the line before it (a soft break), so each line that
// goes on to another non-blank line is given a hard break — two trailing spaces — except inside a
// fenced code block, where the lines are already kept as they are.

const FENCE = /^ {0,3}(`{3,}|~{3,})/
// Lines that are a block of their own (a heading, a table row), and lines that start one (a list
// item, a quote, a rule, a setext underline): a break between them is already a new block.
const OWN_BLOCK = /^ {0,3}(#{1,6}(\s|$)|\|)/
const STARTS_BLOCK = /^ {0,3}([-*+]\s|\d{1,9}[.)]\s|#{1,6}(\s|$)|>|\||`{3,}|~{3,}|([-*_=])( *\3){2,} *$|=+ *$)/

export function withHardBreaks(text: string): string {
  const lines = text.replace(/\r\n?/g, '\n').split('\n')
  let fence: string | null = null
  for (let i = 0; i < lines.length - 1; i++) {
    const line = lines[i]!
    const run = FENCE.exec(line)?.[1]
    if (fence) {
      // A fence closes on a run of the same character at least as long as the one that opened it.
      if (run && run[0] === fence[0] && run.length >= fence.length && !line.trim().slice(run.length).trim()) fence = null
      continue
    }
    if (run) {
      fence = run
      continue
    }
    const next = lines[i + 1]!
    if (!line.trim() || !next.trim() || OWN_BLOCK.test(line) || STARTS_BLOCK.test(next)) continue
    // A line already ending in a hard break (two spaces or a backslash) is left alone.
    if (/ {2}$/.test(line) || /\\$/.test(line)) continue
    lines[i] = `${line.replace(/ +$/, '')}  `
  }
  return lines.join('\n')
}
