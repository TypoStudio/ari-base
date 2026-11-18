// The dashboard's tiles and the list's `?state=` filter, from the same rule.
import { groupOf, type SessionSummary } from '@ari/agent-ui'

export const SESSION_FILTERS = ['needsReply', 'running', 'endedToday'] as const
export type SessionFilter = (typeof SESSION_FILTERS)[number]

export const parseFilter = (value: string | null): SessionFilter | null =>
  (SESSION_FILTERS as readonly string[]).includes(value ?? '') ? (value as SessionFilter) : null

export function matchesFilter(s: SessionSummary, filter: SessionFilter, now = Date.now()): boolean {
  const group = groupOf(s)
  if (filter !== 'endedToday') return group === filter
  return group === 'ended' && s.lastActivityAt >= new Date(now).setHours(0, 0, 0, 0)
}
