// A conversation's events as timeline rows (ported from `agentSessionStore.normalizeEvent`).
//
// The source app's store read four event shapes: Claude Code's stream-json frames, Codex's
// app-server notifications and ACP updates — all three from the old desktop shell (protocol v0,
// gone with `TauriAgentTransport`) — and the relay app's `relay` lines. The transport here only
// ever produces the last kind plus `raw`, `result` and `elided` (`LocalRelayTransport.apply` and
// `transcriptOf`), so that is what is read. The merge rules (`fold`) are unchanged.

/** A normalized entry in the session timeline. */
export interface SessionItem {
  kind:
    | 'user'
    | 'assistant'
    | 'thinking'
    | 'tool'
    | 'toolResult'
    | 'result'
    | 'error'
    | 'unverified'
    | 'elided'
    | 'raw'
  /** Stable for the row's life: assigned when the row is first added, kept through merges. */
  key?: string
  /** One-line summary. For a tool call this is the most telling input value. */
  text: string
  /** tool only */
  toolName?: string
  /** tool only — `host` when the app's tool host answered the call (P4); absent for a runner's own tool. */
  source?: 'host'
  /** Correlates a tool call with its result. */
  toolUseId?: string
  /** tool only — full input as readable lines, shown when the row is expanded. */
  input?: string
  /** tool only — the arguments object as the app sent it; absent when it trimmed them. */
  rawInput?: Record<string, unknown>
  /** toolResult only — false when the tool reported an error */
  ok?: boolean
  /** tool only — result text, merged in once the matching result arrives. */
  result?: string
  /** tool only — false when the merged result reported an error. */
  resultOk?: boolean
  /** Consecutive entries sharing one are appended to a single row (token deltas). */
  streamId?: string
  /** user only — files sent with the message, as this window attached them (IST-7). */
  attachments?: SentAttachment[]
  /** result only — how the turn ended (`turn.ended.outcome`). */
  outcome?: 'completed' | 'interrupted' | 'failed' | 'unknown'
  /** result only — which turn ended. */
  turnId?: string
  /**
   * result only — how long the answer took, in ms: from the question being recorded to the turn's
   * end, by the app's own clock. Absent when the start is not known (cut off, or an older app).
   */
  durationMs?: number
  /**
   * error only — what kind of error, so a screen can say it in its own language: `rejected` is the
   * app refusing somebody's command (`code` is the refusal code), `sendFailed` is this window's
   * prompt not landing (`text` is the error's own message, `code` its refusal code when it has one).
   */
  reason?: 'rejected' | 'sendFailed'
  code?: string
  /** unverified only — the CLI kept its own session, so a manual resume is possible. */
  resumable?: boolean
}

/** A file shown on the message it was sent with. `preview` is an image URL when there is one. */
export interface SentAttachment {
  name: string
  preview?: string
}

/** Cap on timeline entries kept per session. The app keeps the full transcript. */
export const MAX_ITEMS = 2000
/** Entries kept from the start when the cap is hit: the opening prompt says what the session was for. */
export const HEAD_ITEMS = 20
/** Cap on a single expanded tool input/result. */
const MAX_DETAIL_CHARS = 20_000

/**
 * Replaces string values that are themselves JSON with the parsed thing. AskUserQuestion sends its
 * `questions` array as a JSON string; re-serializing that renders Korean as `질문`.
 */
function decodeEmbedded(value: unknown, depth = 0): unknown {
  if (depth > 4) return value
  if (typeof value === 'string') {
    const t = value.trim()
    if (!t.startsWith('{') && !t.startsWith('[')) return value
    try {
      return decodeEmbedded(JSON.parse(t), depth + 1)
    } catch {
      return value
    }
  }
  if (Array.isArray(value)) return value.map((v) => decodeEmbedded(v, depth + 1))
  if (value && typeof value === 'object') {
    const out: Record<string, unknown> = {}
    for (const [k, v] of Object.entries(value as Record<string, unknown>)) out[k] = decodeEmbedded(v, depth + 1)
    return out
  }
  return value
}

/** A tool call's input as a short one-line hint (path, command, pattern…). */
function toolHint(input: unknown): string {
  const decoded = decodeEmbedded(input)
  if (!decoded || typeof decoded !== 'object') return ''
  const o = decoded as Record<string, unknown>
  for (const key of ['command', 'file_path', 'path', 'pattern', 'query', 'url', 'prompt']) {
    const v = o[key]
    if (typeof v === 'string' && v.trim()) {
      const line = v.split('\n')[0] ?? ''
      return line.length > 120 ? `${line.slice(0, 120)}…` : line
    }
  }
  // A question the agent is putting to the user is the most telling thing its row can carry.
  const first = Array.isArray(o.questions) ? (o.questions[0] as Record<string, unknown>) : null
  const q = first && typeof first.question === 'string' ? first.question : ''
  if (q.trim()) return q.length > 120 ? `${q.slice(0, 120)}…` : q
  return ''
}

/** Structured data as indented `key: value` lines: braces and `\n` escapes are noise to a reader. */
function readableLines(value: unknown, indent: string): string[] {
  if (value === null || value === undefined) return [`${indent}-`]
  if (typeof value !== 'object') return String(value).split('\n').map((line) => `${indent}${line}`)
  if (Array.isArray(value)) {
    if (!value.length) return [`${indent}-`]
    return value.flatMap((v) => {
      const lines = readableLines(v, `${indent}  `)
      // The first line takes the bullet; the rest stay under it.
      lines[0] = `${indent}- ${lines[0]!.slice(indent.length + 2)}`
      return lines
    })
  }
  const entries = Object.entries(value as Record<string, unknown>)
  if (!entries.length) return [`${indent}-`]
  return entries.flatMap(([k, v]) => {
    if (v !== null && typeof v === 'object') return [`${indent}${k}:`, ...readableLines(v, `${indent}  `)]
    const text = v === null || v === undefined ? '-' : String(v)
    if (!text.includes('\n')) return [`${indent}${k}: ${text}`]
    return [`${indent}${k}:`, ...readableLines(text, `${indent}  `)]
  })
}

/** Tool input or result for the expanded view: plain text as is, anything structured as lines. */
function toolInputText(input: unknown): string {
  if (input === undefined || input === null) return ''
  try {
    const decoded = decodeEmbedded(input)
    const text = typeof decoded === 'string' ? decoded : readableLines(decoded, '').join('\n')
    return text.length > MAX_DETAIL_CHARS ? `${text.slice(0, MAX_DETAIL_CHARS)}…` : text
  } catch {
    return ''
  }
}

const OUTCOMES = new Set(['completed', 'interrupted', 'failed', 'unknown'])

/** One event as the transport publishes it (`session/event`'s `event`) → timeline entries. */
export function normalizeEvent(ev: Record<string, unknown>): SessionItem[] {
  const type = ev?.type
  if (type === 'raw') {
    const text = typeof ev.text === 'string' ? ev.text : ''
    return text ? [{ kind: 'raw', text }] : []
  }
  // The relay app publishes turns and channels. `streamId` is what makes a run of
  // `conversation.delta` grow one paragraph instead of stacking a row per token.
  if (type === 'relay') {
    const text = typeof ev.text === 'string' ? ev.text : ''
    const channel = typeof ev.channel === 'string' ? ev.channel : 'assistant'
    const streamId = typeof ev.streamId === 'string' ? ev.streamId : undefined
    if (channel === 'rejected') {
      // The code is the actionable part; the screen picks the sentence for it.
      const code = typeof ev.code === 'string' && ev.code ? ev.code : 'unknown'
      return [{ kind: 'error', reason: 'rejected', code, text }]
    }
    // RLY-5-66. The call and its answer, as the runner made them. No `text` of their own — the
    // summary line is built from the arguments — so they are read before the empty-text guard.
    if (channel === 'tool-call') {
      const detail = toolInputText(ev.input)
      return [
        {
          kind: 'tool',
          toolName: typeof ev.toolName === 'string' ? ev.toolName : 'tool',
          toolUseId: typeof ev.toolUseId === 'string' ? ev.toolUseId : undefined,
          ...(ev.source === 'host' ? { source: 'host' as const } : {}),
          text: toolHint(ev.input),
          // The app trims before sending; `…` is what a trim looks like everywhere else here.
          input: ev.truncated === true && detail ? `${detail}…` : detail,
          // The arguments as they came, for a screen that draws a call by them (an Edit as its
          // change). Not for a trimmed call: half an argument is not the call.
          ...(ev.truncated !== true && isRecord(ev.input) ? { rawInput: ev.input } : {}),
        },
      ]
    }
    if (channel === 'tool-result') {
      return [
        {
          kind: 'toolResult',
          toolUseId: typeof ev.toolUseId === 'string' ? ev.toolUseId : undefined,
          ok: ev.ok !== false,
          // A trimmed result is no longer valid JSON, so it is shown as it came.
          text: ev.truncated === true && text ? `${text}…` : toolInputText(text),
        },
      ]
    }
    if (!text) return []
    if (channel === 'thinking' || channel === 'reasoning' || channel === 'thought') {
      return [{ kind: 'thinking', text, streamId }]
    }
    if (channel === 'user') return [{ kind: 'user', text, streamId }]
    // RLY-5-64. What the runner is doing, on its own channel as `이름 · 인자`: a row, never the
    // agent speaking — and each call has its own `streamId`, so two never merge.
    if (channel === 'tool') {
      const [toolName, hint] = text.split(' · ')
      return [{ kind: 'tool', toolName: toolName || 'tool', text: hint ?? '', streamId }]
    }
    return [{ kind: 'assistant', text, streamId }]
  }
  // The app restarted mid-turn and cannot say what happened (`turn.unverified`). Said, not hidden.
  if (type === 'unverified') {
    return [{ kind: 'unverified', text: '', resumable: ev.nativeSessionFound === true }]
  }
  // The middle of an oversized transcript was cut. A replay with a silent hole reads shorter.
  if (type === 'elided') return [{ kind: 'elided', text: '' }]
  if (type === 'result') {
    const subtype = typeof ev.subtype === 'string' && OUTCOMES.has(ev.subtype) ? ev.subtype : undefined
    const outcome = (subtype ?? (ev.is_error === true ? 'failed' : 'completed')) as SessionItem['outcome']
    // The final text was already streamed — this marks the turn boundary, and how the turn ended.
    const durationMs = typeof ev.durationMs === 'number' && Number.isFinite(ev.durationMs) && ev.durationMs >= 0 ? ev.durationMs : undefined
    return [
      {
        kind: 'result',
        text: '',
        outcome,
        ...(typeof ev.turnId === 'string' ? { turnId: ev.turnId } : {}),
        ...(durationMs !== undefined ? { durationMs } : {}),
      },
    ]
  }
  return []
}

/** An NDJSON transcript (`readSessionTranscript`) as timeline entries. Bad lines are skipped. */
export function itemsOf(transcript: string): SessionItem[] {
  const items: SessionItem[] = []
  for (const line of transcript.split('\n')) {
    const t = line.trim()
    if (!t) continue
    try {
      items.push(...normalizeEvent(JSON.parse(t) as Record<string, unknown>))
    } catch {
      // A truncated or malformed line is skipped rather than failing the whole replay.
    }
  }
  return items
}

/**
 * `base` with `items` appended under the live merge rules: a tool result folds into its call row,
 * and a streamed message grows the row it belongs to. `key` gives each new row its key.
 */
export function fold(base: readonly SessionItem[], items: readonly SessionItem[], key: () => string): SessionItem[] {
  const next = base.slice()
  for (const it of items) {
    if (it.kind === 'toolResult' && it.toolUseId) {
      let merged = false
      for (let i = next.length - 1; i >= 0; i--) {
        const c = next[i]
        if (c && c.kind === 'tool' && c.toolUseId === it.toolUseId) {
          next[i] = { ...c, result: it.text, resultOk: it.ok }
          merged = true
          break
        }
      }
      if (merged) continue
    }
    const last = next[next.length - 1]
    if (it.streamId && last && last.streamId === it.streamId && last.kind === it.kind) {
      next[next.length - 1] = { ...last, text: last.text + it.text }
      continue
    }
    next.push(it.key ? it : { ...it, key: key() })
  }
  return next
}

/** Drops from the middle, so the opening prompt survives alongside the newest activity. */
export function trimMiddle(items: readonly SessionItem[], key: () => string, head = HEAD_ITEMS): SessionItem[] {
  // Exactly `MAX_ITEMS` rows past the head. The marker of an earlier trim is kept as it was, so its
  // row is not remounted on every push once the cap is reached.
  const marker = items[head]?.kind === 'elided' ? items[head]! : { kind: 'elided' as const, text: '', key: key() }
  return [...items.slice(0, head), marker, ...items.slice(items.length - (MAX_ITEMS - HEAD_ITEMS - 1))]
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return !!v && typeof v === 'object' && !Array.isArray(v)
}
