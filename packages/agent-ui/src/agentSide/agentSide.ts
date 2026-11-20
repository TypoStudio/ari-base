// What a screen needs from the agent side — the one interface between a screen and the agent
// connection, in this package's view models. Two consumers: the web app (`web/`) and the app's own
// bundled screens (P6), which is why it lives here and not in either of them. Two implementations:
// `createStoreAgent` (over @ari/agent-client's stores) and `createFakeAgent` (in memory, for tests
// and for clicking through in a plain browser, `@ari/agent-ui/fake`).
//
// Stores follow design §6.1: `subscribe` / `getSnapshot`, read with React's useSyncExternalStore.
// A snapshot is replaced, never mutated; `subscribe` and `getSnapshot` are called unbound. The same
// store object is returned for the same id, also for an id not known yet: its snapshot is null and
// fills in when the session appears (a page reloaded on /sessions/:id before the list arrives).
import type { AskAnswer, AskArgs, Candidate, ReadableStore, Transcript } from '@ari/agent-client'
import type { ConversationView, TargetView } from '../adapter/viewModels'
import type { ConversationContext, RunnerOption, SentAttachmentView, SessionSummary, WorkspaceFolderView } from '../types'

export type { AskAnswer, AskArgs, ReadableStore, Transcript, ConversationView, TargetView }

/** A registered runner and what probing this computer found (`runners.probe`). */
export interface RunnerStatus extends RunnerOption {
  state: 'probing' | 'ready' | 'missing' | 'error'
  version?: string
  detail?: string
}

/** `conversation.start` in protocol v2 (design §5.2), and the choices a screen makes for it. */
export interface StartConversation {
  /**
   * The conversation's id, for a screen that keeps one with its subject and comes back to it
   * (`newConversationId`). Absent: a new one. An id the app already has is not started again: the
   * call answers that conversation, as it is.
   */
  conversationId?: string
  /** The app object the conversation is about. Opaque to the runtime; shown as the title. */
  context?: ConversationContext
  /** Role instructions for this conversation only (design §5.4). */
  instructions?: string
  /** A first message; without one the conversation opens waiting for the user. */
  prompt?: string
  /** Absent: the session default, else the first registered runner. */
  runnerId?: string
  model?: string
  /** One of this origin's workspaces (`wks_…`). Absent: the app's default folder. */
  workspaceId?: string
  permissionMode?: string
}

/** Files staged with `stageFile`, sent with a prompt. */
export interface SendAttachments {
  /** The handles `stageFile` answered. */
  ids: string[]
  /** What the user's bubble shows for them. */
  shown?: SentAttachmentView[]
}

/** A JSON Schema, the subset server/base/schema.js accepts. */
export type JsonSchema = Record<string, unknown>

/** A call of one of the app's own tools that finished during a conversation (F5: agent → app). */
export interface ToolDone {
  sessionId: string
  /** The host's own tool name, on every runner. */
  name: string
  /** The app's tool host answered the call. */
  source?: 'host'
  ok: boolean
  /** The result text, as far as the tool event carries it. */
  result?: string
}

export interface AgentSide {
  /** In one of the app's windows (true) or an ordinary browser (false). Fixed for the page's life. */
  readonly inApp: boolean
  /** The connection to the app, for the status chip and the offline banner. */
  readonly target: ReadableStore<TargetView>
  /** Attach again now (the chip's "reconnect"). */
  reconnect(): Promise<void>

  readonly sessions: ReadableStore<readonly SessionSummary[]>
  conversation(id: string): ReadableStore<ConversationView | null>
  readonly runners: ReadableStore<readonly RunnerStatus[]>

  /** Starts a conversation and answers its session id. */
  start(args: StartConversation): Promise<string>
  send(sessionId: string, text: string, attachments?: SendAttachments): Promise<void>
  /** Stops the turn in progress; the session stays. */
  interrupt(sessionId: string): Promise<void>
  /** Ends the session. */
  end(sessionId: string): Promise<void>
  /** Restarts an ended session, optionally under another permission mode; the timeline continues. */
  resume(sessionId: string, permissionMode?: string): Promise<void>
  respond(sessionId: string, requestId: string, optionId: string, answers?: Record<string, string>): Promise<void>
  /** Puts the page of turns before the oldest one in front of the timeline. */
  loadOlder(sessionId: string): Promise<void>
  setModel(sessionId: string, model: string): Promise<void>
  /** `''` is the runner's default. */
  setEffort(sessionId: string, effort: string): Promise<void>
  /** In place where the protocol can (ACP); otherwise the session resumes under the mode. */
  setMode(sessionId: string, mode: string): Promise<void>
  authenticate(sessionId: string, methodId: string): Promise<void>
  /** Uploads one file into a conversation and answers its handle for `send`. */
  stageFile(sessionId: string, file: File, onProgress?: (sent: number, total: number) => void): Promise<string>
  /** This origin's workspaces, for a folder picker. */
  listWorkspaces(): Promise<WorkspaceFolderView[]>

  /** Probes this computer again; answers what it found (`runners.probe`). */
  probeRunners(): Promise<readonly Candidate[]>
  /**
   * One question, no tools, no conversation (`agent.ask`, design §5.4). Without `runnerId` the app
   * picks its role default and refuses with `runner_required` when it has none.
   */
  ask(args: AskArgs): Promise<AskAnswer>
  /**
   * A conversation's turns, oldest first, the newest `maxTurns` (500) of them (`agent.transcript`,
   * design §5.4): text and tool calls with whether each succeeded, never a tool's result text.
   */
  transcript(conversationId: string, options?: { maxTurns?: number }): Promise<Transcript>
  /** One-off job with a structured answer (`agent.askJson`, design §5.4): resolves to JSON valid against `schema`. */
  askJson<T>(args: { prompt: string; schema: JsonSchema }): Promise<T>
  /**
   * Calls `handler` whenever the app's tool `name` finishes in any conversation — a call the tool
   * host answered (`source: "host"`), never a runner's own tool of the same name. Returns the unsubscribe.
   */
  onToolDone(name: string, handler: (event: ToolDone) => void): () => void
  /** Opens the app's settings window (accounts and runners live there, design §6.2). */
  openSettings(): Promise<void>
  /** Lets go of the connection: poll loops, timers, listeners. For a screen that goes away. */
  dispose(): void
}
