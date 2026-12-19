// The contract the agent connection is reached through.
//
// One implementation today, `LocalRelayTransport` (the app on this computer, over the loopback or an
// app window's IPC), and `FakeAgentTransport` for screen tests. The source app's other two — the
// desktop shell's Tauri IPC (protocol v0) and the server relay — are gone (design §6.1, Q9).
//
// Two rules hold the shape of this file:
//   1. Methods are domain verbs, never command names. A generic `invoke(command, args)` passthrough
//      would put arbitrary local execution one network hop away from the page.
//   2. Every argument and return value is a named type exported from here.

import type {
  HistoryCursor,
  ModelPrice,
  RelayRoleChoice as RoleChoice,
  RelayRoleDefaults as RoleDefaults,
  RunnerBilling,
  RunnerOneshotForm,
  RunnerToolSupport,
  TurnUsage,
} from '../relay/protocol'
import type { TurnPage } from '../ask/transcript'
import { b64 } from '../relay/crypto/keys'

export type { HistoryCursor, ModelPrice, RoleChoice, RoleDefaults, RunnerBilling, RunnerOneshotForm, RunnerToolSupport, TurnPage, TurnUsage }

// ── Group 1: capabilities ────────────────────────────────────────────────────

/**
 * One row of the app's feature table (`protocol/fixtures/capabilities/capabilities.json`, README §8).
 * The app answers for each whether the page can drive it (`direct`), whether it needs a confirmation
 * on this computer (`native`), or whether this build cannot do it (`unsupported`). A row the app does
 * not send counts as `unsupported`: a module that comes back later (`jobs`, `git`) adds its row.
 */
export type AgentFeature =
  | 'session'
  /** Removing a conversation and its transcript (`conversation.remove`). */
  | 'sessionDelete'
  | 'runners'
  | 'runnerSecrets'
  /**
   * Asking this computer what agent CLIs and local model servers it has (`runners.probe`). Split from
   * `runners` because "may I choose one" and "may I ask what is installed" are different questions.
   */
  | 'runnerDiscovery'
  /** Asking a runner one question and getting its answer (`runners.ask`). */
  | 'runnerAsk'
  /** The origin's workspaces (`workspace.*`). */
  | 'workspaces'
  /** App-wide session defaults — idle timeout, MCP connection, default runner. */
  | 'settings'
  | 'folderPick'
  | 'attachments'
  | 'filePick'
  /**
   * Whether `StartSessionArgs.instructions` is applied to the runner. `direct` from P4; a P3 app
   * stores them sealed and answers `unsupported` (README §3.2).
   */
  | 'instructions'
  /** P4 — conversations get the app's tool host through its gate (README §3.2, §8). */
  | 'tools'
  /** P4 — account management. `native`: only the app's own settings window signs in or removes one. */
  | 'accounts'

export type AgentFeatureSupport = 'direct' | 'native' | 'unsupported'

export interface AgentCapabilities {
  /** Protocol versions the target speaks (`GET /v1/capabilities`). */
  protocolVersions: number[]
  features: Record<AgentFeature, AgentFeatureSupport>
}

// ── Group 2: runner / project metadata ───────────────────────────────────────

export type CliType =
  | 'claude'
  | 'codex'
  | 'gemini'
  | 'antigravity'
  | 'cursor-agent'
  | 'aider'
  | 'q'
  | 'goose'
  | 'plandex'
  | 'openhands'
  | 'gptme'
  | 'continue'
  | 'opencode'
  | 'qwen'
  | 'cline'
  | 'copilot'
  | 'hermes'
  | 'droid'
  | 'omp'
  | 'pool'
  | 'dsh'
  | 'openclaw'
  | 'pi'
  | 'custom'

export type HttpType =
  | 'ollama'
  | 'lmstudio'
  | 'llamacpp'
  | 'jan'
  | 'localai'
  | 'vllm'
  | 'llamafile'
  | 'koboldcpp'
  | 'mlx-lm'
  | 'oobabooga'
  | 'openai-compat'
  | 'anthropic'

export interface NativeSessionSpec {
  initArgs: string[]
  resumeArgs: string[]
  sessionIdJsonPath?: string
  resultJsonPath?: string
}

export interface CliRunner extends RunnerAccount {
  kind: 'cli'
  id: string
  type: CliType
  name: string
  binary: string
  argsTemplate: string[]
  stdinMode: 'stdin' | 'arg'
  models: string[]
  cwdRequired: boolean
  /** Child process environment variables at runtime. e.g. { ANTHROPIC_API_KEY: '...', PATH: '/opt/homebrew/bin:...' } */
  env?: Record<string, string>
  /** Native session config — when present, resumes via --resume-style args instead of retransmitting the transcript. */
  nativeSession?: NativeSessionSpec
  /**
   * A credential is configured on the target computer — never which one (RLY-3-1).
   *
   * Set by the relay transport. Stated rather than inferred from `env` so a form can draw the
   * credential field as filled the same way for every transport (README §3.2).
   */
  hasApiKey?: boolean
  /** How many environment variables are set, without saying which. Same reason as `hasApiKey`. */
  envCount?: number
  /** Thinking effort a new conversation on this runner starts at (IST-111). Absent = CLI default. */
  defaultEffort?: string
  /** Permission mode a new conversation starts in when none is picked (IST-111). Absent = CLI default. */
  defaultMode?: string
  defaultModel?: string
  /** Resident-session protocol, as the target computer reports it — decides which efforts apply. */
  protocol?: SessionProtocol | null
}

/**
 * P4 — what the app says about a runner as an account (README §3.2 러너). Read-only: the app
 * derives every field, and a P3 app sends none of them.
 */
export interface RunnerAccount {
  defaultMode?: string
  defaultModel?: string
  /** Who pays for its turns. */
  billing?: RunnerBilling
  /** The app made and owns its configuration directory; only this computer's settings window changes it. */
  managed?: boolean
  /** Its sign-in was checked. Absent when it was not or cannot be. */
  signedIn?: boolean
  /** It reported a usage limit and no turn has succeeded since. */
  limited?: boolean
  /** Whether its conversations get the app's tools. */
  tools?: RunnerToolSupport
  /** How a CLI runner without a resident session is launched. */
  oneshot?: RunnerOneshotForm
  /** Its prompt can only be a command-line argument, readable by every user of that computer (S-36). */
  promptInArgv?: boolean
  /** Usable for `agent.ask`. */
  ask?: boolean
  /** The stored prices by model. Absent when the app did not say — not the same as none (`{}`). */
  prices?: Record<string, ModelPrice>
  /** The name a person is shown for a model whose stored name is a made-up alias, by model. */
  modelLabels?: Record<string, string>
}

export interface HttpRunner extends RunnerAccount {
  kind: 'http'
  id: string
  type: HttpType
  name: string
  baseUrl: string
  apiKey?: string
  models: string[]
  /** A credential is configured on the target computer — never which one. See `CliRunner`. */
  hasApiKey?: boolean
  /**
   * P4, sent by `addRunner`/`updateRunner` only: tools for an OpenAI-compatible server the app
   * cannot probe. Absent keeps what is stored; the answer says the result as `tools`.
   */
  toolsSwitch?: 'on' | 'off'
  /** P4, sent only: the output ceiling of one model request. Absent keeps what is stored. */
  maxOutputTokens?: number
}

export type Runner = CliRunner | HttpRunner

export interface CliCandidate {
  kind: 'cli'
  type: CliType
  displayName: string
  binaryPath: string
  versionOutput?: string
}

export interface HttpCandidate {
  kind: 'http'
  type: HttpType
  displayName: string
  baseUrl: string
  models: string[]
  /** Found, but it answers only that it wants a key: added with one, not adopted as is. */
  needsKey?: boolean
}

export type Candidate = CliCandidate | HttpCandidate

/**
 * One of this origin's workspaces (`workspace.list`, README §3.2 and §8) — a folder the user chose on
 * this computer under a `key` the page named. Addressed by `workspaceId`; `root` is the folder itself,
 * sent only to a screen on this computer, and `hasRoot` is what every asker is told.
 */
export interface WorkspaceFolder {
  workspaceId: string
  /** The page's own name for it, `^[A-Za-z0-9][A-Za-z0-9._:/-]{0,127}$`. */
  key: string
  hasRoot: boolean
  /** Only for a screen on this computer. Absent means "not this page's to see", not "not set". */
  root?: string
  defaultRunnerId?: string
  defaultModel?: string
  defaultEffort?: string
  /** The stored extra instructions. Like `root`, only for a screen on this computer: absent is "none, or not told". */
  extraPrompt?: string
  registeredAt?: string
}

/** What `setWorkspaceDefaults` may change. An absent field is left as stored; `''` clears it. */
export interface WorkspaceDefaults {
  defaultRunnerId?: string
  defaultModel?: string
  extraPrompt?: string
  defaultEffort?: string
}

export interface TestResult {
  ok: boolean
  detail: string
}

export interface SessionSettings {
  /** Minutes of inactivity after which an idle live session is terminated. 0 = never. */
  idleTimeoutMin: number
  /** Give the agent this app's MCP server, so it can read and update issues and documents. */
  connectMcp: boolean
  /**
   * Where a session runs when the caller has no project folder to give. Empty means the app's own
   * scratch directory — a conversation's tools run on the server, so it needs no file access.
   */
  defaultCwd?: string
  /**
   * The runner every agent entry point reaches for first. Unset means "whichever is listed
   * first" — the order runners happen to sit in, which nobody chose.
   */
  defaultRunnerId?: string
  /**
   * Read-only (RLY-3-8). Whether the target computer actually holds a credential it can build an
   * MCP config from, which is a different question from `connectMcp` — that one is "should a
   * session be given issue tools", this one is "can it be". `undefined` on a transport that does
   * not answer it; a relay target always does.
   *
   * Never sent back: a browser cannot grant the target computer a credential, and `settings.put`
   * has no such field.
   */
  readonly mcpConfigured?: boolean
  /**
   * P4 — which runner each role uses: `chat` is what a picker pre-selects, `work` answers an
   * `agent.ask` that names none. Absent on a `setSessionSettings` keeps what is stored.
   */
  roles?: RoleDefaults
}

/** Runners that can hold a resident session, with the wire protocol each speaks. */
export interface SessionRunner {
  runnerId: string
  protocol: SessionProtocol
}

// ── Group 3: conversation / job queries ──────────────────────────────────────

export type SessionStatus = 'starting' | 'idle' | 'running' | 'exited' | 'failed'

/**
 * Wire protocol of a resident session.
 * - `stream-json`: Claude Code's own. Permissions are fixed at launch; a call the session
 *   is not allowed to make is denied outright and merely reported afterwards.
 * - `acp`: Agent Client Protocol. The agent asks before a sensitive call and waits.
 * - `app-server`: Codex's own JSON-RPC server. Asks the same way ACP does.
 */
export type SessionProtocol = 'stream-json' | 'acp' | 'app-server'

/** A permission mode as named by the agent (ACP reports these when the session opens). */
export interface SessionMode {
  id: string
  name: string
  description?: string
}

/** A way to sign in, as advertised by the agent during initialization. */
export interface AuthMethod {
  id: string
  name: string
  description?: string
}

export interface AgentSession {
  id: string
  runnerId: string
  model: string
  /** The workspace it runs in. Absent: the app's default folder. Never a path. */
  workspaceId?: string
  status: SessionStatus
  createdAt: number
  /** Epoch ms of the last prompt or event. */
  lastActivityAt: number
  /** What the session is called in lists: `start.title`, else `context.title` (the app decides). */
  title?: string
  /** What `startSession` said the conversation is about, returned unchanged by the app. */
  context?: ConversationContext
  /** Origin of the server this session was started against. Absent on records written before
   *  the desktop started stamping it. See `onThisServer`. */
  server?: string | null
  pid?: number
  /** CLI-side session id — pass as resumeSessionId to reattach after an app restart. */
  nativeSessionId?: string
  /** The next prompt restarts an ended session by itself (a relay app's `session_for_prompt`), so
   *  the composer stays usable after the session ends. The relay never hands the browser a
   *  `nativeSessionId`, so `isResumable` alone would leave its ended sessions a dead end. */
  revivesOnPrompt?: boolean
  /** `--permission-mode` the child runs with. Empty/absent means the CLI default. */
  permissionMode?: string
  /** Thinking effort picked in the composer (IST-111). Empty/absent means the runner's default. */
  effort?: string
  /** Wire protocol this session speaks — decides which controls apply. */
  protocol?: SessionProtocol
  /** Sign-in methods the agent offers. Present only once it reports that authentication
   *  is required, so a non-empty list is what tells the UI to prompt for sign-in. */
  authMethods?: AuthMethod[]
  /** Permission modes named by the agent itself (ACP). Empty for launch-flag protocols,
   *  which use the fixed PERMISSION_MODES list instead. */
  modes?: SessionMode[]
  /** Input tokens the last turn carried — how full the context is. */
  contextTokens?: number
  /** The model's context window. */
  contextWindow?: number
  error?: string
  log?: string
}

/** A conversation the CLI already stored on disk, outside of this app. */
export interface CliSession {
  sessionId: string
  title?: string
  modifiedAt: number
}

// ── Group 4: message / control commands ──────────────────────────────────────

/**
 * What a conversation is about, in the terms of the product built on this app — an issue, a
 * document, an order (`conversation.start.context`, design §5.2). The app does not interpret it.
 */
export interface ConversationContext {
  kind: string
  id: string
  title?: string
  meta?: Record<string, unknown>
}

export interface StartSessionArgs {
  /**
   * The conversation's id, for a caller that keeps one with its subject and comes back to it
   * (`newConversationId`). Absent: a new one. The app refuses an id it already has (`scope`).
   */
  conversationId?: string
  runnerId: string
  model?: string
  /** Label for lists. Left out, the app uses `context.title`. */
  title?: string
  /** What the conversation is about. Opaque to the app; returned on the snapshot and the list. */
  context?: ConversationContext
  /** Role instructions for this conversation only (design §5.4). Applied from P4 — see `instructions`. */
  instructions?: string
  /** One of this origin's workspaces. Absent: the app's default folder. */
  workspaceId?: string
  resumeSessionId?: string
  permissionMode?: string
  /** Start without the MCP servers the runner's own config registers. */
  isolated?: boolean
}

// ── Group 5: permission responses ────────────────────────────────────────────

/** One choice offered for a permission request. `kind` is allow_always | allow_once | reject_once. */
export interface PermissionOption {
  optionId: string
  name: string
  kind?: string
}

/** One question in an AskUserQuestion call. */
export interface AgentQuestion {
  question: string
  header?: string
  multiSelect?: boolean
  options?: Array<{ label: string; description?: string }>
}

/**
 * The agent asking to run a tool, blocked until answered (ACP only).
 * `requestId` is the agent's own JSON-RPC id and must be echoed back verbatim.
 */
export interface PermissionRequest {
  sessionId: string
  requestId: unknown
  params: {
    options?: PermissionOption[]
    toolCall?: {
      title?: string
      kind?: string
      content?: Array<Record<string, unknown>>
      locations?: Array<{ path?: string }>
    }
    /** Name of the tool the agent wants to run. Present on the stream-json transport. */
    toolName?: string
    /** The call's arguments, sent back with the answer written into them. */
    input?: Record<string, unknown>
    /** Present when the agent is asking the user something rather than for permission. */
    questions?: AgentQuestion[]
    /**
     * The decision belongs to the target computer's own dialog and cannot be given from here
     * (RLY-4-7, design §8's last line).
     *
     * Set by the relay transports from `permission.requested.native`. The desktop shell never sets
     * it: there the browser *is* the target computer, and its native confirmations are separate
     * dialogs rather than entries in this list.
     */
    native?: boolean
    /**
     * When the prompt stops being answerable (`permission.requested.expiresAtMs`).
     *
     * Relay-only, and it matters most over the relay: an envelope that crossed a server can arrive
     * after its own expiry, and a box offering buttons that will be refused with
     * `permission_expired` is worse than one that says so.
     */
    expiresAtMs?: number
  }
}

/** The answer to one blocked request. */
export interface PermissionAnswer {
  sessionId: string
  /** Echoed back verbatim — it is the agent's own JSON-RPC id. */
  requestId: unknown
  optionId: string
  /** Maps each question to the chosen label(s). Only AskUserQuestion requests carry it. */
  answers: Record<string, string> | null
}

// ── Group 8: event subscription ──────────────────────────────────────────────

/** One raw runner event, normalized by the consumer into a timeline entry. */
export interface SessionStreamEvent {
  sessionId?: string
  event?: Record<string, unknown>
  server?: string | null
}

export type SessionPermissionEvent = PermissionRequest & { server?: string | null }

export interface SessionPermissionResolvedEvent {
  sessionId?: string
  requestId?: unknown
  server?: string | null
}

/** The event streams a target publishes, and what each one carries. */
export interface AgentEventMap {
  'session/update': AgentSession
  'session/event': SessionStreamEvent
  'session/permission': SessionPermissionEvent
  'session/permission-resolved': SessionPermissionResolvedEvent
}

/** `runners.ask` (RLY-5-106, P4 plan §4.1) — `agent.ask` on the wire. */
export interface RunnerAskArgs {
  /**
   * Absent: the app picks — role `work`, else `chat`, else the session default — and refuses with
   * `runner_required` when it has none. The page does not guess a runner for it.
   */
  runnerId?: string
  /** Empty or absent: the runner's own default. */
  model?: string
  prompt: string
  /** Handles `stageDroppedFile` returned, uploaded without a conversation. */
  attachmentIds?: string[]
  /** How hard to think (RLY-5-112). Absent: the runner's own default. */
  effort?: 'low' | 'medium' | 'high'
}

/** What `runners.ask` answers (README §3.2 러너). */
export interface AskAnswer {
  text: string
  /** The app cut the answer at 1 MiB. */
  truncated?: boolean
  /** What the runner reported for this one request. */
  usage?: TurnUsage
}

export type AgentEventChannel = keyof AgentEventMap

/** A payload is nullable because it arrives untrusted from outside the webview. */
export type AgentEventHandler<C extends AgentEventChannel> = (
  event: AgentEventMap[C] | null,
) => void

export type Unsubscribe = () => void

/**
 * What a caller can say about a file it is handing over (RLY-3-5).
 *
 * All three are optional because the Tauri target needs none of them: it stages the bytes into its
 * own directory and hands back a path, in one round trip that nothing can report progress on. The
 * relay uploads in 256 KiB chunks to a named conversation, and a 20 MB screenshot on a slow
 * machine is long enough that a chip with no progress reads as a hang.
 */
export interface StageOptions {
  /** Media type of the dropped file. Guessed from the name when absent. */
  mime?: string
  /** Which conversation the file belongs to. The composer's own bucket when absent. */
  conversationId?: string
  /** Called after each chunk lands, with bytes accepted so far and the total. */
  onProgress?: (sent: number, total: number) => void
}

// ── The contract ─────────────────────────────────────────────────────────────

export interface AgentTransport {
  /**
   * An answered permission prompt stays on screen until the target says it was decided (RLY-4-7).
   *
   * `respondPermission` resolving means the answer was delivered and accepted — not that the prompt
   * is settled, and design §8 keeps those apart ("서버의 일반 전달 확인만으로 실행 성공이나 도구 승인을
   * 표시하지 않는다"). On a transport that says `true` here, the box is closed by
   * `permission.decided` arriving on the event stream and by nothing else, which is also what closes
   * it in the *other* tabs. Absent or `false` keeps the old behaviour: the shell answers the prompt
   * in-process, there is no stream to hear back from, and the caller closes the box itself.
   */
  readonly decidesPermissionsOnStream?: boolean

  // 1. Capabilities — what this target can be asked for at all.
  capabilities(): Promise<AgentCapabilities>

  // 2. Runner / workspace metadata (runners, workspaces, session defaults).
  probeRunners(): Promise<Candidate[]>
  listRunners(): Promise<Runner[]>
  addRunner(runner: Runner): Promise<Runner>
  updateRunner(id: string, runner: Runner): Promise<Runner>
  removeRunner(id: string): Promise<void>
  testRunner(id: string): Promise<TestResult>
  /**
   * What models this runner can be asked for, discovered by asking it (RLY-5-74).
   *
   * An **empty list is an answer**: it means nothing could be asked — an HTTP runner (whose models
   * come from its endpoint, through `probeRunners`) or a CLI that has no way to enumerate them. Only
   * codex does, through its app-server's `model/list`. A target with no command for this throws
   * `AgentFeatureUnsupportedError`, which is a different thing again and the caller may ignore.
   */
  listRunnerModels(id: string): Promise<string[]>
  /** `agent.ask`: one question, no tools, no conversation (`runners.ask`). See `RunnerAskArgs`. */
  ask(args: RunnerAskArgs): Promise<AskAnswer>
  listSessionRunners(): Promise<SessionRunner[]>
  /** `workspace.list` — this origin's workspaces (README §3.2). */
  listWorkspaces(): Promise<WorkspaceFolder[]>
  /**
   * `workspace.register-root { key }` — asks **this computer** to open its folder chooser for the
   * workspace named `key`, creating it on first use and replacing its root after (README §3.2). The
   * chosen path never travels to the page except as `root` to a screen on this computer. A cancelled
   * or unshowable dialog is `native_confirm_required`.
   */
  registerWorkspaceRoot(key: string): Promise<WorkspaceFolder>
  /** `workspace.set-defaults`. An absent field is left as stored; `''` clears it. */
  setWorkspaceDefaults(workspaceId: string, defaults: WorkspaceDefaults): Promise<WorkspaceFolder>
  /** `workspace.remove`. */
  removeWorkspace(workspaceId: string): Promise<void>
  /** Native folder picker. Resolves to null when the user cancels, which is not an error. */
  pickFolder(title?: string): Promise<string | null>
  /**
   * The default working folder, chosen in the **target computer's** folder dialog (RLY-5-122).
   *
   * `setSessionSettings` cannot carry it — it is an absolute path (design §5) — so this is its road,
   * like `registerWorkspaceRoot` is for a workspace's folder. `clear` goes back
   * to the app's own folder without a dialog. The answer is the settings as `getSessionSettings`
   * reads them; `defaultCwd` holds the path only when this browser is on that computer. A cancelled
   * dialog is `native_confirm_required`.
   *
   * Optional: a shell that owns the disk picks with `pickFolder` and saves the path itself.
   */
  pickDefaultCwd?(opts?: { clear?: boolean }): Promise<SessionSettings>
  getSessionSettings(): Promise<SessionSettings>
  setSessionSettings(settings: SessionSettings): Promise<SessionSettings>

  // 3. Conversation queries — state that already exists on the target.
  listSessions(): Promise<AgentSession[]>
  readSessionTranscript(sessionId: string, maxBytes: number): Promise<string>
  /**
   * The part of the transcript just before what was last read, one page, as NDJSON (IST-26).
   * `more: false` once the start is reached. Optional: a transport without it shows only what
   * `readSessionTranscript` returned.
   */
  readOlderTranscript?(sessionId: string): Promise<{ text: string; more: boolean }>
  /**
   * The read routes as turns, for `agent.transcript` (P4 plan §4.3): the snapshot's without
   * `before`, else the history page that ends at `before`. A read only — it follows nothing.
   */
  readTurns(sessionId: string, before?: HistoryCursor): Promise<TurnPage>
  /** `workspace.cli-sessions` — the conversations the CLI already has on disk for one workspace. */
  listCliSessions(workspaceId: string, limit: number): Promise<CliSession[]>
  listPendingPermissions(sessionId: string): Promise<PermissionRequest[]>

  // 4. Message / control commands — everything that moves a conversation forward.
  startSession(args: StartSessionArgs): Promise<AgentSession>
  /**
   * `attachmentIds` are what `stageDroppedFile`/`pickFiles` returned (RLY-3-5). The app resolves
   * them to files on its side; the caller never holds a path.
   */
  sendPrompt(sessionId: string, prompt: string, attachmentIds?: string[]): Promise<void>
  interruptSession(sessionId: string): Promise<void>
  stopSession(sessionId: string): Promise<void>
  removeSession(sessionId: string): Promise<void>
  resumeSession(sessionId: string, permissionMode?: string): Promise<AgentSession>
  setSessionModel(sessionId: string, model: string): Promise<void>
  setSessionMode(sessionId: string, modeId: string): Promise<void>
  /** IST-111. `''` returns to the runner's default. */
  setSessionEffort(sessionId: string, effort: string): Promise<void>
  authenticateSession(sessionId: string, methodId: string): Promise<void>

  // 5. Permission responses — the one call that unblocks a waiting agent.
  respondPermission(answer: PermissionAnswer): Promise<void>

  // 7. Attachments. The strings these return and take are **opaque handles** (`att_` ids), not
  //    paths (RLY-3-5).
  pickFiles(title?: string, conversationId?: string): Promise<string[]>
  stageDroppedFile(name: string, data: string, options?: StageOptions): Promise<string>
  readAttachmentPreview(handle: string): Promise<string | null>

  // 8. Event subscription. `conversationId` narrows the stream to one conversation; null takes
  //    every conversation the target has, which is what the stores want.
  subscribe<C extends AgentEventChannel>(
    channel: C,
    conversationId: string | null,
    handler: AgentEventHandler<C>,
  ): Promise<Unsubscribe>
}

/**
 * A conversation id made by the page (README §1: `conv_` + 22 base64url characters). The page
 * proposes the id and the app confirms it, so a screen can make one before the conversation
 * exists, keep it with what the conversation is about, and start under it later.
 */
export function newConversationId(): string {
  return `conv_${b64(crypto.getRandomValues(new Uint8Array(16)))}`
}
