// The agent side a screen talks to (P5): the interface, and the implementation over the stores.
// The in-memory one is `@ari/agent-ui/fake`, kept out of this entry so a default build never carries it.
export * from './agentSide'
export { createStoreAgent, runnerStatuses, toolNamed, type StoreAgentDeps, type StoreAgentTarget } from './storeAgent'
