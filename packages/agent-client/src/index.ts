// @ari/agent-client — the agent connection (protocol v2 over the app's loopback) and the stores the
// screens read (design §6.1). Framework-free: no Vue, no React. Every store has `subscribe` and
// `getSnapshot`.

// The transport contract, its implementation and its errors.
export * from './transport/index'
export { RelayError, type RelayFailureCode } from './relay/client'
export { RelayCommandRejectedError } from './relay/transportShared'
export { APP_WINDOW_REASONS, AppWindowError, enrollAppWindow, retryAppWindow, type AppWindowReason, type AppWindowStatus, type Invoke } from './relay/appWindow'
export type { PairedDevice } from './relay/pairing'
export { PROTOCOL_VERSION, isFeatureEvent, type FeatureCommand, type FeatureEvent, type RelayMaskedRunner } from './relay/protocol'

// The stores.
export { Store, type ReadableStore } from './stores/store'
export { TargetStore, createTargetStore, type AgentTarget, type TargetMetrics, type TargetState, type TargetStatus, type TargetStoreDeps } from './stores/targetStore'
export {
  SessionStore,
  createSessionStore,
  asksDuringRun,
  isResumable,
  isConversationGone,
  rejectionCodeOf,
  type OlderState,
  type SessionState,
  type ToolFinished,
} from './stores/sessionStore'
export { normalizeEvent, itemsOf, MAX_ITEMS, type SessionItem, type SentAttachment } from './stores/timeline'
export { AskStore, createAskStore, type AskArgs, type AskState } from './stores/askStore'
export { NotifyStore, createNotifyStore, type AgentNotifySource, type AgentToast, type NotifyState, type NotifyStoreDeps } from './stores/notifyStore'

// One-off jobs with a structured answer (design §5.4).
export { askJson, parseAnswer, AskJsonError, type AskJsonResult } from './ask/askJson'
export { schemaProblem, validate, type JsonSchema } from './ask/schema'
export {
  reduceTranscript,
  transcript,
  DEFAULT_MAX_TURNS,
  type Transcript,
  type TranscriptToolCall,
  type TranscriptTurn,
} from './ask/transcript'
