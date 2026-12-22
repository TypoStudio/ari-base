// Pure rules behind the chat window, ported from AgentLiveDialog.vue and agentSessionStore.ts.
import type { Translate } from '../i18n/I18n'
import type { ChatSessionView, SessionProtocol, TimelineItem } from '../types'

// ── composer ────────────────────────────────────────────────────────────────────────────────

export interface ComposerState {
  draft: string
  /** The session takes a prompt: alive, revives on prompt, or a runner switch is pending. */
  canPrompt: boolean
  /** The target is unreachable: typing stays possible, sending does not. */
  offline: boolean
  /** A send is in flight. */
  sending: boolean
  /** A turn is running. */
  running: boolean
}

/**
 * When the send button works, and when it is a stop button instead.
 * Sending while a turn runs is allowed (the CLI queues it); uploads in flight do not block — only
 * finished attachments go with the message.
 */
export function composerMode(s: ComposerState): { canSend: boolean; stopMode: boolean } {
  const hasText = s.draft.trim() !== ''
  return {
    canSend: hasText && s.canPrompt && !s.offline && !s.sending,
    stopMode: s.running && !hasText,
  }
}

export function canPromptSession(s: ChatSessionView, runnerSwitchPending = false): boolean {
  return isAlive(s) || !!s.revivesOnPrompt || runnerSwitchPending
}

export const isAlive = (s: { status: string }) => s.status !== 'exited' && s.status !== 'failed'

// ── runner controls ─────────────────────────────────────────────────────────────────────────

/** Thinking-effort levels a protocol accepts (agentSessionStore `effortLevelsFor`). */
export function effortLevelsFor(protocol: SessionProtocol | null | undefined): string[] {
  if (protocol === 'stream-json') return ['low', 'medium', 'high', 'xhigh', 'max']
  if (protocol === 'app-server') return ['low', 'medium', 'high', 'xhigh']
  return []
}

/** Launch-flag permission modes; '' is the CLI default. ACP sessions name their own modes instead. */
export const PERMISSION_MODES = ['', 'plan', 'acceptEdits', 'auto', 'dontAsk', 'bypassPermissions'] as const

/** The modes an HTTP runner's conversation takes — the ones the app's tool gate tells apart: '' asks
 *  before every write, `plan` keeps the work folder read-only, `acceptEdits` runs file edits unasked
 *  (commands are still asked), `bypassPermissions` asks nothing. Rust refuses the rest. */
export const HTTP_PERMISSION_MODES = ['', 'plan', 'acceptEdits', 'bypassPermissions'] as const

/** The fixed mode list for a runner of `kind` (when the session names no modes of its own). */
export function permissionModesFor(kind: string | undefined): readonly (typeof PERMISSION_MODES)[number][] {
  return kind === 'http' ? HTTP_PERMISSION_MODES : PERMISSION_MODES
}

/** `1.2M`, `123k`, `950`. */
export function compactTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(n >= 10_000_000 ? 0 : 1)}M`
  if (n >= 1000) return `${Math.round(n / 1000)}k`
  return String(n)
}

export function contextLevel(tokens: number, window?: number): 'low' | 'warn' | 'high' {
  if (!window) return 'low'
  const r = tokens / window
  return r >= 0.9 ? 'high' : r >= 0.7 ? 'warn' : 'low'
}

/** `m:ss`, or `h:mm:ss` past an hour. */
export function elapsed(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000))
  const h = Math.floor(s / 3600)
  const m = Math.floor((s % 3600) / 60)
  const ss = String(s % 60).padStart(2, '0')
  return h ? `${h}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`
}

/**
 * How long an answer took, as the words the divider under it carries: tenths under ten seconds,
 * whole seconds under a minute, then minutes and seconds, then hours and minutes.
 */
export function answerTime(ms: number, t: Translate): string {
  const tenths = Math.round(Math.max(0, ms) / 100)
  if (tenths < 100) return t('chat.time.s', { n: (tenths / 10).toFixed(1) })
  const s = Math.round(tenths / 10)
  if (s < 60) return t('chat.time.s', { n: s })
  if (s < 3600) return t('chat.time.ms', { m: Math.floor(s / 60), s: s % 60 })
  return t('chat.time.hm', { h: Math.floor(s / 3600), m: Math.floor((s % 3600) / 60) })
}

// ── tool rows ───────────────────────────────────────────────────────────────────────────────

type ToolItem = Extract<TimelineItem, { kind: 'tool' }>

export type ToolKind = 'edit' | 'run' | 'mcp' | 'read' | 'other'

export function toolKindOf(name: string): ToolKind {
  if (name.startsWith('mcp__')) return 'mcp'
  if (/^(Edit|MultiEdit|Write|NotebookEdit)$/.test(name)) return 'edit'
  if (/^(Bash|BashOutput|KillShell|KillBash)$/.test(name)) return 'run'
  if (/^(Read|Grep|Glob|LS|WebFetch|WebSearch)$/.test(name)) return 'read'
  return 'other'
}

/**
 * A call is running until its result arrives, and failed when the result says so. The end of the turn
 * it was made in does not matter: the rule has no "stopped", and so a sub-agent row — which Claude
 * Code leaves running after the main agent's turn has ended, its steps still arriving — stays
 * running until the sub-agent's own result is in, with no clock or turn to compare.
 */
export const toolStatus = (t: ToolItem): 'running' | 'error' | 'complete' =>
  t.result === undefined ? 'running' : t.resultOk === false ? 'error' : 'complete'

/** A call that started a sub-agent: its row holds what that sub-agent did. */
export const isSubagent = (it: TimelineItem): it is ToolItem => it.kind === 'tool' && it.subagent === true

const text = (v: unknown): string => (typeof v === 'string' ? v.trim() : '')

/** The sub-agent's task as its call carried it: `prompt`, whole. */
export function subagentTask(call: ToolItem): string {
  const i = call.input
  if (i && typeof i === 'object') return text((i as Record<string, unknown>).prompt)
  return ''
}

/** What names a sub-agent in its row: the call's `description`, else the first line of its task. */
export function subagentSubject(call: ToolItem): string {
  const i = call.input
  if (i && typeof i === 'object') {
    const d = text((i as Record<string, unknown>).description)
    if (d) return d.replace(/\s+/g, ' ')
  }
  const line = subagentTask(call).split('\n').find((l) => l.trim()) ?? ''
  if (line) return line.replace(/\s+/g, ' ').trim()
  // The store's own one-line hint, when the call carried no object.
  return typeof i === 'string' ? toolSubject(i) : ''
}

/** How many tool calls a sub-agent made, those of the sub-agents it started included. Calls cut at the cap are not counted. */
export function subagentToolCount(call: ToolItem): number {
  let n = 0
  for (const c of call.children ?? []) {
    if (c.kind !== 'tool') continue
    n += c.subagent ? subagentToolCount(c) : 1
  }
  return n
}

/**
 * What a running sub-agent is doing now, in one line: its newest call's name and subject, else the
 * last line of its newest text. A sub-agent it started is named as one. Null when it has done nothing yet.
 */
export function subagentNow(call: ToolItem, subagentLabel: string): string | null {
  const kids = call.children ?? []
  for (let i = kids.length - 1; i >= 0; i--) {
    const c = kids[i]!
    if (c.kind === 'tool') {
      const subject = c.subagent ? subagentSubject(c) : toolSubject(c.input)
      return [c.subagent ? subagentLabel : c.name, subject].filter(Boolean).join(' · ')
    }
    if (c.kind === 'assistant' || c.kind === 'thinking') {
      const line = c.text.split('\n').map((l) => l.trim()).filter(Boolean).pop()
      if (line) return line.replace(/\s+/g, ' ')
    }
  }
  return null
}

/** Keys that name what a call acts on, most telling first (agentSessionStore `summaryOf`). */
const SUBJECT_KEYS = ['command', 'file_path', 'path', 'pattern', 'query', 'url', 'prompt', 'description']

/** One line saying what the call acted on: a command, a path, a query. */
export function toolSubject(input: unknown): string {
  let v: string | undefined
  if (typeof input === 'string') v = input.split('\n')[0]
  else if (input && typeof input === 'object') {
    const o = input as Record<string, unknown>
    for (const k of SUBJECT_KEYS) {
      if (typeof o[k] === 'string' && (o[k] as string).trim()) {
        v = o[k] as string
        break
      }
    }
  }
  if (!v) return ''
  v = v.replace(/\s+/g, ' ').trim()
  return v.length > 120 ? `${v.slice(0, 120)}…` : v
}

/** Arguments as indented `key: value` lines, the way the Vue store showed them. */
export function formatToolInput(input: unknown, limit = 20_000): string {
  if (input === undefined || input === null) return ''
  let out: string
  if (typeof input === 'string') out = input
  else if (typeof input !== 'object') out = String(input)
  else {
    const lines: string[] = []
    const walk = (v: unknown, indent: string, key?: string) => {
      const label = key === undefined ? indent : `${indent}${key}: `
      if (v !== null && typeof v === 'object') {
        const entries = Array.isArray(v) ? v.map((x, i) => [String(i), x] as const) : Object.entries(v as Record<string, unknown>)
        if (key !== undefined) lines.push(`${indent}${key}:`)
        for (const [k, x] of entries) walk(x, key === undefined ? indent : `${indent}  `, k)
      } else if (typeof v === 'string' && v.includes('\n')) {
        lines.push(`${label}|`)
        for (const l of v.split('\n')) lines.push(`${indent}  ${l}`)
      } else lines.push(`${label}${String(v)}`)
    }
    walk(input, '')
    out = lines.join('\n')
  }
  return out.length > limit ? `${out.slice(0, limit)}…` : out
}

/**
 * What the transcript draws. The person's message; the agent's turn — everything from the end of one
 * message of theirs to the turn's end, under one avatar: its text, its thinking, each run of tool
 * calls as one list, what went wrong, and how the turn ended; and a line that belongs to neither.
 */
export type AgentPart =
  | { type: 'item'; item: Extract<TimelineItem, { kind: 'assistant' | 'thinking' | 'error' | 'denied' | 'unverified' }> }
  | { type: 'tools'; key: string; calls: ToolItem[] }
  /** A sub-agent: its own part of the turn, never a row of a `tools` list. */
  | { type: 'subagent'; key: string; call: ToolItem }

export type ChatBlock =
  | { type: 'user'; key: string; item: Extract<TimelineItem, { kind: 'user' }> }
  | { type: 'agent'; key: string; parts: AgentPart[]; end?: Extract<TimelineItem, { kind: 'turnEnd' }> }
  | { type: 'line'; key: string; item: Extract<TimelineItem, { kind: 'notice' | 'elided' }> }

export function buildBlocks(items: readonly TimelineItem[]): ChatBlock[] {
  const blocks: ChatBlock[] = []
  let open: Extract<ChatBlock, { type: 'agent' }> | null = null
  // Keyed by its first row, so a turn keeps its key (and what is open in it) as it grows.
  const turn = (key: string) => {
    if (!open) {
      open = { type: 'agent', key: `a:${key}`, parts: [] }
      blocks.push(open)
    }
    return open
  }
  for (const it of items) {
    switch (it.kind) {
      case 'user':
        open = null
        blocks.push({ type: 'user', key: it.key, item: it })
        break
      case 'notice':
      case 'elided':
        open = null
        blocks.push({ type: 'line', key: it.key, item: it })
        break
      case 'turnEnd':
        turn(it.key).end = it
        open = null
        break
      case 'tool': {
        const parts = turn(it.key).parts
        // A sub-agent breaks a run of ordinary calls: the calls after it are a list of their own.
        if (it.subagent) {
          parts.push({ type: 'subagent', key: `s:${it.key}`, call: it })
          break
        }
        const last = parts[parts.length - 1]
        if (last?.type === 'tools') last.calls.push(it)
        else parts.push({ type: 'tools', key: `g:${it.key}`, calls: [it] })
        break
      }
      default:
        turn(it.key).parts.push({ type: 'item', item: it })
    }
  }
  return blocks
}

const KIND_ORDER: ToolKind[] = ['edit', 'run', 'mcp', 'read', 'other']

/** A run of calls in numbers: how many of each kind, in a fixed order, and how many failed. */
export function toolsSummary(calls: readonly ToolItem[]): { failed: number; breakdown: Array<[ToolKind, number]> } {
  const counts = new Map<ToolKind, number>()
  for (const c of calls) counts.set(toolKindOf(c.name), (counts.get(toolKindOf(c.name)) ?? 0) + 1)
  return { failed: calls.filter((c) => c.resultOk === false).length, breakdown: KIND_ORDER.filter((k) => counts.has(k)).map((k) => [k, counts.get(k)!]) }
}

/** What the work bar says the agent is doing: the newest unfinished tool, or thinking. */
export function lastActivity(items: readonly TimelineItem[]): { kind: 'tool'; name: string } | { kind: 'thinking' } | null {
  for (let i = items.length - 1; i >= 0; i--) {
    const it = items[i]!
    if (it.kind === 'tool') {
      if (it.result !== undefined) return null
      // A sub-agent that is running: what it is doing, when it is doing a call.
      const inner = it.subagent && it.children?.length ? lastActivity(it.children) : null
      return inner?.kind === 'tool' ? inner : { kind: 'tool', name: it.name }
    }
    if (it.kind === 'thinking') return { kind: 'thinking' }
    if (it.kind === 'assistant') return null
  }
  return null
}
