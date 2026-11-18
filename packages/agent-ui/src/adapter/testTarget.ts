// A target for the adapter tests: `FakeTarget` plus the snapshot and the two actions the agent side
// reads. Lives outside a `.test.ts` file because three test files use it.
import { FakeTarget } from '@ari/agent-client/testing'
import type { AgentTransport, TargetState } from '@ari/agent-client'

export class TestTarget extends FakeTarget {
  state: TargetState = {
    appWindow: 'yes',
    appWindowReason: null,
    pairing: null,
    capabilities: null,
    reachable: true,
    needsReauth: false,
    checked: true,
    status: 'direct',
    metrics: null,
  }
  reattached = 0
  constructor(transport: AgentTransport | null) {
    super(transport)
  }
  readonly getSnapshot = () => this.state
  refresh = async () => {}
  reattach = async () => {
    this.reattached++
  }
}
