// Entry point for the agent transport layer — a plain barrel.
//
// Which transport is live is the target store's choice (design §6.1, P5); nothing here picks one.

export * from './AgentTransport'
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
