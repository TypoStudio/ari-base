// A target that answers from a table and hands out whatever transport a test gives it — the
// `AgentTarget` the session and ask stores read, without an app window behind it.
import { RELAY_LOCAL_CAPABILITIES } from '../transport/fakeTransport'
import type { AgentCapabilities, AgentFeature, AgentFeatureSupport, AgentTransport } from '../transport/AgentTransport'
import type { AgentTarget } from './targetStore'

export class FakeTarget implements AgentTarget {
  private readonly listeners = new Set<() => void>()

  constructor(
    private current: AgentTransport | null,
    private caps: AgentCapabilities | null = RELAY_LOCAL_CAPABILITIES,
  ) {}

  subscribe(onChange: () => void): () => void {
    this.listeners.add(onChange)
    return () => void this.listeners.delete(onChange)
  }

  supports(feature: AgentFeature): AgentFeatureSupport {
    return this.caps?.features[feature] ?? 'unsupported'
  }

  transport(): AgentTransport | null {
    return this.caps ? this.current : null
  }

  /** What a refresh or a reattach does: a new transport and/or a new feature table, then a change. */
  change(next: { transport?: AgentTransport | null; capabilities?: AgentCapabilities | null }): void {
    if ('transport' in next) this.current = next.transport ?? null
    if ('capabilities' in next) this.caps = next.capabilities ?? null
    for (const listener of [...this.listeners]) listener()
  }
}
