// The agent side for the screens below, and a hook to read one of its stores.
import { createContext, useContext, useSyncExternalStore, type ReactNode } from 'react'
import type { AgentSide, ReadableStore } from './agent'

const AgentContext = createContext<AgentSide | null>(null)

export function AgentProvider({ agent, children }: { agent: AgentSide; children: ReactNode }) {
  return <AgentContext.Provider value={agent}>{children}</AgentContext.Provider>
}

export function useAgent(): AgentSide {
  const agent = useContext(AgentContext)
  if (!agent) throw new Error('useAgent outside AgentProvider')
  return agent
}

export const useStore = <T,>(store: ReadableStore<T>): T => useSyncExternalStore(store.subscribe, store.getSnapshot)
