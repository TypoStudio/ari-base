// Pure rules of the permission box, ported from AgentPermissionBox.vue and utils/agentPermission.ts.
import type { PermissionChange, PermissionRequestView } from '../types'

/** One tab: an approval, or one question of an AskUserQuestion request. */
export interface Slot {
  key: string
  req: PermissionRequestView
  /** Index into `req.questions` for a question slot. */
  question?: number
}

export function slotsOf(requests: readonly PermissionRequestView[]): Slot[] {
  const out: Slot[] = []
  requests.forEach((req, i) => {
    const base = req.id || `i${i}`
    if (req.questions?.length) req.questions.forEach((_, qi) => out.push({ key: `${base}#${qi}`, req, question: qi }))
    else out.push({ key: base, req })
  })
  return out
}

export const isExpired = (req: PermissionRequestView, now: number) => typeof req.expiresAtMs === 'number' && req.expiresAtMs > 0 && req.expiresAtMs <= now

/** No buttons: the request is past its expiry, or only the target computer may answer it. */
export function blockedReason(req: PermissionRequestView, now: number): 'expired' | 'native' | null {
  if (isExpired(req, now)) return 'expired'
  if (req.native === true) return 'native'
  return null
}

export type OptionTone = 'allow' | 'allowAlways' | 'reject'

export function optionTone(kind: string | undefined): OptionTone {
  if (kind === 'reject_once' || kind === 'reject_always') return 'reject'
  if (kind === 'allow_always') return 'allowAlways'
  return 'allow'
}

/** The change the call would make: what the request says, or an Edit/Write call's own arguments. */
export function changeOf(req: PermissionRequestView): PermissionChange | null {
  if (req.change) return req.change
  const i = req.input
  if (!i) return null
  const path = typeof i.file_path === 'string' ? i.file_path : typeof i.path === 'string' ? i.path : undefined
  if (typeof i.old_string === 'string' && typeof i.new_string === 'string') return { kind: 'diff', path, oldText: i.old_string, newText: i.new_string }
  if (req.toolName === 'Write' && typeof i.content === 'string') return { kind: 'diff', path, oldText: '', newText: i.content }
  return null
}

const SUBJECT_KEYS = ['command', 'query', 'sql', 'script', 'file_path', 'path', 'pattern', 'url', 'prompt']
const LIMIT = 4000
const cap = (s: string) => (s.length > LIMIT ? `${s.slice(0, LIMIT)}…` : s)

/** What the call would do, as text: the telling argument first, then the rest (agentPermission `askInput`). */
export function inputSummary(req: PermissionRequestView, change: PermissionChange | null): string {
  const i = req.input
  if (!i || typeof i !== 'object') {
    const parts = [req.text?.trim(), req.paths?.filter(Boolean).join('\n')].filter((p): p is string => !!p)
    return cap(parts.join('\n\n'))
  }
  // Arguments the diff already shows are not repeated.
  const shown = change ? new Set(['old_string', 'new_string', 'content', 'file_path']) : new Set<string>()
  const subjectKey = SUBJECT_KEYS.find((k) => !shown.has(k) && typeof i[k] === 'string' && (i[k] as string).trim())
  const subject = subjectKey ? (i[subjectKey] as string) : ''
  const rest = Object.fromEntries(Object.entries(i).filter(([k]) => k !== subjectKey && !shown.has(k)))
  const parts = subject ? [subject] : []
  if (Object.keys(rest).length) {
    try {
      parts.push(JSON.stringify(rest, null, 2))
    } catch {
      // Unserialisable arguments: the subject alone is still worth showing.
    }
  }
  return cap(parts.join('\n\n'))
}

/** Tab label: the question's header, or the tool name, clipped. */
export function slotLabel(slot: Slot, fallback: string): string {
  const clip = (s: string, n: number) => (s.length > n ? `${s.slice(0, n)}…` : s)
  if (slot.question !== undefined) {
    const q = slot.req.questions![slot.question]!
    return q.header?.trim() || clip(q.question, 12)
  }
  return slot.req.toolName || clip(slot.req.title || fallback, 14)
}
