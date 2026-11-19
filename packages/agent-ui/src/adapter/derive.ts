// A read-only store computed from another (P5). For a host that hands view models to code outside
// React — the web app's `AgentSide` — with the same `subscribe` / `getSnapshot` pair.
//
// `select` runs again only when the source snapshot changed, and when the inputs it reads did not,
// the previous view is kept — so `useSyncExternalStore` sees the same object and nothing re-renders.
import type { ReadableStore } from '@ari/agent-client'

/**
 * `inputs` picks the parts of the source `select` depends on; while every one is `===` to last time,
 * the last view is returned. Without `inputs`, the view follows the whole snapshot.
 */
export function derive<S, V>(
  source: ReadableStore<S>,
  select: (snapshot: S) => V,
  inputs: (snapshot: S) => readonly unknown[] = (s) => [s],
): ReadableStore<V> {
  let lastSnapshot: S | undefined
  let lastInputs: readonly unknown[] | undefined
  let lastView: V
  const getSnapshot = (): V => {
    const snapshot = source.getSnapshot()
    if (lastInputs && snapshot === lastSnapshot) return lastView
    const now = inputs(snapshot)
    if (!lastInputs || now.length !== lastInputs.length || now.some((x, i) => x !== lastInputs![i])) {
      lastView = select(snapshot)
      lastInputs = now
    }
    lastSnapshot = snapshot
    return lastView
  }
  return { subscribe: source.subscribe, getSnapshot }
}

// ── the derived stores a screen needs ───────────────────────────────────────────────────────

import type { SessionState } from '@ari/agent-client'
import type { Translate } from '../i18n/I18n'
import type { SessionSummary } from '../types'
import { toConversationView, toSessionSummaries, type ConversationView } from './viewModels'

/** The session list as rows. Re-made only when the list, the prompts, the runners or the lost ones change. */
export function sessionSummaries(store: ReadableStore<SessionState>): ReadableStore<SessionSummary[]> {
  return derive(store, toSessionSummaries, (s) => [s.list, s.permissions, s.runners, s.lost])
}

/**
 * One conversation as the chat window draws it, or null while unknown. Re-made only when something
 * about *this* conversation changed — a token streamed into another one leaves it alone.
 */
export function conversationView(store: ReadableStore<SessionState>, id: string, t: Translate): ReadableStore<ConversationView | null> {
  return derive(
    store,
    (s) => toConversationView(s, id, t),
    (s) => [
      s.sessions.get(id),
      s.timelines.get(id),
      s.permissions.get(id),
      // Only this conversation's answers: a decision in another one must not re-make this view.
      sendStatesOf(s, id),
      s.awaitingReply.has(id),
      s.turnStartedAt.get(id),
      s.olderState.get(id),
      s.lost.has(id),
    ],
  )
}

function sendStatesOf(s: SessionState, id: string): string {
  const prefix = `${id}::`
  let out = ''
  for (const [key, state] of s.permissionSendStates) if (key.startsWith(prefix)) out += `${key}=${state};`
  return out
}
