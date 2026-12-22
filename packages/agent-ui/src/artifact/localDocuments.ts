// The artifacts a conversation window finds when its host names no finder of its own: the documents
// the agent wrote on this computer with a file tool.
import type { ChatArtifact, TimelineItem } from '../types'

/** A file read as a document: Markdown, or plain text. */
export const isDocumentPath = (path: string) => /\.(md|markdown|mdx|txt)$/i.test(path)

const text = (v: unknown): string | undefined => (typeof v === 'string' ? v : undefined)
const nameOf = (path: string) => path.split(/[\\/]/).filter(Boolean).pop() ?? path

type Edit = { old: string; next: string; all: boolean }

/** The replacements a call asks for: one (`old_string`/`new_string`, `old_text`/`new_text`) or a list (`edits`). */
function editsOf(o: Record<string, unknown>): Edit[] | null {
  const one = (e: Record<string, unknown>): Edit | null => {
    const old = text(e.old_string) ?? text(e.old_text)
    const next = text(e.new_string) ?? text(e.new_text)
    return old !== undefined && next !== undefined ? { old, next, all: e.replace_all === true } : null
  }
  if (Array.isArray(o.edits)) {
    const list = o.edits.map((e) => (e && typeof e === 'object' ? one(e as Record<string, unknown>) : null))
    return list.length && list.every(Boolean) ? (list as Edit[]) : null
  }
  const single = one(o)
  return single ? [single] : null
}

/**
 * The Markdown and text files the conversation's finished file-tool calls wrote, one entry a call,
 * in order: a call that names a file (`file_path` or `path`) and carries its whole new `content`, or
 * replaces text in it. The id is the path, so the newest entry of a file is its newest state.
 *
 * `text` is what the calls themselves carried — the app cuts a long argument, so a long document is
 * `partial` — and an edit of a file whose content no earlier call gave has none. A host that can read
 * the file gives the window `onReadArtifact`, and the panel shows the file as it is.
 *
 * `isDocument` chooses the files: pass your own to add a type (`(p) => isDocumentPath(p) || p.endsWith('.csv')`).
 */
export function localDocuments(items: readonly TimelineItem[], isDocument: (path: string) => boolean = isDocumentPath): ChatArtifact[] {
  const out: ChatArtifact[] = []
  const known = new Map<string, { text?: string; partial?: boolean }>()
  for (const it of withSubagentCalls(items)) {
    if (it.kind !== 'tool' || it.result === undefined || it.resultOk === false) continue
    if (!it.input || typeof it.input !== 'object') continue
    const o = it.input as Record<string, unknown>
    const path = text(o.file_path) ?? text(o.path)
    if (!path || !isDocument(path)) continue
    const whole = text(o.content)
    const edits = whole === undefined ? editsOf(o) : null
    if (whole === undefined && !edits) continue // a read, a search
    let state: { text?: string; partial?: boolean } = {}
    if (whole !== undefined) state = { text: whole, partial: it.inputTruncated || undefined }
    else {
      // An edit is followed only on a text known whole; anything else would show a document that is not the file.
      let now = known.get(path)?.partial || it.inputTruncated ? undefined : known.get(path)?.text
      for (const e of edits!) {
        if (now === undefined || !now.includes(e.old)) {
          now = undefined
          break
        }
        now = e.all ? now.split(e.old).join(e.next) : now.replace(e.old, () => e.next)
      }
      if (now !== undefined) state = { text: now }
    }
    known.set(path, state)
    out.push({ id: path, callKey: it.key, title: nameOf(path), path, format: /\.txt$/i.test(path) ? 'text' : 'markdown', ...state })
  }
  return out
}

/**
 * `items` with the rows a sub-agent holds taken out of it, each after the call that started the
 * sub-agent: a file a sub-agent wrote is the conversation's as much as one the main agent wrote.
 */
function withSubagentCalls(items: readonly TimelineItem[]): TimelineItem[] {
  return items.flatMap((it) => (it.kind === 'tool' && it.children?.length ? [it, ...withSubagentCalls(it.children)] : [it]))
}

/** The newest entry of each artifact among `artifacts`, in the order each was last made. */
export function newestArtifacts(artifacts: readonly ChatArtifact[]): ChatArtifact[] {
  const last = new Map<string, ChatArtifact>()
  for (const a of artifacts) {
    last.delete(a.id)
    last.set(a.id, a)
  }
  return [...last.values()]
}
