// Thin React hooks over the @ari/agent-client stores (design §6.2): `useSyncExternalStore` plus the
// view-model mapping, so a screen is "hook + component".
//
//   const sessions = useSessions(sessionStore)              → <SessionList sessions={sessions} … />
//   const view = useConversation(sessionStore, id)          → <AgentChatWindow {...view} … />
//   const target = useTarget(targetStore)                   → <TargetStatusChip {...target} … />
//   const { askJson, pending } = useAsk(askStore)
//   const toasts = useToasts(notifyStore)                   → <Toasts toasts={toasts} … />
import { useCallback, useMemo, useSyncExternalStore } from 'react'
import type { AskAnswer, AskArgs, AskStore, JsonSchema, NotifyStore, ReadableStore, SessionStore, TargetStore } from '@ari/agent-client'
import { useT } from '../i18n/I18n'
import type { RunnerOption, SessionSummary, ToastView } from '../types'
import { conversationView } from './derive'
import { toRunnerOptions, toSessionSummaries, toTargetView, toToastViews, type ConversationView, type TargetView } from './viewModels'

/** Any store's current snapshot. */
export function useStoreSnapshot<T>(store: ReadableStore<T>): T {
  return useSyncExternalStore(store.subscribe, store.getSnapshot)
}

export function useSessions(store: SessionStore): SessionSummary[] {
  const state = useStoreSnapshot(store)
  return useMemo(() => toSessionSummaries(state), [state.list, state.permissions, state.runners])
}

export function useRunnerOptions(store: SessionStore): RunnerOption[] {
  const state = useStoreSnapshot(store)
  return useMemo(() => toRunnerOptions(state), [state.runners, state.sessionRunners])
}

export function useConversation(store: SessionStore, id: string): ConversationView | null {
  const t = useT()
  const derived = useMemo(() => conversationView(store, id, t), [store, id, t])
  return useStoreSnapshot(derived)
}

export function useTarget(store: TargetStore): TargetView & { offline: boolean; reconnect: () => Promise<void> } {
  const state = useStoreSnapshot(store)
  const reconnect = useCallback(() => store.reattach(), [store])
  return useMemo(() => ({ ...toTargetView(state), offline: store.offline, reconnect }), [state, store, reconnect])
}

export function useAsk(store: AskStore): {
  pending: number
  error: string | null
  ask: (args: AskArgs) => Promise<AskAnswer>
  askJson: <T>(args: AskArgs & { schema: JsonSchema }) => Promise<T>
} {
  const state = useStoreSnapshot(store)
  const ask = useCallback((args: AskArgs) => store.ask(args), [store])
  const askJson = useCallback(<T,>(args: AskArgs & { schema: JsonSchema }) => store.askJson<T>(args).then((r) => r.value), [store])
  return { pending: state.pending, error: state.error, ask, askJson }
}

export function useToasts(store: NotifyStore): { toasts: ToastView[]; onOpen: (id: string) => void; onDismiss: (id: string) => void } {
  const state = useStoreSnapshot(store)
  const toasts = useMemo(() => toToastViews(state), [state])
  const onOpen = useCallback(
    (id: string) => {
      const toast = store.getSnapshot().toasts.find((x) => x.id === id)
      store.dismiss(id)
      toast?.action?.()
    },
    [store],
  )
  const onDismiss = useCallback((id: string) => store.dismiss(id), [store])
  return { toasts, onOpen, onDismiss }
}
