// Entry point for the agent transport layer.
//
// The implementation is chosen by the execution target the user picked, not by the environment:
// `agentTargetStore` owns that choice (RLY-2-9) and builds the transport for it. This file stays
// the one import site so nothing downstream has to know which target is live.

import { useAgentTargetStore } from '@/stores/agentTargetStore'
import type { AgentTransport } from './AgentTransport'

export * from './AgentTransport'
export { TauriAgentTransport, TAURI_CAPABILITIES } from './TauriAgentTransport'
export {
  LocalRelayTransport,
  AgentFeatureUnsupportedError,
  RelayCommandRejectedError,
} from './LocalRelayTransport'

/** No execution target is reachable. Typed so callers can tell it from a command failure. */
export class AgentTransportUnavailableError extends Error {
  readonly code = 'AGENT_TRANSPORT_UNAVAILABLE'

  constructor(message = 'agent.target.noTarget') {
    super(message)
    this.name = 'AgentTransportUnavailableError'
  }
}

/**
 * The transport for the current execution target. Throws when there is none — the server-model
 * quick chat is a target with no transport, and an unpaired browser has none at all.
 */
export function getAgentTransport(): AgentTransport {
  const transport = useAgentTargetStore().transport()
  if (!transport) throw new AgentTransportUnavailableError()
  return transport
}
