// Sessions by what they need from the user (AgentSessionsView.vue, design-agent-session-list-layout §3):
//   needs reply — alive with a pending permission prompt or question
//   running     — starting or working
//   idle        — alive, waiting for the next instruction
//   ended       — exited or failed (collapsed by default)
// Empty groups are left out; inside a group the most recent activity comes first.
import type { SessionGroupKey, SessionSummary } from '../types'

export const GROUP_ORDER: readonly SessionGroupKey[] = ['needsReply', 'running', 'idle', 'ended']

export const isAliveSession = (s: Pick<SessionSummary, 'status'>) => s.status !== 'exited' && s.status !== 'failed'

export function groupOf(s: SessionSummary): SessionGroupKey {
  if (isAliveSession(s) && s.pendingPermissions > 0) return 'needsReply'
  if (!isAliveSession(s)) return 'ended'
  if (s.status === 'idle') return 'idle'
  return 'running'
}

export interface SessionGroup {
  key: SessionGroupKey
  sessions: SessionSummary[]
}

export function groupSessions(sessions: readonly SessionSummary[]): SessionGroup[] {
  const by = new Map<SessionGroupKey, SessionSummary[]>()
  for (const s of sessions) {
    const g = groupOf(s)
    by.set(g, [...(by.get(g) ?? []), s])
  }
  const at = (s: SessionSummary) => s.lastActivityAt || s.createdAt
  return GROUP_ORDER.filter((k) => by.has(k)).map((key) => ({ key, sessions: by.get(key)!.sort((a, b) => at(b) - at(a)) }))
}

export const DEFAULT_COLLAPSED: Record<SessionGroupKey, boolean> = { needsReply: false, running: false, idle: false, ended: true }

/** What a row is called: its own title, the attached context's title, or nothing (the list says "untitled"). */
export const sessionTitle = (s: Pick<SessionSummary, 'title' | 'context'>) => s.title?.trim() || s.context?.title?.trim() || ''
