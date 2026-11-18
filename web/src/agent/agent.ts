// What the screens need from the agent side — the one interface between this app and the agent
// connection. Two implementations: `fake.ts` (in memory, for development and tests) and `app.ts`
// (the adapter over @ari/agent-client's stores, still a stub). Shapes are @ari/agent-ui's view
// models, so the adapter maps store state to them and nothing else.
//
// Stores follow design §6.1: `subscribe` / `getSnapshot`, read with React's useSyncExternalStore.
// A snapshot is replaced, never mutated; `subscribe` and `getSnapshot` are called unbound. The same
// store object is returned for the same id, also for an id not known yet: its snapshot is null and
// fills in when the session appears (a page reloaded on /sessions/:id before the list arrives).
import type { ChatSessionView, ConversationContext, PermissionRequestView, RunnerOption, SessionSummary, TimelineItem } from '@ari/agent-ui'

export interface ReadableStore<T> {
  subscribe(onChange: () => void): () => void
  getSnapshot(): T
}

/** One conversation as the chat window draws it. */
export interface ConversationView {
  session: ChatSessionView
  items: readonly TimelineItem[]
  permissions: readonly PermissionRequestView[]
}

/** A registered runner and what probing it found (`runners.probe`). */
export interface RunnerStatus extends RunnerOption {
  state: 'probing' | 'ready' | 'missing' | 'error'
  version?: string
  detail?: string
}

/** `conversation.start` in protocol v2 (design §5.2). */
export interface StartConversation {
  /** The app object the conversation is about. Opaque to the runtime; shown as the title. */
  context?: ConversationContext
  /** Role instructions for this conversation only (design §5.4). */
  instructions?: string
  /** A first message; without one the conversation opens waiting for the user. */
  prompt?: string
}

/** A JSON Schema, the subset server/schema.js accepts. */
export type JsonSchema = Record<string, unknown>

/** A tool call the agent finished during a conversation (F5: agent → app). */
export interface ToolDone {
  sessionId: string
  name: string
  ok: boolean
  /** The result text, as far as the tool event carries it. */
  result?: string
}

export interface AgentSide {
  /** In one of the app's windows (true) or an ordinary browser (false). Fixed for the page's life. */
  readonly inApp: boolean
  readonly sessions: ReadableStore<readonly SessionSummary[]>
  conversation(id: string): ReadableStore<ConversationView | null>
  readonly runners: ReadableStore<readonly RunnerStatus[]>

  /** Starts a conversation and answers its session id. */
  start(args: StartConversation): Promise<string>
  send(sessionId: string, text: string): Promise<void>
  /** Stops the turn in progress; the session stays. */
  interrupt(sessionId: string): Promise<void>
  /** Ends the session. */
  end(sessionId: string): Promise<void>
  respond(sessionId: string, requestId: string, optionId: string, answers?: Record<string, string>): Promise<void>

  probeRunners(): Promise<void>
  /** One-off job with a structured answer (`agent.askJson`, design §5.4): resolves to JSON valid against `schema`. */
  askJson<T>(args: { prompt: string; schema: JsonSchema }): Promise<T>
  /** Calls `handler` whenever a tool named `name` finishes in any conversation. Returns the unsubscribe. */
  onToolDone(name: string, handler: (event: ToolDone) => void): () => void
  /** Opens the app's settings window (accounts and runners live there, design §6.2). */
  openSettings(): Promise<void>
}
