// AgentTransport over the agent connection to the app on this computer (RLY-2-9) — the loopback, or an
// app window's IPC road to it (`relay/appWindow.ts`). Same sealed frames either way.
//
// Every method here is one of the inner commands of protocol/README.md §3.2, or one of the read routes
// of §8. The map, in the order of the contract:
//
//   startSession            conversation.start          sendPrompt        conversation.prompt
//   interruptSession        conversation.interrupt      stopSession       conversation.stop
//   resumeSession           conversation.resume         setSessionModel   conversation.set-model
//   setSessionMode          conversation.set-mode       respondPermission permission.respond
//   listWorkspaces          workspace.list              registerWorkspaceRoot workspace.register-root
//   setWorkspaceDefaults    workspace.set-defaults      removeWorkspace   workspace.remove
//   listRunners             runners.list                capabilities()    GET /v1/capabilities
//   probeRunners            runners.probe               testRunner        runners.test
//   addRunner               runners.add                 updateRunner      runners.update
//   removeRunner            runners.remove              getSessionSettings settings.get
//   setSessionSettings      settings.put
//   listSessions            GET /v1/conversations
//   readSessionTranscript   GET /v1/conversations/:id ({ snapshot, cursor })
//   subscribe               GET /v1/conversations/:id/events?after=<seq>  (poll.ts)
//
// The `GET` routes answer a result object, not an event — README §8, and `RelayClient` is where
// those bodies are opened and typed. Nothing here reads a raw sealed body.
//
// **What is missing throws.** Design §3's last paragraph: "네이티브 폴더 선택처럼 물리적으로 대상
// 컴퓨터에서 해야 하는 동작도 조용히 실패시키지 않는다". A folder picker that resolves to `null`
// in a browser is indistinguishable from a user pressing Cancel, and a `list*` that answers `[]`
// reads as "you have none" rather than "ask somewhere else". So every unreachable method raises
// `AgentFeatureUnsupportedError` carrying the feature and which of the two it is:
//
//   - `native`      — the action exists but only the machine's own window may perform it
//                     (README §3.2 keeps `add_runner`·`pick_folder`·… out of the contract on
//                     purpose, so that remote approval cannot reach them);
//   - `unsupported` — the protocol has no command for it.
//
// Conversation ↔ session: the contract's `conversationId` is the store's `AgentSession.id`, and
// the snapshot is what an `AgentSession` is built from. `revision` is tracked per conversation
// because every state-changing command has to carry the last one seen (§3.3) — sending `null`
// there is the two-tabs bug that rule exists to prevent.

import {
  RelayError,
  COMMAND_TTL_MS,
  type ConversationRead,
  type ConversationSummary,
} from '../relay/client'
import { EventPoller } from '../relay/poll'
// The shared pieces — command builders, the two error classes callers `instanceof` against, the
// feature table and the path-switch state — live in `transportShared.ts` and are re-exported below.
import {
  ALL_FEATURES,
  RelayCommandRejectedError,
  SUPPORT_VALUES,
  bindingOf,
  buildInnerCommand,
  laterCursor,
  nativeOnly,
  pathScope,
  sendWithAckRecovery,
  type RelayChannel,
  type TurnClock,
} from '../relay/transportShared'
import {
  CONTROL_CONVERSATION_ID,
  type ConversationSnapshotEvent,
  type ConversationTurn,
  type HistoryCursor,
  type InnerCommand,
  type InnerEvent,
  type MetricsSnapshot,
  type ModelPrice,
  type PermissionOption as RelayPermissionOption,
  type RelayAskAnswer,
  type RelayMaskedRunner,
  type RelayPendingPermission,
  type RelayPermissionChange,
  type RelayRunnerCandidate,
  type RelayRunnerSpec,
  type RunnerBilling,
  type RunnerOneshotForm,
  type RunnerToolSupport,
  type TurnUsage,
} from '../relay/protocol'
import type {
  AgentCapabilities,
  AgentEventChannel,
  AgentEventHandler,
  AgentEventMap,
  AgentFeature,
  AgentFeatureSupport,
  AgentSession,
  AgentTransport,
  Candidate,
  CliRunner,
  CliSession,
  HttpRunner,
  PermissionAnswer,
  PermissionRequest,
  Runner,
  AskAnswer,
  RoleDefaults,
  RunnerAccount,
  RunnerAskArgs,
  TurnPage,
  SessionRunner,
  SessionSettings,
  SessionStatus,
  StageOptions,
  StartSessionArgs,
  TestResult,
  Unsubscribe,
  WorkspaceDefaults,
  WorkspaceFolder,
} from './AgentTransport'

/**
 * At most this many event polls are held open at once over the loopback (RLY-5-125). The browser
 * opens six connections to one host; three are left for commands, list requests and the folder
 * chooser, which otherwise waited for a held poll to come back.
 */
const MAX_HELD_POLLS = 3
/** How long a conversation this browser sent a command to keeps a held poll (RLY-5-125). */
const RECENT_COMMAND_MS = 60_000

// ── Attachments (RLY-3-5) ────────────────────────────────────────────────────

/**
 * How much of a file one `attachment.put` carries.
 *
 * The app's loopback body cap is 1 MiB on the commands route only, and a chunk travels base64url
 * (4/3) inside a sealed JSON frame, so 256 KiB leaves room for the envelope and still fits. It is
 * also the app's own per-chunk plaintext ceiling — sending more is refused after the decrypt, not
 * before, so the number is kept in step on both sides rather than discovered at runtime.
 */
export const ATTACHMENT_CHUNK_BYTES = 256 * 1024

/** One entry of `attachment.list`/`attachment.pick`. No path, no digest (README §3.2). */
export interface AttachmentChip {
  attachmentId: string
  name: string
  mime: string
  size: number
  complete: boolean
}

function attachmentsOf(result: Record<string, unknown>): AttachmentChip[] {
  const list = result['attachments']
  return Array.isArray(list) ? (list as AttachmentChip[]) : []
}

/** Standard base64 (what `btoa` produces) to bytes. */
function decodeBase64(data: string): Uint8Array {
  const binary = atob(data)
  const out = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i)
  return out
}

/** Bytes to base64url with no padding — the encoding every field of the contract uses. */
function encodeBase64Url(bytes: Uint8Array): string {
  let binary = ''
  // Chunked: `String.fromCharCode(...bytes)` blows the argument limit on anything sizeable.
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000))
  }
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '')
}

/**
 * SHA-256 of the whole file, base64url.
 *
 * WebCrypto rather than a bundled digest: it is the same primitive the envelope already depends on,
 * and a JS implementation would be one more place the two sides could disagree about what "the
 * hash of this file" means.
 */
async function sha256Base64Url(bytes: Uint8Array): Promise<string> {
  const digest = await crypto.subtle.digest('SHA-256', bytes as BufferSource)
  return encodeBase64Url(new Uint8Array(digest))
}

/**
 * A media type from a file name. Only for a drop that did not carry one — `File.type` is empty for
 * plenty of ordinary files, and the app needs something to decide previewability on.
 */
function guessMime(name: string): string {
  const ext = name.split('.').pop()?.toLowerCase() ?? ''
  const table: Record<string, string> = {
    png: 'image/png',
    jpg: 'image/jpeg',
    jpeg: 'image/jpeg',
    gif: 'image/gif',
    webp: 'image/webp',
    bmp: 'image/bmp',
    svg: 'image/svg+xml',
    pdf: 'application/pdf',
    json: 'application/json',
    md: 'text/markdown',
    txt: 'text/plain',
    log: 'text/plain',
    csv: 'text/plain',
  }
  return table[ext] ?? 'application/octet-stream'
}

/** What the transport remembers about one conversation between commands. */
interface ConversationState {
  revision: number
  generation: number
  /** The turn `conversation.interrupt` will name. */
  turnId: string | null
  session: AgentSession
  /**
   * The event the app's own answer about `session.status` already reflects (RLY-5-120).
   *
   * Opening a conversation replays its history, and every old `turn.ended` said `idle` — so an
   * exited session came back as 대기 with a 세션 종료 button that could stop nothing. Turn events
   * at or before this point are history the status already accounts for; they draw the timeline but
   * leave the status alone. Absent when nothing said so (an older app, a fresh conversation).
   */
  statusAt?: { generation: number; seq: number }
}

/** Whether an event is history the tracked status already reflects (RLY-5-120). */
function alreadyReflected(state: ConversationState, event: { generation?: number; seq?: number }): boolean {
  const at = state.statusAt
  if (!at) return false
  const generation = event.generation ?? 0
  if (generation !== at.generation) return generation < at.generation
  return (event.seq ?? 0) <= at.seq
}

/** A permission request waiting for an answer, with the two values the answer must echo. */
interface PendingPermission {
  request: PermissionRequest
  turnId: string
  requestHash: string
  options: RelayPermissionOption[]
  /** The generation the prompt was raised in. The app checks the answer's generation exactly, so a
   *  prompt in a restarted conversation (generation ≥ 1) refused every answer sent as 0. */
  generation: number
}

type Subscription = { conversationId: string | null; handler: (event: unknown) => void }

/**
 * One row of `workspace.list` (README §3.2, §8). `root` only for a screen on this computer (design §5);
 * `hasRoot` is the question about existence.
 */
export interface RelayWorkspace {
  workspaceId: string
  key: string
  defaultRunnerId: string | null
  defaultModel: string | null
  defaultEffort?: string | null
  hasRoot: boolean
  root?: string
  /** The stored extra instructions; like `root`, only for a screen on this computer. Absent: none, or not told. */
  extraPrompt?: string
  registeredAt: string
}

export class LocalRelayTransport implements AgentTransport {
  /**
   * The four maps that belong to the *conversation* rather than to this connection (RLY-5-1).
   *
   * They used to be four fresh `new Map()`s per instance, which made a path switch — which builds a
   * second transport and disposes the first — silently amnesiac: the conversation list emptied, the
   * revision and generation of §3.3 reset, an open permission box lost the hash its answer must
   * echo, and the new poller restarted from the beginning and replayed the transcript. They now come
   * from `pathScope(deployment, device)`, so the two roads to one machine share them and a switch to
   * a *different* machine cannot reach them at all. See `transportShared.ts`.
   */
  protected readonly conversations: Map<string, ConversationState>
  protected readonly permissions: Map<string, PendingPermission>
  /** Where each conversation's poll loop had read to, kept across the switch. */
  protected readonly cursors: Map<string, { generation: number; seq: number }>
  protected readonly subscriptions: Map<AgentEventChannel, Set<Subscription>>
  protected readonly pollers = new Map<string, EventPoller>()
  /**
   * Where the next older page of each restored transcript starts (IST-26); `null` once the start
   * is on screen. Set by `readSessionTranscript`, moved back by `readOlderTranscript`. In the path
   * scope like `cursors`: a reattach builds a new transport, and the timeline it pages is the same.
   */
  private readonly historyCursors: Map<string, HistoryCursor | null>
  /** The first turn of the oldest page on screen; see `PathScope.pageHeads`. */
  private readonly pageHeads: Map<string, string>
  /** When each conversation's question and open turns started; see `PathScope.turnClocks`. */
  private readonly turnClocks: Map<string, TurnClock>
  /** Conversations whose poll is being held right now (RLY-5-125); see `holdFor`. */
  private readonly heldPolls = new Set<string>()
  /** When this browser last sent each conversation a command (RLY-5-125). */
  private readonly lastCommandAt = new Map<string, number>()
  /**
   * Commands whose rejection was already handed to the caller as a thrown error. The same event
   * also arrives on the conversation stream, and reporting it twice would put the refusal in the
   * transcript next to the message the button already showed.
   */
  protected readonly answeredCommands = new Set<string>()
  /**
   * Told when the loopback itself is the problem — the app is gone, or the approval was revoked.
   * `agentTargetStore` sets it, so design §2's `연결 안 됨` / `다시 인증 필요` appears while the
   * user is looking at a conversation rather than only after the next manual refresh.
   */
  onConnectionTrouble: ((error: RelayError) => void) | null = null

  /**
   * Typed as [`RelayChannel`] rather than as `RelayClient`: every member of the class below reaches
   * its target through that interface's members, which is all a test double has to provide.
   */
  constructor(readonly client: RelayChannel) {
    const scope = pathScope<ConversationState, PendingPermission, Subscription>(
      client.deploymentId,
      client.deviceId,
    )
    this.conversations = scope.conversations
    this.permissions = scope.permissions
    this.cursors = scope.cursors
    this.historyCursors = scope.historyCursors
    this.pageHeads = scope.pageHeads
    this.turnClocks = scope.turnClocks
    this.subscriptions = scope.subscriptions as Map<AgentEventChannel, Set<Subscription>>
  }

  /** Runs one client call, reporting a transport-level failure before re-throwing it. */
  protected async guard<T>(call: () => Promise<T>): Promise<T> {
    try {
      return await call()
    } catch (error) {
      if (
        error instanceof RelayError &&
        (error.code === 'NEEDS_REAUTH' || error.code === 'DISCONNECTED')
      ) {
        this.onConnectionTrouble?.(error)
      }
      throw error
    }
  }

  // ── 1. Capabilities ────────────────────────────────────────────────────────

  /**
   * `GET /v1/capabilities`. The feature table is keyed exactly like `AgentFeature`; a key the app
   * did not answer for counts as `unsupported`, because assuming a capability the target never
   * claimed is how a button that cannot work gets drawn.
   */
  async capabilities(): Promise<AgentCapabilities> {
    const answer = await this.guard(() => this.client.capabilities())
    const raw = answer.features
    const features = {} as Record<AgentFeature, AgentFeatureSupport>
    for (const feature of ALL_FEATURES) {
      const value = raw[feature]
      features[feature] =
        typeof value === 'string' && (SUPPORT_VALUES as readonly string[]).includes(value)
          ? (value as AgentFeatureSupport)
          : 'unsupported'
    }
    return { protocolVersions: answer.protocolVersions, features }
  }

  /**
   * `metrics.get` — this app's diagnostics for this origin (README §3.2).
   *
   * Not part of `AgentTransport`: it is not a capability a screen gates on, it is a number a status
   * tooltip shows. The field list is the app's (`metrics.rs`) and not pinned by a fixture, so every
   * number in the answer is passed through and every one is optional.
   */
  async metrics(): Promise<MetricsSnapshot> {
    const result = await this.control('metrics.get', {})
    const row = (result && typeof result === 'object' ? result : {}) as Record<string, unknown>
    const out: MetricsSnapshot = {}
    for (const [key, value] of Object.entries(row)) {
      if ((typeof value === 'number' && Number.isFinite(value)) || value === null) out[key] = value
    }
    return out
  }

  // ── 2. Runner / workspace metadata ─────────────────────────────────────────

  /**
   * `runners.probe` — what the target computer has installed (RLY-3-1).
   *
   * A read of that machine, not a confirmation: nothing is consented to and nothing is written.
   * The answer is masked, so `binaryPath` comes back empty — the path stays on the computer that
   * holds it (design §5), and adopting a candidate names a *type*, which is all the app needs.
   */
  async probeRunners(): Promise<Candidate[]> {
    const result = await this.control('runners.probe', {})
    return readList<RelayRunnerCandidate>(result, 'candidates').map(candidateOf)
  }

  async listRunners(): Promise<Runner[]> {
    const result = await this.control('runners.list', {})
    return readList<RelayMaskedRunner>(result, 'runners').map(runnerOf)
  }

  /**
   * `runners.add` / `runners.update` (RLY-3-1).
   *
   * These can be *started* from here and they finish on the target computer: anything outside the
   * shipped presets — a custom command line, an unfamiliar base URL — puts a dialog up over there, and design §8 forbids satisfying
   * it from this side. The three ways that ends are three rejection codes, and
   * `agentErrorMessage` turns each into its own sentence:
   * `native_confirm_required` (nobody could be asked), `native_denied` (asked and refused),
   * `secret_store_unavailable` (the keychain would not take the secret, so nothing was written).
   *
   * `apiKey` travels one way: it goes out and never comes back; what comes back is `hasApiKey`,
   * which is what a form needs in order to draw the field as filled. `env` comes back as stored,
   * because the env editor replaces the whole map on save and cannot keep what it cannot see.
   */
  async addRunner(runner: Runner): Promise<Runner> {
    const result = await this.control('runners.add', { runner: specOf(runner) })
    return runnerOf(result as RelayMaskedRunner)
  }

  async updateRunner(id: string, runner: Runner): Promise<Runner> {
    const result = await this.control('runners.update', {
      runnerId: id,
      runner: specOf(runner),
    })
    return runnerOf(result as RelayMaskedRunner)
  }

  /** Direct, and with no dialog — the target app has no delete confirmation either. */
  async removeRunner(id: string): Promise<void> {
    await this.control('runners.remove', { runnerId: id })
  }

  /**
   * `runners.test`. The answer is `{ ok, message }`, and `message` is the app's own sentence: the
   * runner's real output names binaries and addresses, so it stays in that computer's log.
   */
  async testRunner(id: string): Promise<TestResult> {
    const result = await this.control('runners.test', { runnerId: id })
    return {
      ok: readBoolean(result, 'ok'),
      detail: readString(result, 'message'),
    }
  }

  /**
   * `runners.models` — the runner's own answer to what it can be asked for (RLY-5-74).
   *
   * The work happens on the target computer, which is the only place it can: the app runs that
   * runner's binary and reads what it says. Names of models are the vendor's vocabulary and say
   * nothing about the machine, so the answer travels whole.
   */
  async listRunnerModels(id: string): Promise<string[]> {
    const result = await this.control('runners.models', { runnerId: id })
    return readList<string>(result, 'models').filter((m) => typeof m === 'string')
  }

  /**
   * `runners.ask` (RLY-5-106, P4 plan §4.1). Absent fields stay absent: the app reads a missing
   * runner as its role default and a missing model as the runner's own.
   */
  async ask(args: RunnerAskArgs): Promise<AskAnswer> {
    const result = (await this.control('runners.ask', {
      runnerId: args.runnerId || undefined,
      model: args.model || undefined,
      prompt: args.prompt,
      attachmentIds: args.attachmentIds?.length ? args.attachmentIds : undefined,
      effort: args.effort || undefined,
    })) as Partial<RelayAskAnswer> | undefined
    const usage = usageOf(result?.usage)
    return {
      text: typeof result?.text === 'string' ? result.text : '',
      ...(result?.truncated === true ? { truncated: true } : {}),
      ...(usage ? { usage } : {}),
    }
  }

  /**
   * `runners.list` — the subset that can hold a live conversation (RLY-3-11).
   *
   * The answer carries `sessionRunners` outright, which is what the desktop's `session_runners`
   * command returned. Before RLY-3-11 it carried neither that nor a per-runner `protocol`, so this
   * resolved to `[]` on every target and `supportsStreaming()` was false for every runner — which
   * quietly demoted every issue-work session to a one-shot job (D-5). The fallback below reads the
   * protocol off the rows for an app that answers one but not the other; an app that answers neither
   * now genuinely has no session runners, which is a true `[]` rather than a silent one.
   */
  async listSessionRunners(): Promise<SessionRunner[]> {
    const result = await this.control('runners.list', {})
    const listed = readList<SessionRunner>(result, 'sessionRunners')
    if (listed.length) return listed
    return readList<RelayMaskedRunner>(result, 'runners')
      .filter((runner) => !!runner.protocol)
      .map((runner) => ({ runnerId: runner.runnerId, protocol: runner.protocol! }))
  }

  // ── Workspaces ─────────────────────────────────────────────────────────────
  //
  // A workspace is a folder the user chose on this computer for this origin, under a `key` the page
  // named (README §3.2). The page never names a path: `registerWorkspaceRoot` asks the app to open its
  // folder chooser, and everything after addresses the workspace by its `wks_` id.

  /** `workspace.list` — this origin's workspaces. */
  async listWorkspaces(): Promise<WorkspaceFolder[]> {
    const result = await this.control('workspace.list', {})
    return readList<RelayWorkspace>(result, 'workspaces').map(workspaceOf)
  }

  /**
   * `workspace.register-root { key }` — asks the app to open its folder chooser (README §3.2).
   *
   * The command carries **no path**, in either direction: the dialog on this computer is the only
   * input, and its title is the app's. A cancelled or unshowable dialog comes back as
   * `native_confirm_required`; a folder the app will not grant (home, a system folder) as
   * `runtime_error` with the app's reason. The answer is the workspace as `workspace.list` has it.
   */
  async registerWorkspaceRoot(key: string): Promise<WorkspaceFolder> {
    const result = await this.control('workspace.register-root', { key })
    return workspaceOf((result ?? {}) as RelayWorkspace)
  }

  /**
   * `workspace.set-defaults` — the runner, model, effort and extra prompt a workspace starts with.
   * An absent field is left as stored and `''` clears it (README §3.2), so this sends exactly what it
   * is given.
   */
  async setWorkspaceDefaults(workspaceId: string, defaults: WorkspaceDefaults): Promise<WorkspaceFolder> {
    const result = await this.control('workspace.set-defaults', {
      workspaceId,
      defaultRunnerId: defaults.defaultRunnerId,
      defaultModel: defaults.defaultModel,
      extraPrompt: defaults.extraPrompt,
      defaultEffort: defaults.defaultEffort,
    })
    // The answer is the stored row, which is the one that says what actually happened.
    return workspaceOf((result ?? {}) as RelayWorkspace)
  }

  async removeWorkspace(workspaceId: string): Promise<void> {
    await this.control('workspace.remove', { workspaceId })
  }

  /**
   * There is no picker here and there never will be: a browser cannot put a dialog on another
   * machine's screen, and a path it typed would be a grant it awarded itself. Use
   * [`registerWorkspaceRoot`](LocalRelayTransport.registerWorkspaceRoot), which asks the *app* to
   * put one up.
   */
  async pickFolder(): Promise<string | null> {
    return nativeOnly('folderPick')
  }

  /**
   * `settings.get` / `settings.put` — app-wide, not per server (D8, RLY-3-1).
   *
   * `defaultCwd` is never *sent*: it is an absolute path, and design §5 keeps those off the
   * protocol, which is also what stops a page from granting itself a directory. The stored value
   * survives, because the app read-modify-writes its own file. It is *read* only by a browser on
   * the target computer itself (RLY-5-122, the same exception as `workspace.list`'s `root`);
   * anywhere else it reads back as `''`.
   */
  async getSessionSettings(): Promise<SessionSettings> {
    const result = await this.control('settings.get', {})
    return sessionSettingsOf(result)
  }

  async setSessionSettings(settings: SessionSettings): Promise<SessionSettings> {
    const result = await this.control('settings.put', {
      session: {
        idleTimeoutMin: settings.idleTimeoutMin,
        connectMcp: settings.connectMcp,
        defaultRunnerId: settings.defaultRunnerId,
        roles: settings.roles,
      },
    })
    return sessionSettingsOf(result)
  }

  /** `settings.pick-default-cwd` (RLY-5-122). See `AgentTransport.pickDefaultCwd`. */
  async pickDefaultCwd(opts: { clear?: boolean } = {}): Promise<SessionSettings> {
    const result = await this.control('settings.pick-default-cwd', opts.clear ? { clear: true } : {})
    return sessionSettingsOf(result)
  }

  // ── 3. Conversation queries ────────────────────────────────────────────────

  /** `GET /v1/conversations` — the conversations this deployment's session may see (D8). */
  async listSessions(): Promise<AgentSession[]> {
    const rows = await this.guard(() => this.client.listConversations())
    const sessions: AgentSession[] = []
    for (const row of rows) {
      const known = !!row.conversationId && this.conversations.has(row.conversationId)
      const session = this.rememberSummary(row)
      if (!session) continue
      sessions.push(session)
      // A conversation another tab or window started is first seen here, after the stores subscribed — so it gets its loop now, from the row's position, or its status would
      // never move on screen.
      if (!known && this.subscriptions.size) {
        void this.ensurePoller(session.id, this.conversations.get(session.id)?.statusAt)
      }
    }
    return sessions
  }

  /**
   * The snapshot, rendered as the NDJSON transcript the session store already knows how to replay
   * (`normalizeEvent`). The relay keeps turns, not CLI events, so a turn becomes the one line that
   * normalizes back into the same bubble.
   */
  async readSessionTranscript(sessionId: string): Promise<string> {
    const { snapshot, cursor } = await this.snapshot(sessionId)
    this.historyCursors.set(sessionId, snapshot.historyBefore ?? null)
    this.rememberPageHead(sessionId, snapshot.turns)
    this.seedTurnClock(sessionId, snapshot.turns)
    // IST-69. The transcript covers everything up to `cursor`, so the live loop starts there.
    // Without it the loop started from the beginning after a reload and replayed the whole log as
    // live events — and the live path drops `user` deltas, so the replay appended answers only.
    void this.ensurePoller(sessionId, { generation: snapshot.generation, seq: cursor })
    return transcriptOf(snapshot.turns, { cutStart: !!snapshot.historyBefore })
  }

  /**
   * The page of turns before what `readSessionTranscript` (or the previous call) returned (IST-26).
   * `more: false` once the start is reached — and straight away, with no request, when the
   * snapshot said there was nothing older or this road cannot page.
   */
  async readOlderTranscript(sessionId: string): Promise<{ text: string; more: boolean }> {
    const before = this.historyCursors.get(sessionId)
    if (!before || !this.client.readHistory) return { text: '', more: false }
    const page = await this.guard(() => this.client.readHistory!(sessionId, before))
    this.historyCursors.set(sessionId, page.before)
    // The page's last turn can be the newer page's first, cut in two: its end is drawn there.
    const last = page.turns[page.turns.length - 1]
    const openEnd = !!last && last.turnId === this.pageHeads.get(sessionId)
    this.rememberPageHead(sessionId, page.turns)
    return { text: transcriptOf(page.turns, { cutStart: page.before !== null, openEnd }), more: page.before !== null }
  }

  /** Remembers the first turn of the page just read, now the oldest on screen. */
  private rememberPageHead(sessionId: string, turns: ConversationTurn[]): void {
    const first = turns[0]
    if (first) this.pageHeads.set(sessionId, first.turnId)
  }

  private clockOf(conversationId: string): TurnClock {
    let clock = this.turnClocks.get(conversationId)
    if (!clock) {
      clock = { started: new Map() }
      this.turnClocks.set(conversationId, clock)
    }
    return clock
  }

  /**
   * A restored conversation whose answer is still running: its start is in the snapshot, not in any
   * event the poll loop will see, so the clock is set from there — else its end would come untimed.
   */
  private seedTurnClock(sessionId: string, turns: ConversationTurn[]): void {
    const clock: TurnClock = { started: new Map() }
    const i = turns.length - 1
    const last = turns[i]
    if (last && last.endedAtMs === null) {
      if (last.role === 'user') {
        if (last.startedAtMs) clock.promptAt = last.startedAtMs
      } else {
        const at = answerStartOf(turns, i, !!this.historyCursors.get(sessionId))
        if (at !== undefined) clock.started.set(last.turnId, at)
      }
    }
    this.turnClocks.set(sessionId, clock)
  }

  /**
   * `GET /v1/conversations/:id`, or one `…/history` page, as turns (P4 plan §4.3). Unlike
   * `readSessionTranscript` it starts no poll loop and moves no cursor the timeline pages from.
   * A road that cannot page answers no older turns and says the start is cut.
   */
  async readTurns(sessionId: string, before?: HistoryCursor): Promise<TurnPage> {
    if (!before) {
      const { snapshot } = await this.snapshot(sessionId)
      return { turns: snapshot.turns, before: snapshot.historyBefore ?? null, cut: snapshot.truncatedBeforeSeq !== null }
    }
    if (!this.client.readHistory) return { turns: [], before: null, cut: true }
    const page = await this.guard(() => this.client.readHistory!(sessionId, before))
    return { turns: page.turns, before: page.before }
  }

  /**
   * `workspace.cli-sessions` — the conversations the CLI already has for one workspace (RLY-3-11).
   * The directory is the app's to resolve; a workspace with no folder chosen answers
   * `native_confirm_required`, which arrives as a coded `RelayCommandRejectedError` rather than `[]`.
   */
  async listCliSessions(workspaceId: string, limit = 30): Promise<CliSession[]> {
    const result = await this.control('workspace.cli-sessions', { workspaceId, limit })
    return readList<CliSession>(result, 'sessions')
  }

  /**
   * The requests still waiting, from the snapshot (RLY-3-11).
   *
   * This used to intersect `pendingPermissionIds` with what *this tab's* event stream had delivered,
   * and the poll loop starts at the snapshot's cursor — so a `permission.requested` raised before
   * the tab opened was never replayed and a waiting prompt came back as `[]`. The agent then looked
   * stopped with nothing on screen to explain it (D-8). The snapshot now carries the whole record,
   * so the answer no longer depends on who was listening when.
   *
   * The records are also folded into the pending table, which is what makes `respondPermission`
   * work from a tab that never saw the request: the answer has to echo `turnId` and `requestHash`,
   * and they arrive here.
   */
  async listPendingPermissions(sessionId: string): Promise<PermissionRequest[]> {
    const { snapshot } = await this.snapshot(sessionId)
    for (const record of snapshot.pendingPermissions ?? []) {
      this.permissions.set(record.permissionId, {
        request: permissionRequestOf(sessionId, record),
        turnId: record.turnId,
        requestHash: record.requestHash,
        options: record.options,
        generation: snapshot.generation,
      })
    }
    return snapshot.pendingPermissionIds
      .map((id) => this.permissions.get(id))
      .filter((pending): pending is PendingPermission => !!pending)
      .map((pending) => pending.request)
  }

  // ── 4. Message / control commands ──────────────────────────────────────────

  async startSession(args: StartSessionArgs): Promise<AgentSession> {
    const conversationId = args.conversationId ?? this.client.newId('conv_')
    // `null` is fixed for a new conversation: there is no revision to compare against (§3.3).
    // Absent fields stay absent (`buildInnerCommand` drops `undefined`): no `workspaceId` is the app's
    // default folder, and the empty string is refused (README §3.2).
    await this.send(conversationId, 'conversation.start', 0, null, {
      runnerId: args.runnerId,
      model: args.model ?? '',
      mode: args.permissionMode ?? '',
      workspaceId: args.workspaceId || undefined,
      title: args.title || undefined,
      context: args.context,
      instructions: args.instructions,
    })
    // The app confirms the conversation; the snapshot is the first authoritative state of it.
    const { snapshot, cursor } = await this.snapshot(conversationId)
    return this.remember(conversationId, snapshot, cursor)
  }

  async sendPrompt(sessionId: string, prompt: string, attachmentIds?: string[]): Promise<void> {
    await this.mutate(sessionId, 'conversation.prompt', {
      text: prompt,
      // Omitted rather than sent empty: `deny_unknown_fields` accepts a missing optional, and an
      // empty array would be a claim ("there are attachments, zero of them") the app then has to
      // resolve. The relay turns these ids into paths on its own side (README §3.2, RLY-3-5).
      attachmentIds: attachmentIds?.length ? attachmentIds : undefined,
    })
  }

  async interruptSession(sessionId: string): Promise<void> {
    const state = this.conversations.get(sessionId)
    await this.mutate(sessionId, 'conversation.interrupt', {
      turnId: state?.turnId ?? '',
      reason: 'user',
    })
  }

  async stopSession(sessionId: string): Promise<void> {
    await this.mutate(sessionId, 'conversation.stop', { reason: 'user' })
    // The app said stopped, and nothing on the event stream will say it again — the child's exit
    // reaches the app's own session store, not this conversation's events (RLY-5-119). Without this
    // the dialog kept 대기 and its 세션 종료 button after a stop that had worked.
    const state = this.state(sessionId)
    state.session.status = 'exited'
    // Everything read so far is before the stop (RLY-5-120): a replay of it must not undo it.
    state.statusAt = this.cursors.get(sessionId) ?? state.statusAt
    this.emit('session/update', sessionId, { ...state.session })
  }

  /** A conversation command that carries no `expectedRevision` (README §3.2, §3.3). */
  protected async decide(
    conversationId: string,
    type: InnerCommand['type'],
    fields: Record<string, unknown>,
  ): Promise<unknown> {
    const state = this.conversations.get(conversationId)
    return this.send(conversationId, type, state?.generation ?? 0, null, fields)
  }

  /**
   * `conversation.remove` (RLY-3-11) — the row, its events, its open prompts and the transcript on
   * the target computer.
   *
   * No `expectedRevision`: there is no later state a revision would protect, and refusing a delete
   * because another tab typed in the meantime is the wrong answer. The conversation named is the
   * envelope's, which is what puts this through the same ownership check as every other
   * `conversation.*` command.
   */
  async removeSession(sessionId: string): Promise<void> {
    await this.decide(sessionId, 'conversation.remove', {})
    this.conversations.delete(sessionId)
    const poller = this.pollers.get(sessionId)
    if (poller) {
      this.pollers.delete(sessionId)
      await poller.stop()
    }
  }

  async resumeSession(sessionId: string, permissionMode?: string): Promise<AgentSession> {
    const state = this.conversations.get(sessionId)
    await this.mutate(sessionId, 'conversation.resume', {
      runnerId: state?.session.runnerId ?? '',
      // §4.3: resuming re-reads from the cursor the browser already holds.
      resumeFromEventSeq: this.pollers.get(sessionId)?.position.seq ?? 0,
    })
    if (permissionMode) await this.setSessionMode(sessionId, permissionMode)
    const { snapshot, cursor } = await this.snapshot(sessionId)
    return this.remember(sessionId, snapshot, cursor)
  }

  async setSessionModel(sessionId: string, model: string): Promise<void> {
    await this.mutate(sessionId, 'conversation.set-model', { model })
  }

  async setSessionMode(sessionId: string, modeId: string): Promise<void> {
    await this.mutate(sessionId, 'conversation.set-mode', { mode: modeId })
  }

  async setSessionEffort(sessionId: string, effort: string): Promise<void> {
    await this.mutate(sessionId, 'conversation.set-effort', { effort })
  }

  /** A runner's own sign-in runs in the target computer's browser (README §3.2, design §3). */
  async authenticateSession(): Promise<void> {
    return nativeOnly('runnerSecrets')
  }

  // ── 5. Permission responses ────────────────────────────────────────────────

  /**
   * `permission.respond`, over its own route. `expectedRevision` is fixed at `null` here — §3.3:
   * permission races are settled by "first answer wins", not by the revision, and a second answer
   * is told so with `permission_already_decided`.
   */
  async respondPermission(answer: PermissionAnswer): Promise<void> {
    const permissionId = String(answer.requestId ?? '')
    const pending = this.permissions.get(permissionId)
    if (!pending) {
      throw new RelayError('REFUSED', `no pending permission ${permissionId}`)
    }
    const chosen = pending.options.find((option) => option.optionId === answer.optionId)
    const inner = this.inner(answer.sessionId, 'permission.respond', pending.generation, null, {
      permissionId,
      turnId: pending.turnId,
      requestHash: pending.requestHash,
      decision: isDenial(chosen?.label ?? answer.optionId) ? 'deny' : 'allow',
      optionId: answer.optionId,
      ...(answer.answers ? { answers: answer.answers } : {}),
    }) as InnerCommand & { permissionId: string }

    const event = await this.guard(() =>
      sendWithAckRecovery(this.client, inner, () =>
        this.client.respondPermission(inner, bindingOf(inner, this.client.deviceId)),
      ),
    )
    this.absorb(answer.sessionId, event)
    this.permissions.delete(permissionId)
  }

  // ── 7. Attachments ─────────────────────────────────────────────────────────
  //
  // The handles here are `att_` ids, never paths — design §5 in both directions. A file on the
  // browser's computer has to be *uploaded* before the agent can read it (`attachment.put`); one
  // already on the agent's computer is chosen in its own file dialog (`attachment.pick`) and is
  // still checked against the registered project roots over there.

  /**
   * The file dialog on the agent computer. Returns the ids of whatever it copied in.
   *
   * `title` is ignored: the dialog is drawn by the other machine, and letting a page choose its
   * wording is how a picker gets used to talk someone into selecting the wrong thing.
   */
  async pickFiles(_title?: string, conversationId?: string): Promise<string[]> {
    const result = await this.attachmentCommand(conversationId, 'attachment.pick', {})
    return attachmentsOf(result).map((a) => a.attachmentId)
  }

  /**
   * A dropped or pasted file, uploaded in 256 KiB chunks (RLY-3-5).
   *
   * `data` is the whole file as standard base64 — the shape the palette's drop handler has always
   * produced — and the chunks go out as base64url, which is what the envelope's fields use. The
   * digest is computed **here, over the decoded bytes**, so what the app verifies on the last
   * chunk is the file the browser actually read rather than a number the sender chose.
   */
  async stageDroppedFile(name: string, data: string, options?: StageOptions): Promise<string> {
    const bytes = decodeBase64(data)
    const attachmentId = this.client.newId('att_')
    const sha256 = await sha256Base64Url(bytes)
    const chunkCount = Math.max(1, Math.ceil(bytes.length / ATTACHMENT_CHUNK_BYTES))

    for (let index = 0; index < chunkCount; index++) {
      const start = index * ATTACHMENT_CHUNK_BYTES
      const slice = bytes.subarray(start, start + ATTACHMENT_CHUNK_BYTES)
      await this.attachmentCommand(options?.conversationId, 'attachment.put', {
        attachmentId,
        filename: name,
        mimeType: options?.mime || guessMime(name),
        byteLength: bytes.length,
        sha256,
        chunkIndex: index,
        chunkCount,
        data: encodeBase64Url(slice),
      })
      options?.onProgress?.(Math.min(start + slice.length, bytes.length), bytes.length)
    }
    return attachmentId
  }

  /**
   * What the composer can show for an attachment: an image data URL, a text excerpt, or `null`.
   *
   * The app answers both shapes (`runtime/attachments.rs`) and this used to drop everything that was
   * not a thumbnail, so the excerpt the contract promises never reached a browser — RLY-3-10's
   * defect D-7. The caller's type is `string | null` and a text excerpt is a string, so the excerpt
   * is simply returned; a chip renders a data URL as an image and anything else as text, which is
   * what the desktop contract already allowed for.
   *
   * Nothing is thrown: an attachment with no preview is not a failed operation.
   */
  async readAttachmentPreview(handle: string): Promise<string | null> {
    const result = await this.attachmentCommand(undefined, 'attachment.preview', {
      attachmentId: handle,
    })
    const body = result as { mime?: unknown; thumbnailPng?: unknown; text?: unknown }
    if (typeof body.thumbnailPng === 'string' && body.thumbnailPng) {
      const mime = typeof body.mime === 'string' ? body.mime : 'image/png'
      return `data:${mime};base64,${body.thumbnailPng}`
    }
    return typeof body.text === 'string' && body.text ? body.text : null
  }

  /** What this conversation is carrying, as the composer draws it. */
  async listAttachments(conversationId?: string): Promise<AttachmentChip[]> {
    const result = await this.attachmentCommand(conversationId, 'attachment.list', {})
    return attachmentsOf(result)
  }

  async removeAttachment(handle: string): Promise<void> {
    await this.attachmentCommand(undefined, 'attachment.remove', { attachmentId: handle })
  }

  /**
   * One attachment command, with the two refusals the composer has to tell apart.
   *
   * `native_confirm_required` is not an error in the ordinary sense — the operation is waiting on
   * a dialog over there — so it becomes the same typed refusal `pickFolder` raises, which the
   * screen already knows how to word ("대상 컴퓨터에서 …"). Everything else stays a
   * `RelayCommandRejectedError`, because `attachment_limit` and `attachment_checksum_mismatch`
   * mean different things to do next.
   *
   * A command with no conversation rides the control envelope (§2.3), which is also the
   * composer's own bucket for a file attached before a conversation exists.
   */
  protected async attachmentCommand(
    conversationId: string | undefined,
    type:
      | 'attachment.put'
      | 'attachment.list'
      | 'attachment.preview'
      | 'attachment.remove'
      | 'attachment.pick',
    fields: Record<string, unknown>,
  ): Promise<Record<string, unknown>> {
    const target = conversationId ?? CONTROL_CONVERSATION_ID
    try {
      // Never `mutate`: an attachment carries no `expectedRevision` (§3.2 fixes it at `null`), and
      // sending the conversation's revision would make a concurrent turn look like a conflict.
      //
      // `attachment.put` goes to its own route, which is the only one whose body may pass the
      // app's 64 KiB cap — and which accepts no other command, so the raise is as narrow as the
      // chunk that needs it. The other four are ordinary commands and stay on `/commands`.
      // The conversation's generation: the app checks it exactly, so a hard-coded 0 refused every
      // attachment in a restarted conversation as `stale_generation`. The control conversation
      // ignores it.
      const generation = this.conversations.get(target)?.generation ?? 0
      const inner = this.inner(target, type, generation, null, fields)
      const post =
        type === 'attachment.put'
          ? () => this.client.sendAttachment(inner, bindingOf(inner, this.client.deviceId))
          : () => this.client.sendCommand(inner, bindingOf(inner, this.client.deviceId))
      const event = await this.guard(() => sendWithAckRecovery(this.client, inner, post))
      const result = this.absorb(target, event)
      return (result ?? {}) as Record<string, unknown>
    } catch (error) {
      if (
        error instanceof RelayCommandRejectedError &&
        error.rejectionCode === 'native_confirm_required'
      ) {
        nativeOnly('filePick')
      }
      throw error
    }
  }

  // ── 8. Event subscription ──────────────────────────────────────────────────

  /**
   * One poll loop per conversation (poll.ts), fanned out to the channels the stores listen on.
   *
   * `conversationId: null` means "everything", which is what the stores ask for: one loop per
   * conversation already known. A conversation discovered later (started here, or listed) gets its
   * loop then. The control conversation (`-`) is never polled: its answers are the sealed bodies of
   * the commands' own POSTs, and it has no event stream (`GET …/-/events` is a 404, RLY-5-76).
   */
  async subscribe<C extends AgentEventChannel>(
    channel: C,
    conversationId: string | null,
    handler: AgentEventHandler<C>,
  ): Promise<Unsubscribe> {
    const entry: Subscription = {
      conversationId,
      handler: handler as (event: unknown) => void,
    }
    const set = this.subscriptions.get(channel) ?? new Set<Subscription>()
    set.add(entry)
    this.subscriptions.set(channel, set)

    if (conversationId) {
      await this.ensurePoller(conversationId)
    } else {
      // A transcript read before anyone listened left only its position (see `ensurePoller`).
      for (const id of new Set([...this.conversations.keys(), ...this.cursors.keys()])) await this.ensurePoller(id)
    }

    return () => {
      set.delete(entry)
    }
  }

  /**
   * Stops every loop. Called when the target changes.
   *
   * What it no longer does is clear the subscriptions, and what it now does is write each loop's
   * position down (RLY-5-1). Both follow from the same fact: on a path switch this instance is
   * replaced by another one for the *same* machine, and the handlers the stores registered and the
   * cursor they had read to belong to the conversation rather than to the road. Clearing them left
   * the new transport with nothing listening and nothing to resume from — the events kept arriving
   * at an object nobody held.
   *
   * The maps themselves outlive this call; see `pathScope`. Switching to a different device reaches
   * a different scope and inherits none of it, which is design §2's rule about not following the
   * user to another computer.
   */
  async dispose(): Promise<void> {
    const pollers = [...this.pollers.entries()]
    this.pollers.clear()
    for (const [conversationId, poller] of pollers) {
      this.cursors.set(conversationId, poller.position)
    }
    await Promise.all(pollers.map(([, poller]) => poller.stop()))
  }

  /**
   * Picks up where the previous transport for this machine left off (RLY-5-1).
   *
   * Called by `agentTargetStore` after a path switch, and only then. The stores subscribed once, on
   * the transport that has just been disposed; their handlers are still in the shared scope, so what
   * is missing is not a listener but a loop feeding it. This starts one per conversation the scope
   * knows about, each from the cursor `dispose` wrote down — which is the whole of "전송 경로가
   * 바뀌어도 … 대화는 그대로 유지한다" from this side.
   *
   * Nothing to do when nobody is listening: a target the user selected but never opened a
   * conversation on should not start polling because of a switch.
   */
  async resume(): Promise<void> {
    if (!this.subscriptions.size) return
    for (const id of this.conversations.keys()) await this.ensurePoller(id)
  }

  // ── Commands ───────────────────────────────────────────────────────────────

  /** A control command: conversation `"-"`, generation 0, no revision (README §2.3). */
  protected async control(type: InnerCommand['type'], fields: Record<string, unknown>) {
    return this.send(CONTROL_CONVERSATION_ID, type, 0, null, fields)
  }

  /** A state-changing conversation command, carrying the revision this browser last saw (§3.3). */
  protected async mutate(
    conversationId: string,
    type: InnerCommand['type'],
    fields: Record<string, unknown>,
  ) {
    const state = this.conversations.get(conversationId)
    return this.send(
      conversationId,
      type,
      state?.generation ?? 0,
      state?.revision ?? 0,
      fields,
    )
  }

  protected inner(
    conversationId: string,
    type: InnerCommand['type'],
    generation: number,
    expectedRevision: number | null,
    fields: Record<string, unknown>,
  ): InnerCommand {
    return buildInnerCommand(
      (prefix) => this.client.newId(prefix),
      conversationId,
      type,
      generation,
      expectedRevision,
      fields,
    )
  }

  /** Seals, sends, and turns the answering event into either a result or a thrown refusal. */
  protected async send(
    conversationId: string,
    type: InnerCommand['type'],
    generation: number,
    expectedRevision: number | null,
    fields: Record<string, unknown>,
  ): Promise<unknown> {
    const inner = this.inner(conversationId, type, generation, expectedRevision, fields)
    // RLY-5-125. What this browser just sent is about to produce events: hold that conversation's
    // poll, and cut short the rest its loop may be taking between quick asks.
    if (conversationId !== CONTROL_CONVERSATION_ID) {
      this.lastCommandAt.set(conversationId, Date.now())
      this.pollers.get(conversationId)?.wake()
    }
    // RLY-5-1. A receipt that never arrived is asked about before it is resent, and a resend keeps
    // the same `commandId` — which is what makes a path switch mid-command safe. See
    // `sendWithAckRecovery`.
    const event = await this.guard(() =>
      sendWithAckRecovery(this.client, inner, () =>
        this.client.sendCommand(inner, bindingOf(inner, this.client.deviceId)),
      ),
    )
    return this.absorb(conversationId, event)
  }

  /** Applies one answering event to the tracked state and returns its result, if it has one. */
  protected absorb(conversationId: string, event: InnerEvent): unknown {
    if (event.type === 'command.rejected') {
      // Not through `apply`: the caller is about to be told, and `apply` is what puts a rejection
      // nobody asked about into the transcript.
      this.answeredCommands.add(event.commandId)
      const state = this.state(conversationId)
      if (typeof event.currentRevision === 'number') state.revision = event.currentRevision
      throw new RelayCommandRejectedError(event.code, event.message, event.retryable)
    }
    this.apply(conversationId, event)
    return event.type === 'command.completed' ? event.result : undefined
  }

  // ── Conversation state ─────────────────────────────────────────────────────

  /**
   * `GET /v1/conversations/:id` — `{ snapshot, cursor }` (README §8).
   *
   * The cursor comes back with it because the poll loop has to start exactly where the snapshot
   * was taken; §4.3 is explicit that reading one and subscribing from somewhere else loses
   * whatever happened in between. `cursor: -1` means nothing has been recorded yet.
   */
  protected async snapshot(conversationId: string): Promise<ConversationRead> {
    return this.guard(() => this.client.readConversation(conversationId))
  }

  /**
   * Folds a snapshot into the tracked state and makes sure a poll loop is running from `cursor`.
   *
   * `cursor` is the event number the snapshot was taken at, and it comes from the route body
   * rather than from the snapshot event (README §8). Defaulting to the event's own `seq` is for
   * a `conversation.snapshot` that arrived *on* the stream, where the two are the same thing.
   */
  protected remember(
    conversationId: string,
    snapshot: ConversationSnapshotEvent,
    cursor = snapshot.seq,
  ): AgentSession {
    const previous = this.conversations.get(conversationId)
    const session: AgentSession = {
      id: conversationId,
      title: snapshot.title,
      ...(snapshot.context ? { context: snapshot.context } : {}),
      runnerId: snapshot.runnerId,
      model: snapshot.model,
      ...(snapshot.workspaceId ? { workspaceId: snapshot.workspaceId } : {}),
      status: statusOf(snapshot.state),
      createdAt: previous?.session.createdAt ?? snapshot.turns[0]?.startedAtMs ?? Date.now(),
      lastActivityAt: snapshot.emittedAtMs,
      permissionMode: snapshot.mode,
      effort: snapshot.effort || undefined,
      server: this.client.deploymentId,
      revivesOnPrompt: true,
    }
    this.conversations.set(conversationId, {
      revision: snapshot.revision,
      generation: snapshot.generation,
      turnId: previous?.turnId ?? null,
      session,
      statusAt: { generation: snapshot.generation, seq: cursor },
    })
    void this.ensurePoller(conversationId, { generation: snapshot.generation, seq: cursor })
    // A copy: `apply` writes into the tracked session, and a caller's copy (a store snapshot) must
    // only change when the caller is told.
    return { ...session }
  }

  /**
   * One row of `GET /v1/conversations` (README §8) — a summary, not a snapshot.
   *
   * The row carries one timestamp, `updatedAt`. There is no creation time in it, so `createdAt`
   * keeps whatever a snapshot already established and otherwise takes the same value: a list
   * sorted by "created now" would reorder itself on every refresh.
   */
  protected rememberSummary(row: ConversationSummary): AgentSession | null {
    const id = row.conversationId
    if (!id) return null
    const previous = this.conversations.get(id)
    const updatedAt = millis(row.updatedAt) ?? Date.now()
    const session: AgentSession = {
      id,
      title: row.title || undefined,
      ...(row.context ? { context: row.context } : {}),
      runnerId: row.runnerId ?? '',
      model: row.model ?? '',
      ...(row.workspaceId ? { workspaceId: row.workspaceId } : {}),
      status: statusOf(row.state ?? ''),
      createdAt: previous?.session.createdAt ?? updatedAt,
      lastActivityAt: updatedAt,
      permissionMode: row.mode || undefined,
      effort: row.effort || undefined,
      server: this.client.deploymentId,
      revivesOnPrompt: true,
    }
    this.conversations.set(id, {
      revision: row.revision ?? previous?.revision ?? 0,
      generation: row.generation ?? previous?.generation ?? 0,
      turnId: previous?.turnId ?? null,
      session,
      statusAt:
        typeof row.lastSeq === 'number'
          ? { generation: row.generation ?? 0, seq: row.lastSeq }
          : previous?.statusAt,
    })
    // The row says where the app's answer stands, so a loop started later for this conversation
    // begins there rather than replaying its whole history as live events.
    if (typeof row.lastSeq === 'number') {
      this.cursors.set(id, laterCursor(this.cursors.get(id), { generation: row.generation ?? 0, seq: row.lastSeq }))
    }
    return { ...session }
  }

  protected state(conversationId: string): ConversationState {
    let state = this.conversations.get(conversationId)
    if (!state) {
      state = {
        revision: 0,
        generation: 0,
        turnId: null,
        session: {
          id: conversationId,
          runnerId: '',
          model: '',
          status: 'idle',
          createdAt: Date.now(),
          lastActivityAt: Date.now(),
          server: this.client.deploymentId,
        },
      }
      this.conversations.set(conversationId, state)
    }
    return state
  }

  // ── Events ─────────────────────────────────────────────────────────────────

  /**
   * Whether this transport rations held polls (RLY-5-125). The loopback does: the browser opens at
   * most six HTTP/1.1 connections to `127.0.0.1:<port>`, and one held poll per conversation used all
   * of them, so every command and list request waited in the browser for a poll to come back.
   */
  protected get holdsPollsSelectively(): boolean {
    return true
  }

  /**
   * A held poll for this conversation, or `null` to ask without waiting (RLY-5-125).
   *
   * Held only where events can be on their way — a window watching this conversation by name, a
   * turn running, or a command this browser sent in the last minute — and never more than
   * `MAX_HELD_POLLS` at once, so a command always finds a connection. Everything else is asked
   * with `wait=0` on the loop's ordinary backoff, which still notices a conversation that comes
   * alive within the backoff ceiling.
   */
  private holdFor(conversationId: string): (() => void) | null {
    if (!this.eventsLikely(conversationId)) return null
    if (this.heldPolls.size >= MAX_HELD_POLLS) return null
    this.heldPolls.add(conversationId)
    return () => this.heldPolls.delete(conversationId)
  }

  /** Some subscription takes this conversation's events: one for it by name, or one for all. */
  private listening(conversationId: string): boolean {
    for (const set of this.subscriptions.values()) {
      for (const entry of set) if (entry.conversationId === null || entry.conversationId === conversationId) return true
    }
    return false
  }

  private eventsLikely(conversationId: string): boolean {
    for (const set of this.subscriptions.values()) {
      for (const entry of set) if (entry.conversationId === conversationId) return true
    }
    const status = this.conversations.get(conversationId)?.session.status
    if (status === 'starting' || status === 'running') return true
    const sentAt = this.lastCommandAt.get(conversationId)
    return sentAt !== undefined && Date.now() - sentAt < RECENT_COMMAND_MS
  }

  protected async ensurePoller(
    conversationId: string,
    cursor?: { generation: number; seq: number },
  ): Promise<void> {
    // The control conversation has no event stream (`GET …/-/events` is a 404). A control command's
    // answer passes through `apply`, which leaves a `-` entry among the conversations, and a later
    // `subscribe(null)` would otherwise start a loop for it.
    if (conversationId === CONTROL_CONVERSATION_ID) return
    const existing = this.pollers.get(conversationId)
    if (existing) {
      if (cursor) existing.reset(cursor)
      return
    }
    // With nobody to hand its events to, a loop would read them, move the cursor past them and
    // drop them. Only the position is kept; `subscribe` starts the loop from it.
    if (!this.listening(conversationId)) {
      if (cursor) this.cursors.set(conversationId, laterCursor(this.cursors.get(conversationId), cursor))
      return
    }
    const poller = new EventPoller({
      client: this.client,
      conversationId,
      hold: this.holdsPollsSelectively ? () => this.holdFor(conversationId) : undefined,
      onEvent: (event) => {
        // Recorded on every event rather than only on `dispose`: a switch can also happen because
        // the loopback died mid-stream, and then nothing gets to run a tidy shutdown.
        this.cursors.set(conversationId, poller.position)
        this.apply(conversationId, event)
      },
      onGap: () => {
        // §4.3: a hole means loss, so the snapshot is read again rather than the stream resumed.
        void this.snapshot(conversationId)
          .then(({ snapshot, cursor }) => this.applySnapshot(conversationId, snapshot, cursor))
          .catch(() => {})
      },
      // The loop is the only thing still talking to the app once a conversation goes quiet, so it
      // is where the app going away is noticed first.
      onError: (error) => {
        if (error.code === 'NEEDS_REAUTH' || error.code === 'DISCONNECTED') {
          this.onConnectionTrouble?.(error)
        }
        // The app does not have this conversation (RLY-5-100). A long-poll that asks again gets
        // the same 404 for as long as the tab is open — the log that led here was one every poll
        // timeout, forever — and no answer will ever arrive on it, because there is nothing on the
        // other side to produce one. The row is dropped here so the caller's next send starts a
        // conversation the app knows about, which is the only way out.
        if (error.status === 404) void this.forgetConversation(conversationId)
      },
    })
    this.pollers.set(conversationId, poller)
    // RLY-5-1. Where the *previous* path had read to, when this transport is the second one for this
    // machine. `laterCursor` rather than a plain fallback because both may exist: `remember` passes
    // the cursor a snapshot was taken at, and a snapshot read after the switch is not necessarily
    // ahead of what the old poller had already delivered — taking the lesser would replay it.
    const start = laterCursor(this.cursors.get(conversationId), cursor ?? { generation: 0, seq: -1 })
    this.cursors.set(conversationId, start)
    poller.start(start)
  }

  /**
   * Stops following a conversation the app does not have (RLY-5-100).
   *
   * Local state only — nothing is sent. The conversation is already gone on the other side; this
   * is this side agreeing.
   */
  protected async forgetConversation(conversationId: string): Promise<void> {
    this.conversations.delete(conversationId)
    this.cursors.delete(conversationId)
    this.historyCursors.delete(conversationId)
    this.pageHeads.delete(conversationId)
    this.turnClocks.delete(conversationId)
    const poller = this.pollers.get(conversationId)
    if (!poller) return
    this.pollers.delete(conversationId)
    await poller.stop()
  }

  /** One inner event applied to the tracked state and published on the channels it belongs to. */
  protected apply(conversationId: string, event: InnerEvent): void {
    const state = this.state(conversationId)
    state.session.lastActivityAt = event.emittedAtMs || Date.now()

    switch (event.type) {
      case 'conversation.snapshot':
        this.applySnapshot(conversationId, event)
        return

      case 'conversation.delta':
        // The question is recorded so a reload can show it (RLY-5-61), but it is not *streamed*
        // into a live view: the tab that asked already drew its own bubble the moment it sent, and
        // `normalizeEvent` renders a `user` channel as one too — so forwarding this would show the
        // question twice in the tab that asked it. A tab that was not the sender has never seen
        // another tab's question live, and still does not; it appears on the next read of the
        // transcript. Making the event the single source and dropping the local draw is the tidier
        // end state and a change to the live path, so it is not smuggled in here.
        if (event.channel === 'user') {
          // The answer is timed from here: the question is recorded just before the turn it starts.
          if (event.emittedAtMs) this.clockOf(conversationId).promptAt = event.emittedAtMs
          return
        }
        // A delta is one token of one channel of one turn, and `normalizeEvent` merges
        // consecutive items sharing a `streamId` into a single growing row — so the stream id is
        // the turn and channel together. Without it every token would open a bubble of its own.
        this.emit('session/event', conversationId, {
          sessionId: conversationId,
          event: {
            type: 'relay',
            channel: event.channel,
            text: event.textDelta,
            // One id per *row*, not per channel (RLY-5-64). Text arrives token by token and has to
            // merge, so the turn and channel are the right key for it. A tool call does not: each
            // one is a whole row, and sharing a key with the next glued every command of a turn
            // into a single paragraph. The sequence number makes each its own.
            // A sub-agent's text is a stream of its own, so it never merges into the main agent's.
            streamId:
              event.channel === 'tool'
                ? `${event.turnId}:tool:${event.seq}`
                : event.parentToolUseId
                  ? `${event.turnId}:${event.channel}:${event.parentToolUseId}`
                  : `${event.turnId}:${event.channel}`,
            ...(event.parentToolUseId ? { parentToolUseId: event.parentToolUseId } : {}),
          },
          server: this.client.deploymentId,
        })
        return

      // RLY-5-66. A tool call is a row of its own, not a token of the answer: it carries the id its
      // result quotes, so `push()` folds the two together and the row becomes expandable. The
      // arguments travel as they are and `normalizeEvent` renders them, exactly as it does for a
      // CLI `tool_use` block — the display string the `tool` channel used to carry is gone.
      case 'conversation.tool-call':
        this.emit('session/event', conversationId, {
          sessionId: conversationId,
          event: {
            type: 'relay',
            channel: 'tool-call',
            toolUseId: event.toolUseId,
            toolName: event.name,
            input: event.input,
            truncated: !!event.inputTruncated,
            // P4 — the app's tool host answered it, and `name` is the host's own on every runner.
            ...(event.source === 'host' ? { source: 'host' } : {}),
            ...(event.subagent ? { subagent: true } : {}),
            ...(event.parentToolUseId ? { parentToolUseId: event.parentToolUseId } : {}),
          },
          server: this.client.deploymentId,
        })
        return

      // Loopback only — `share::record_event` keeps results off the relayed road, so on a browser
      // that is not on this computer the call rows simply never gain a result.
      case 'conversation.tool-result':
        this.emit('session/event', conversationId, {
          sessionId: conversationId,
          event: {
            type: 'relay',
            channel: 'tool-result',
            toolUseId: event.toolUseId,
            ok: event.ok,
            text: event.text,
            truncated: !!event.truncated,
          },
          server: this.client.deploymentId,
        })
        return

      case 'turn.started':
        if (event.role !== 'user') {
          const clock = this.clockOf(conversationId)
          const at = clock.promptAt ?? event.emittedAtMs
          clock.promptAt = undefined
          if (at && !clock.started.has(event.turnId)) clock.started.set(event.turnId, at)
        }
        state.turnId = event.turnId
        state.revision = event.revision
        if (alreadyReflected(state, event)) return
        state.session.status = 'running'
        this.emit('session/update', conversationId, { ...state.session })
        return

      case 'turn.ended':
        state.revision = event.revision
        // A failed turn is not an ended conversation: its error is a row of the timeline, and the next
        // message is sent as any other. Only a fatal `runtime.error` (below) ends it.
        if (!alreadyReflected(state, event)) {
          state.session.status = 'idle'
        }
        {
          // The context occupancy the bridge reports (README §4.2) — not this turn's input tokens.
          const usage = usageOf(event.usage)
          if (usage?.contextTokens !== undefined) state.session.contextTokens = usage.contextTokens
          if (usage?.contextWindow !== undefined) state.session.contextWindow = usage.contextWindow
        }
        // The turn boundary the timeline draws its divider on, and the one place a failed turn
        // says so in the conversation rather than only in the status chip.
        {
          const clock = this.clockOf(conversationId)
          const startedAt = clock.started.get(event.turnId)
          clock.started.delete(event.turnId)
          const durationMs =
            startedAt !== undefined && event.emittedAtMs >= startedAt ? event.emittedAtMs - startedAt : undefined
          this.emit('session/event', conversationId, {
            sessionId: conversationId,
            event: {
              type: 'result',
              is_error: event.outcome === 'failed',
              subtype: event.outcome,
              // Which turn ended (RLY-5-24). Without it a listener cannot tell an event belonging to
              // the turn it has just finished from the start of somebody else's, and drew the answer
              // a second time as another tab's.
              turnId: event.turnId,
              // How long the answer took, by the app's clock; absent when its start was not seen.
              ...(durationMs !== undefined ? { durationMs } : {}),
            },
            server: this.client.deploymentId,
          })
        }
        this.emit('session/update', conversationId, { ...state.session })
        return

      // The app restarted mid-turn and cannot say what the turn did (설계서 §8). The timeline says
      // so; resuming is a button the person presses, never something that happens.
      case 'turn.unverified':
        this.emit('session/event', conversationId, {
          sessionId: conversationId,
          event: { type: 'unverified', turnId: event.turnId, nativeSessionFound: event.nativeSessionFound === true },
          server: this.client.deploymentId,
        })
        return

      case 'permission.requested': {
        // Same fields as a snapshot's pending record, so the same reading of them.
        const request = permissionRequestOf(conversationId, event)
        this.permissions.set(event.permissionId, {
          request,
          turnId: event.turnId,
          requestHash: event.requestHash,
          options: event.options,
          generation: event.generation,
        })
        this.emit('session/permission', conversationId, {
          ...request,
          server: this.client.deploymentId,
        })
        return
      }

      case 'permission.decided':
        this.permissions.delete(event.permissionId)
        this.emit('session/permission-resolved', conversationId, {
          sessionId: conversationId,
          requestId: event.permissionId,
          server: this.client.deploymentId,
        })
        return

      case 'command.accepted':
        state.revision = event.revision
        return

      case 'command.completed':
        state.revision = event.revision
        return

      case 'command.rejected': {
        if (typeof event.currentRevision === 'number') state.revision = event.currentRevision
        // Already thrown at whoever sent it — see `absorb`.
        if (this.answeredCommands.delete(event.commandId)) return
        // A refusal of somebody else's command (the other tab, a resumed queue). It has to be
        // read somewhere, or the conversation simply stops with no reason given.
        this.emit('session/event', conversationId, {
          sessionId: conversationId,
          event: { type: 'relay', channel: 'rejected', code: event.code, text: event.message },
          server: this.client.deploymentId,
        })
        return
      }

      case 'runtime.error':
        // Shown rather than swallowed: `native_confirm_required` lands here, and the user has to
        // read that the target computer is asking for something (README §3.4). The message is the
        // sentence the app wrote for the person; the code is for the log, and only stands in when
        // there is no sentence.
        this.emit('session/event', conversationId, {
          sessionId: conversationId,
          event: { type: 'raw', text: event.message.trim() || event.code },
          server: this.client.deploymentId,
        })
        if (event.fatal) {
          state.session.status = 'failed'
          state.session.error = event.message
          this.emit('session/update', conversationId, { ...state.session })
        }
        return
    }
  }

  protected applySnapshot(
    conversationId: string,
    snapshot: ConversationSnapshotEvent,
    cursor = snapshot.seq,
  ): void {
    const session = this.remember(conversationId, snapshot, cursor)
    this.emit('session/update', conversationId, { ...session })
  }

  protected emit<C extends AgentEventChannel>(
    channel: C,
    conversationId: string,
    payload: AgentEventMap[C],
  ): void {
    const set = this.subscriptions.get(channel)
    if (!set) return
    for (const entry of set) {
      if (entry.conversationId && entry.conversationId !== conversationId) continue
      try {
        entry.handler(payload)
      } catch {
        // One bad listener does not stop the others.
      }
    }
  }
}

// ─────────────────────────────────────────────────────────────────────────────

/**
 * One `workspace.list` row as a `WorkspaceFolder`. `root` is present only when the app named it — to a
 * screen on this computer — because "not told where" is a different fact from "no folder chosen",
 * and `hasRoot` answers the second.
 */
function workspaceOf(row: RelayWorkspace): WorkspaceFolder {
  return {
    workspaceId: str(row.workspaceId),
    key: str(row.key),
    hasRoot: row.hasRoot === true,
    ...(row.root ? { root: row.root } : {}),
    ...(row.defaultRunnerId ? { defaultRunnerId: row.defaultRunnerId } : {}),
    ...(row.defaultModel ? { defaultModel: row.defaultModel } : {}),
    ...(row.defaultEffort ? { defaultEffort: row.defaultEffort } : {}),
    ...(typeof row.extraPrompt === 'string' && row.extraPrompt ? { extraPrompt: row.extraPrompt } : {}),
    ...(row.registeredAt ? { registeredAt: row.registeredAt } : {}),
  }
}

function toolCallOf(record: RelayPendingPermission) {
  const text = record.summary && record.summary !== record.toolName ? record.summary : ''
  const change = changeBlockOf(record.change)
  const content = [
    ...(text ? [{ type: 'content', content: { type: 'text', text } }] : []),
    ...(change ? [change] : []),
  ]
  return { title: text ? record.toolName : record.summary || record.toolName, ...(content.length ? { content } : {}) }
}

/** `change` as an ACP diff block, or `undefined` when it is absent or not the documented shape. */
function changeBlockOf(change: unknown): Record<string, unknown> | undefined {
  if (!change || typeof change !== 'object') return undefined
  const c = change as Partial<Record<keyof RelayPermissionChange, unknown>>
  if ((c.tool !== 'edit' && c.tool !== 'write' && c.tool !== 'patch') || typeof c.path !== 'string' || !c.path) return undefined
  if (c.omitted === 'binary' || c.omitted === 'too_large') return { type: 'diff', path: c.path, omitted: c.omitted }
  if (typeof c.newText !== 'string' || (c.oldText !== undefined && typeof c.oldText !== 'string')) return undefined
  // A patch is already a unified diff: drawn as one, not diffed again.
  if (c.tool === 'patch') return { type: 'diff', path: c.path, unified: c.newText, ...(c.truncated === true ? { truncated: true } : {}) }
  return {
    type: 'diff',
    path: c.path,
    ...(c.tool === 'edit' && typeof c.oldText === 'string' ? { oldText: c.oldText } : {}),
    newText: c.newText,
    ...(c.tool === 'write' ? { wholeFile: true } : {}),
    ...(c.truncated === true ? { truncated: true } : {}),
  }
}

/** A snapshot's pending permission record as the dialog's `PermissionRequest` (RLY-3-11). */
function permissionRequestOf(
  conversationId: string,
  record: RelayPendingPermission,
): PermissionRequest {
  return {
    sessionId: conversationId,
    requestId: record.permissionId,
    params: {
      toolName: record.toolName,
      options: record.options.map((option) => ({
        optionId: option.optionId,
        name: option.label,
        kind: isDenial(option.label) ? 'reject_once' : undefined,
      })),
      // The tool as the heading and what it would do as the body (IST-7) — `Bash` over the
      // command, rather than one line that is either the name alone or a command squeezed into it.
      // A write or edit adds its change as an ACP diff block, which the box draws as a diff.
      toolCall: toolCallOf(record),
      // RLY-4-7. Carried through rather than interpreted here: what the app says about a prompt is
      // what the box has to draw, and the two consumers (the live dialog and the palette) both read
      // it from the request.
      native: record.native === true,
      expiresAtMs: record.expiresAtMs,
      // The dialog draws a question's choices instead of the allow/deny buttons.
      ...(record.questions?.length ? { questions: record.questions } : {}),
    },
  }
}

function readList<T>(result: unknown, key: string): T[] {
  if (Array.isArray(result)) return result as T[]
  if (result && typeof result === 'object') {
    const value = (result as Record<string, unknown>)[key]
    if (Array.isArray(value)) return value as T[]
  }
  return []
}

/**
 * A [`RelayMaskedRunner`] as the `Runner` the stores and the settings screen expect (RLY-3-1).
 *
 * The fields that are missing are missing **because the protocol does not carry them**: a binary
 * path, an argument template and a base URL are things about the target computer, and design §5
 * keeps them there. The environment is carried (README §3.2) because the page edits it. They come back as empty rather than as `undefined` because the
 * `Runner` type requires them and a screen that renders `undefined` says "unknown" where it should
 * say "not your business". What is carried is what a caller actually needs — the id to name, the
 * kind and type to label, the models to offer, and `hasApiKey` to draw the credential field as
 * filled without ever holding the credential.
 */
function runnerOf(row: RelayMaskedRunner): Runner {
  const models = Array.isArray(row.models) ? row.models : []
  const account = accountOf(row)
  if (row.kind === 'http') {
    return {
      kind: 'http',
      id: str(row.runnerId),
      type: row.type as HttpRunner['type'],
      name: str(row.name),
      baseUrl: '',
      models,
      hasApiKey: row.hasApiKey === true,
      ...account,
    }
  }
  return {
    kind: 'cli',
    id: str(row.runnerId),
    type: row.type as CliRunner['type'],
    name: str(row.name),
    binary: '',
    argsTemplate: [],
    stdinMode: 'stdin',
    models,
    cwdRequired: true,
    hasApiKey: row.hasApiKey === true,
    envCount: typeof row.envCount === 'number' ? row.envCount : 0,
    env: row.env && typeof row.env === 'object' ? { ...row.env } : {},
    defaultEffort: row.defaultEffort || undefined,
    defaultMode: row.defaultMode || undefined,
    defaultModel: row.defaultModel || undefined,
    protocol: row.protocol ?? null,
    ...account,
  }
}

const BILLINGS: readonly RunnerBilling[] = ['subscription', 'metered', 'local']
const TOOL_SUPPORT: readonly RunnerToolSupport[] = ['always', 'per-model', 'opt-in', 'none']
const ONESHOT_FORMS: readonly RunnerOneshotForm[] = ['restricted', 'unrestricted']

/** P4's account fields of a projection row, each only when it holds a value the contract names. */
function accountOf(row: RelayMaskedRunner): RunnerAccount {
  const account: RunnerAccount = {}
  if (BILLINGS.includes(row.billing!)) account.billing = row.billing
  if (TOOL_SUPPORT.includes(row.tools!)) account.tools = row.tools
  if (ONESHOT_FORMS.includes(row.oneshot!)) account.oneshot = row.oneshot
  for (const key of ['managed', 'signedIn', 'limited', 'ask', 'promptInArgv'] as const) {
    if (typeof row[key] === 'boolean') account[key] = row[key]
  }
  const prices = pricesOf(row.prices)
  if (prices) account.prices = prices
  const labels = labelsOf(row.modelLabels)
  if (labels) account.modelLabels = labels
  return account
}

/** A row's `modelLabels`: only string names of a sane length; `undefined` when none is left. */
function labelsOf(value: unknown): Record<string, string> | undefined {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return undefined
  const labels: Record<string, string> = {}
  for (const [model, label] of Object.entries(value)) {
    if (typeof label === 'string' && label.trim() && label.length <= 300) labels[model] = label
  }
  return Object.keys(labels).length ? labels : undefined
}

/**
 * A row's `prices` map, or `undefined` when the row has none or any entry is not a price. Never a
 * partial map: a page writes back the whole map, so a dropped entry would be a deleted price.
 */
function pricesOf(value: unknown): Record<string, ModelPrice> | undefined {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return undefined
  const prices: Record<string, ModelPrice> = {}
  for (const [model, price] of Object.entries(value)) {
    const { inPerMTok, outPerMTok } = (price ?? {}) as Partial<ModelPrice>
    if (![inPerMTok, outPerMTok].every((n) => typeof n === 'number' && Number.isFinite(n) && n >= 0)) return undefined
    prices[model] = { inPerMTok: inPerMTok!, outPerMTok: outPerMTok! }
  }
  return prices
}

const USAGE_KEYS = [
  'contextTokens',
  'contextWindow',
  'inputTokens',
  'outputTokens',
  'cacheReadTokens',
  'cacheWriteTokens',
  'costUsd',
] as const satisfies readonly (keyof TurnUsage)[]

/**
 * A `usage` object as the contract documents it (README §4.2): the seven keys, each a finite
 * number or absent. Anything else is dropped; `undefined` when nothing is left.
 */
function usageOf(value: unknown): TurnUsage | undefined {
  if (!value || typeof value !== 'object') return undefined
  const usage: TurnUsage = {}
  for (const key of USAGE_KEYS) {
    const n = (value as Record<string, unknown>)[key]
    if (typeof n === 'number' && Number.isFinite(n)) usage[key] = n
  }
  return Object.keys(usage).length ? usage : undefined
}

/** One `runners.probe` row as the `Candidate` the settings screen adopts. */
function candidateOf(row: RelayRunnerCandidate): Candidate {
  if (row.kind === 'http') {
    return {
      kind: 'http',
      type: row.type as Extract<Candidate, { kind: 'http' }>['type'],
      displayName: str(row.name),
      // The preset's own address, which is a constant of the target app's build. A CLI candidate
      // has no equivalent: its path is the machine's, so it is not sent and not shown.
      baseUrl: str(row.baseUrl),
      models: Array.isArray(row.models) ? row.models : [],
      ...(row.needsKey === true ? { needsKey: true } : {}),
    }
  }
  return {
    kind: 'cli',
    type: row.type as Extract<Candidate, { kind: 'cli' }>['type'],
    displayName: str(row.name),
    binaryPath: '',
    versionOutput: typeof row.version === 'string' ? row.version : undefined,
  }
}

/** The placeholder the app's own settings window shows for a secret it will not repeat. */
const SECRET_PLACEHOLDER = /^[•*]+$/

/**
 * A `Runner` as the spec §3.2 lets a page send.
 *
 * Two things are dropped on purpose. The **command line of a preset type** — the target app
 * rewrites it from its own table anyway, so sending one would only raise a dialog for nothing;
 * `execCommand` goes only for `custom`, which is the case the dialog exists for. And a **secret
 * that is only a placeholder**: the relay never showed this browser a real one, so a string of
 * bullets is the app's own redaction coming back, and sending it would store the bullets.
 * Omitting `apiKey` is what the contract reads as "keep the stored one".
 */
function specOf(runner: Runner): RelayRunnerSpec {
  // The whole list, not `models[0]` (RLY-5-75). The model editor writes through this call, so the
  // single-model field it used to send is why ticking three saved one.
  const spec: RelayRunnerSpec = { type: runner.type, name: runner.name, models: runner.models ?? [] }
  if (runner.kind === 'http') {
    if (runner.baseUrl) spec.baseUrl = runner.baseUrl
    if (runner.apiKey && !SECRET_PLACEHOLDER.test(runner.apiKey)) spec.apiKey = runner.apiKey
    if (runner.toolsSwitch) spec.tools = runner.toolsSwitch
    if (runner.maxOutputTokens !== undefined) spec.maxOutputTokens = runner.maxOutputTokens
    return spec
  }
  // A runner update replaces the stored runner, so the effort rides along whenever one is set.
  if (runner.defaultEffort) spec.defaultEffort = runner.defaultEffort
  if (runner.defaultMode) spec.defaultMode = runner.defaultMode
  if (runner.type === 'custom') {
    spec.execCommand = [runner.binary, ...(runner.argsTemplate ?? [])].filter((part) => !!part)
  } else if (runner.binary) {
    spec.binary = runner.binary
  }
  const env = runner.env ?? {}
  if (Object.keys(env).length) {
    spec.env = Object.fromEntries(
      Object.entries(env).map(([key, value]) => [
        key,
        // An empty value is the contract's "keep what is stored", which is also the only thing a
        // browser holding a redacted value can truthfully say.
        SECRET_PLACEHOLDER.test(value) ? '' : value,
      ]),
    )
  }
  return spec
}

/** `settings.get`/`settings.put`'s answer as the store's `SessionSettings`. */
function sessionSettingsOf(result: unknown): SessionSettings {
  const session =
    result && typeof result === 'object'
      ? ((result as Record<string, unknown>)['session'] as Record<string, unknown> | undefined)
      : undefined
  const runnerId = session?.['defaultRunnerId']
  // RLY-3-8. Whether the target computer holds a credential for this server at all — the MCP token
  // is minted or adopted over there, and the browser is told only "configured", never the token.
  const mcp =
    result && typeof result === 'object'
      ? ((result as Record<string, unknown>)['mcp'] as Record<string, unknown> | undefined)
      : undefined
  return {
    idleTimeoutMin: typeof session?.['idleTimeoutMin'] === 'number' ? session['idleTimeoutMin'] : 0,
    connectMcp: session?.['connectMcp'] !== false,
    // Only for this computer's own browser (RLY-5-122); to anyone else `hasDefaultCwd` is all the
    // answer says (design §5).
    defaultCwd: readString(result, 'defaultCwd'),
    defaultRunnerId: typeof runnerId === 'string' ? runnerId : undefined,
    mcpConfigured: mcp?.['configured'] === true,
    ...rolesOf(session?.['roles']),
  }
}

/** `session.roles` (P4), each role only when it names a runner. Nothing at all from a P3 app. */
function rolesOf(value: unknown): { roles?: RoleDefaults } {
  if (!value || typeof value !== 'object') return {}
  const roles: RoleDefaults = {}
  for (const role of ['chat', 'work', 'screen'] as const) {
    const choice = (value as Record<string, unknown>)[role] as Record<string, unknown> | null | undefined
    if (typeof choice?.['runnerId'] !== 'string' || !choice['runnerId']) continue
    roles[role] = { runnerId: choice['runnerId'], ...(typeof choice['model'] === 'string' && choice['model'] ? { model: choice['model'] } : {}) }
  }
  return { roles }
}

function readBoolean(result: unknown, key: string): boolean {
  if (typeof result === 'boolean') return result
  if (result && typeof result === 'object') {
    return (result as Record<string, unknown>)[key] === true
  }
  return false
}

function readString(result: unknown, key: string): string {
  if (typeof result === 'string') return result
  if (result && typeof result === 'object') {
    const value = (result as Record<string, unknown>)[key]
    if (typeof value === 'string') return value
  }
  return ''
}

function str(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

/** Epoch ms from either shape the app has sent for `updatedAt` — a number or an ISO string. */
function millis(value: number | string | undefined): number | undefined {
  if (typeof value === 'number') return Number.isFinite(value) ? value : undefined
  if (typeof value !== 'string' || !value) return undefined
  const parsed = Date.parse(value)
  return Number.isNaN(parsed) ? undefined : parsed
}

/** The relay's conversation state names, mapped onto the store's five. */
function statusOf(state: string): SessionStatus {
  switch (state) {
    case 'starting':
      return 'starting'
    case 'running':
      return 'running'
    case 'failed':
      return 'failed'
    case 'ended':
    case 'stopped':
    case 'exited':
      return 'exited'
    default:
      return 'idle'
  }
}

/** ACP names the refusing choice; anything else is an approval. */
function isDenial(label: string): boolean {
  return /reject|deny|no/i.test(label)
}

export { COMMAND_TTL_MS }

/**
 * Turns as NDJSON `relay` lines. The stream id is the one a live delta of the same turn carries
 * (`<turnId>:<channel>`), so a turn split across two history pages — or still being streamed —
 * joins into one bubble in `push()` instead of showing as two (IST-26).
 */
function transcriptOf(turns: ConversationTurn[], page: { cutStart?: boolean; openEnd?: boolean } = {}): string {
  return turns
    .flatMap((turn, i) => {
      const lines = turnLines(turn)
      // The divider a live `turn.ended` draws, with how long the answer took. Not for the last turn
      // of an older page that the newer page continues: its end is drawn there, once.
      const ended = turn.role !== 'user' && typeof turn.endedAtMs === 'number'
      if (!ended || (page.openEnd && i === turns.length - 1)) return lines
      const start = answerStartOf(turns, i, !!page.cutStart)
      const durationMs = start !== undefined && turn.endedAtMs! >= start ? turn.endedAtMs! - start : undefined
      const outcome = turn.outcome ?? 'completed'
      return [
        ...lines,
        {
          type: 'result',
          is_error: outcome === 'failed',
          subtype: outcome,
          turnId: turn.turnId,
          ...(durationMs !== undefined ? { durationMs } : {}),
        },
      ]
    })
    .map((line) => JSON.stringify(line))
    .join('\n')
}

/**
 * When the answer in `turns[i]` started: its question's recording when the question is the turn
 * right before, else the turn's own start. Unknown for a page's first turn when older events
 * exist (`cutStart`): its `turn.started` may lie before the page, and its start is then a guess.
 */
function answerStartOf(turns: ConversationTurn[], i: number, cutStart: boolean): number | undefined {
  const turn = turns[i]!
  const prev = turns[i - 1]
  if (prev?.role === 'user' && prev.startedAtMs && prev.startedAtMs <= turn.startedAtMs) return prev.startedAtMs
  if (i === 0 && cutStart) return undefined
  return turn.startedAtMs || undefined
}

/** One turn's own lines: its text and the calls between, as the live view drew them. */
function turnLines(turn: ConversationTurn): Record<string, unknown>[] {
  const channel = turn.role === 'user' ? 'user' : 'assistant'
  const streamId = `${turn.turnId}:${channel}`
  // IST-37. The pieces as the live view drew them: text split where a call came between, and
  // each call as the line a live `conversation.tool-call` becomes. The text pieces keep one
  // stream id — the call rows between them are what keeps them apart, as they do live. An
  // older app sends only the joined `text`.
  if (!turn.parts?.length) {
    return [{ type: 'relay', channel, text: turn.text, streamId }]
  }
  return turn.parts.flatMap((part): Record<string, unknown>[] => {
    if (part.kind === 'text') {
      if (!part.text.trim()) return []
      // A sub-agent's text is a stream of its own, as it is live.
      if (part.parentToolUseId) {
        return [
          { type: 'relay', channel, text: part.text, streamId: `${streamId}:${part.parentToolUseId}`, parentToolUseId: part.parentToolUseId },
        ]
      }
      return [{ type: 'relay', channel, text: part.text, streamId }]
    }
    const call = {
      type: 'relay',
      channel: 'tool-call',
      toolUseId: part.toolUseId,
      toolName: part.name,
      input: part.input,
      truncated: !!part.inputTruncated,
      // P4 — as a live call carries it, so a host tool's result that arrives after a reload
      // still reaches `onToolFinished` as the host's.
      ...(part.source === 'host' ? { source: 'host' } : {}),
      ...(part.subagent ? { subagent: true } : {}),
      ...(part.parentToolUseId ? { parentToolUseId: part.parentToolUseId } : {}),
    }
    // The output is not in the snapshot, but whether there was one is: without it a finished
    // conversation would show every call as still running.
    if (part.ok === undefined) return [call]
    return [call, { type: 'relay', channel: 'tool-result', toolUseId: part.toolUseId, ok: part.ok, text: '' }]
  })
}

// Declared in `relay/transportShared.ts`; re-exported here so `transport/index.ts` and the tests import
// them from the transport they are thrown by.
export {
  AgentFeatureUnsupportedError,
  RelayCommandRejectedError,
  bindingOf,
} from '../relay/transportShared'
export type { RelayChannel } from '../relay/transportShared'

/** Helpers the store adapter reuses: one `AgentSession.status` mapping, not two. */
export { statusOf, isDenial, millis, readList, workspaceOf, permissionRequestOf }
