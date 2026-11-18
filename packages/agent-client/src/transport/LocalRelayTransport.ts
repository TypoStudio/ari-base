// AgentTransport over the loopback relay app on this computer (RLY-2-9).
//
// Every method here is one of the inner commands of desktop/protocol/README.md §3.2, or one of the
// four read routes of the loopback surface. The map, in the order of the contract:
//
//   startSession            conversation.start          sendPrompt        conversation.prompt
//   interruptSession        conversation.interrupt      stopSession       conversation.stop
//   resumeSession           conversation.resume         setSessionModel   conversation.set-model
//   setSessionMode          conversation.set-mode       respondPermission permission.respond
//   dispatchJob             job.dispatch                cancelJob         job.cancel
//   listRunners             runners.list                capabilities()    GET /v1/capabilities
//   probeRunners            runners.probe               testRunner        runners.test
//   addRunner               runners.add                 updateRunner      runners.update
//   removeRunner            runners.remove              getSessionSettings settings.get
//   setSessionSettings      settings.put
//   readTemplate            templates.get               writeTemplate     templates.put
//   readDefaultTemplate     templates.get (fallback)    listTriggerState  trigger.list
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
//   - `unsupported` — v1 has no command for it yet.
//
// Conversation ↔ session: the contract's `conversationId` is the store's `AgentSession.id`, and
// the snapshot is what an `AgentSession` is built from. `revision` is tracked per conversation
// because every state-changing command has to carry the last one seen (§3.3) — sending `null`
// there is the two-tabs bug that rule exists to prevent.

import {
  RelayClient,
  RelayError,
  COMMAND_TTL_MS,
  type ConversationRead,
  type ConversationSummary,
} from '@/agent/relay/client'
import { EventPoller } from '@/agent/relay/poll'
// RLY-4-5. These used to be declared in this file. They moved to `transportShared.ts` when
// `RemoteRelayTransport` arrived and needed the same ones — the two error classes above all, which
// callers `instanceof` against (`utils/agentErrorMessage.ts`), so there has to be exactly one of
// each no matter which transport threw. They are re-exported at the bottom of this file, so every
// existing import site is untouched.
import {
  ALL_FEATURES,
  AgentFeatureUnsupportedError,
  RelayCommandRejectedError,
  SUPPORT_VALUES,
  bindingOf,
  buildInnerCommand,
  laterCursor,
  nativeOnly,
  pathScope,
  sendWithAckRecovery,
  unsupported,
  type RelayChannel,
  type ShareResult,
} from '@/agent/relay/transportShared'
import {
  CONTROL_CONVERSATION_ID,
  type CommandBindingFrame,
  type ConversationSnapshotEvent,
  type ConversationTurn,
  type HistoryCursor,
  type InnerCommand,
  type InnerEvent,
  type MetricsSnapshot,
  type PermissionOption as RelayPermissionOption,
  type RelayMaskedRunner,
  type RelayPendingPermission,
  type RelayRunnerCandidate,
  type RelayRunnerSpec,
  type WorkspaceGitDiffSide,
} from '@/agent/relay/protocol'
import type {
  AgentCapabilities,
  AgentEventChannel,
  AgentEventHandler,
  AgentEventMap,
  AgentFeature,
  AgentFeatureSupport,
  AgentSession,
  AgentTransport,
  BranchResult,
  Candidate,
  ChangedFile,
  GitLog,
  GitLogCommit,
  GitLogRepo,
  GitLogWorktree,
  CliRunner,
  CliSession,
  DiffTarget,
  DispatchArgs,
  FileProposal,
  HttpRunner,
  IssueChanges,
  IssueGitStatus,
  IssueStage,
  Job,
  JobLogStream,
  PermissionAnswer,
  PermissionRequest,
  ProjectMapping,
  RepoChanges,
  RepoStatus,
  Runner,
  SessionRunner,
  SessionSettings,
  SessionStatus,
  StageOptions,
  RunnerAskArgs,
  StartSessionArgs,
  TaskResult,
  TemplateKind,
  TestResult,
  TriggerRunningJob,
  TriggerSkippedJob,
  TriggerState,
  Unsubscribe,
  QuickChatStartArgs,
  QuickChatTransport,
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
 * The answer to `draft.take` (RLY-3-9) — the composer text a third-party page asked for, plus the
 * origin it said it was. `sourceOrigin` is a claim the relay app records and does not check.
 */
/**
 * One row of `workspace.list` (README §3.2). **No `root`** — the target computer says whether a
 * folder is registered, never where it is (design §5).
 */
export interface RelayWorkspace {
  workspaceId: string
  orgId: string | null
  projectPrefix: string
  defaultRunnerId: string | null
  defaultModel: string | null
  /** IST-111 — absent from an app that predates it. */
  defaultEffort?: string | null
  hasRoot: boolean
  /**
   * Where the checkout is, **only** when this browser is on the target computer (RLY-5-55).
   *
   * Design §5 withholds a *remote* absolute path, so the app answers this one by road: the loopback
   * is told, the relayed road is not. Absent therefore means "not this browser's to see" rather
   * than "not set" — `hasRoot` is the question about existence.
   */
  root?: string
  registeredAt: string
}

export interface RelayDraft {
  issueCode: string
  text: string
  sourceOrigin: string | null
  createdAtMs: number
}

export class LocalRelayTransport implements AgentTransport, QuickChatTransport {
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
  protected readonly jobs = new Map<string, Job>()
  protected readonly jobLogs = new Map<string, string>()
  protected readonly pollers = new Map<string, EventPoller>()
  /**
   * Where the next older page of each restored transcript starts (IST-26); `null` once the start
   * is on screen. Set by `readSessionTranscript`, moved back by `readOlderTranscript`.
   */
  private readonly historyCursors = new Map<string, HistoryCursor | null>()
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
   * `projectPrefix` (upper case) → `workspaceId`, from the last `workspace.list` (RLY-3-3).
   *
   * Cached because a list of thirty issue rows would otherwise ask for the registry thirty times,
   * and null rather than empty so "never asked" and "asked, and there are none" stay apart — the
   * second is a real answer and must not send another round trip per row.
   */
  protected workspacesByPrefix: Map<string, string> | null = null

  /**
   * Told when the loopback itself is the problem — the app is gone, or the approval was revoked.
   * `agentTargetStore` sets it, so design §2's `연결 안 됨` / `다시 인증 필요` appears while the
   * user is looking at a conversation rather than only after the next manual refresh.
   */
  onConnectionTrouble: ((error: RelayError) => void) | null = null

  /**
   * RLY-4-5: typed as [`RelayChannel`] rather than as `RelayClient`. Every member of the class
   * below reaches its target through the nine members of that interface, which is what makes
   * `RemoteRelayTransport` a subclass with four overrides rather than a second copy of this
   * engine. The loopback client still satisfies it structurally; nothing about this transport
   * changed.
   */
  constructor(readonly client: RelayChannel) {
    const scope = pathScope<ConversationState, PendingPermission, Subscription>(
      client.deploymentId,
      client.deviceId,
    )
    this.conversations = scope.conversations
    this.permissions = scope.permissions
    this.cursors = scope.cursors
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
   * `metrics.get` — this app's diagnostics for this deployment (RLY-5-6, design §9).
   *
   * Not part of `AgentTransport`: it is not a capability a screen gates on, it is a number a status
   * tooltip shows. `RemoteRelayTransport` inherits this method and **must not use it** — a relayed
   * control command's answer rides on the device's ack, which no browser route serves, so the store
   * reads `GET /api/agent/relay/usage` for a remote target instead. See `agentTargetStore`.
   *
   * Every field is read defensively: an older app answers a shorter object, and a missing counter
   * is `0` rather than a reason to show nothing.
   */
  async metrics(): Promise<MetricsSnapshot> {
    const result = await this.control('metrics.get', {})
    const row = (result && typeof result === 'object' ? result : {}) as Record<string, unknown>
    const num = (key: string): number => (typeof row[key] === 'number' ? (row[key] as number) : 0)
    const opt = (key: string): number | null =>
      typeof row[key] === 'number' ? (row[key] as number) : null
    return {
      commandToFirstEventP50Ms: opt('commandToFirstEventP50Ms'),
      commandToFirstEventP95Ms: opt('commandToFirstEventP95Ms'),
      commandToFirstEventSamples: num('commandToFirstEventSamples'),
      pollRequestsTotal: num('pollRequestsTotal'),
      pollRequestsPerMinute: num('pollRequestsPerMinute'),
      pollWaitTotalMs: num('pollWaitTotalMs'),
      outboxPendingBytes: num('outboxPendingBytes'),
      outboxPendingItems: num('outboxPendingItems'),
      acksPending: num('acksPending'),
      reconnectAttempts: num('reconnectAttempts'),
      reconnectSuccesses: num('reconnectSuccesses'),
      leaseRenewOk: num('leaseRenewOk'),
      leaseRenewFail: num('leaseRenewFail'),
      commandsRelayedTotal: num('commandsRelayedTotal'),
      eventsUploadedTotal: num('eventsUploadedTotal'),
    }
  }

  // ── 2. Runner / project metadata ───────────────────────────────────────────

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
   * shipped presets — a custom command line, an environment variable that is not credential
   * shaped, an unfamiliar base URL — puts a dialog up over there, and design §8 forbids satisfying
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

  /** `runners.ask` (RLY-5-106). Absent fields stay absent: the app reads a missing model as "default". */
  async askRunner(args: RunnerAskArgs): Promise<string> {
    const result = (await this.control('runners.ask', {
      runnerId: args.runnerId,
      model: args.model || undefined,
      prompt: args.prompt,
      attachmentIds: args.attachmentIds?.length ? args.attachmentIds : undefined,
      effort: args.effort || undefined,
    })) as Record<string, unknown> | undefined
    return typeof result?.['text'] === 'string' ? (result['text'] as string) : ''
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

  // ── Project mappings ───────────────────────────────────────────────────────
  //
  // On a relay target **a mapping is a workspace** (RLY-3-11). The desktop shell's mapping is
  // `(prefix, org) -> absolute path`; the relay's registry is `(prefix, org) -> wks_ id`, with the
  // path held on the target computer and never sent (design §5). The three methods below are that
  // one registry seen through the older interface, so `capabilities.projects: direct` is true rather
  // than the false claim RLY-3-10 recorded as D-1 — three methods that threw while the app said the
  // feature worked.
  //
  // What a relay cannot do is *create* one from here: a new mapping needs a folder chosen in the
  // dialog on that computer (`workspace.register-root`), and design §8 forbids satisfying that
  // remotely. That case is the typed `native` refusal, not `unsupported` — the difference between
  // "go and finish this over there" and "this cannot be done at all".

  async listProjectMappings(): Promise<ProjectMapping[]> {
    const workspaces = await this.listWorkspaces()
    return workspaces.map(mappingOf)
  }

  /**
   * `workspace.set-defaults` — the runner, model and extra prompt a project starts with.
   *
   * The folder is not among them and cannot be: it is not a field of this command, and the only
   * input that grants one is the picker on the target computer. A mapping for a prefix the target
   * has never registered is therefore `native` rather than a create.
   */
  async setProjectMapping(mapping: ProjectMapping): Promise<ProjectMapping> {
    const workspaceId = await this.workspaceForMapping(mapping)
    // `?? ''`, not the bare value (RLY-5-56). `JSON.stringify` drops an `undefined` key, and an
    // absent field means "leave what is stored" on the app side — so a mapping whose runner the user
    // has just set back to 기본 runner… would arrive saying nothing about the runner, and the old one
    // would survive. This call is a whole-mapping write, so a field it does not carry is a field the
    // user cleared, and the empty string is how that is said out loud.
    const result = await this.control('workspace.set-defaults', {
      workspaceId,
      defaultRunnerId: mapping.defaultRunnerId ?? '',
      defaultModel: mapping.defaultModel ?? '',
      extraPrompt: mapping.extraPrompt ?? '',
      defaultEffort: mapping.defaultEffort ?? '',
    })
    // The answer is the stored row, which is the one that says what actually happened.
    return mappingOf((result ?? {}) as RelayWorkspace)
  }

  async removeProjectMapping(prefix: string, orgId?: string): Promise<void> {
    const workspaceId = await this.workspaceForMapping({ prefix, orgId })
    await this.control('workspace.remove', { workspaceId })
    // The cached prefix index named a workspace that is gone; the next lookup has to re-read.
    this.workspacesByPrefix = null
  }

  /**
   * The `wks_` id behind a mapping, or the refusal that says where to finish the job.
   *
   * A prefix the target has no workspace for is `folderPick`/`native`: the registry entry is created
   * by choosing a folder over there, so the user is sent to that computer rather than told the
   * feature does not exist.
   */
  protected async workspaceForMapping(mapping: {
    prefix: string
    orgId?: string
    workspaceId?: string
  }): Promise<string> {
    if (mapping.workspaceId) return mapping.workspaceId
    const prefix = mapping.prefix.trim().toUpperCase()
    if (!this.workspacesByPrefix) await this.listWorkspaces()
    const hit = this.workspacesByPrefix?.get(prefix)
    if (hit) return hit
    // Registered while this tab was open is the ordinary miss; re-read once before giving up.
    await this.listWorkspaces()
    const found = this.workspacesByPrefix?.get(prefix)
    if (found) return found
    throw new AgentFeatureUnsupportedError('folderPick', 'native')
  }

  /**
   * There is no picker here and there never will be: a browser cannot put a dialog on another
   * machine's screen, and a path it typed would be a grant it awarded itself. Use
   * [`registerProjectRoot`](LocalRelayTransport.registerProjectRoot), which asks the *app* to put
   * one up.
   */
  async pickFolder(): Promise<string | null> {
    return nativeOnly('folderPick')
  }

  /**
   * `workspace.register-root` — asks the target computer to open its folder chooser (RLY-5-53).
   *
   * The command carries **no path**, in either direction: the dialog over there is the only input,
   * and `workspace.list` answers `hasRoot` rather than a root, so this browser never learns the
   * directory it just registered. That is the whole safety property, and it is why sending this
   * from a browser is sound — the app decides what a folder is, exactly as it does for its own
   * window.
   *
   * Nothing sent it before. The button that would have was gated on being the target computer's own
   * Tauri window, which a browser never is, so the app's handler was unreachable and a project
   * mapping could not be created at all from a browser (RLY-5-53).
   *
   * A cancelled or unshowable dialog comes back as `native_confirm_required`, which is the honest
   * answer for a *remote* browser: nobody is sitting at that machine to answer it.
   */
  async registerProjectRoot(mapping: {
    prefix: string
    orgId?: string
    workspaceId?: string
  }): Promise<ProjectMapping> {
    const known = this.workspacesByPrefix?.get(mapping.prefix) ?? mapping.workspaceId
    const result = await this.control('workspace.register-root', {
      // One of the two, never both: the id when this mapping already has a workspace, the prefix
      // when this is its first root.
      ...(known ? { workspaceId: known } : { projectPrefix: mapping.prefix, orgId: mapping.orgId }),
    })
    // The prefix index now names a workspace that may not have existed a moment ago.
    this.workspacesByPrefix = null
    return mappingOf((result ?? {}) as RelayWorkspace)
  }

  /**
   * `workspace.pick-folder` — the quick chat's 폴더 선택 (IST-6).
   *
   * Same rule as `registerProjectRoot`: the dialog is on the target computer and no path comes
   * back, only a `fld_` handle to start the quick chat with. `name` arrives only when this browser
   * is on that computer. A cancelled dialog is `native_confirm_required`, not null — the app cannot
   * tell a cancel from nobody being there, and neither can this side.
   */
  async pickWorkFolder(): Promise<{ id: string; name?: string } | null> {
    const result = (await this.control('workspace.pick-folder', {})) as
      | { folderId?: string; name?: string }
      | null
    return result?.folderId ? { id: result.folderId, name: result.name || undefined } : null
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
      },
    })
    return sessionSettingsOf(result)
  }

  /** `settings.pick-default-cwd` (RLY-5-122). See `AgentTransport.pickDefaultCwd`. */
  async pickDefaultCwd(opts: { clear?: boolean } = {}): Promise<SessionSettings> {
    const result = await this.control('settings.pick-default-cwd', opts.clear ? { clear: true } : {})
    return sessionSettingsOf(result)
  }

  async readTemplate(kind: TemplateKind): Promise<string> {
    const result = await this.control('templates.get', { templateId: kind })
    return readString(result, 'body')
  }

  async readDefaultTemplate(kind: TemplateKind): Promise<string> {
    const result = await this.control('templates.get', {
      templateId: kind,
      fallbackToDefault: true,
    })
    return readString(result, 'body')
  }

  async writeTemplate(kind: TemplateKind, content: string): Promise<void> {
    await this.control('templates.put', { templateId: kind, scope: 'user', body: content })
  }

  // ── 3. Conversation / job queries ──────────────────────────────────────────

  /** `GET /v1/conversations` — the conversations this deployment's session may see (D8). */
  async listSessions(): Promise<AgentSession[]> {
    const rows = await this.guard(() => this.client.listConversations())
    const sessions: AgentSession[] = []
    for (const row of rows) {
      const known = !!row.conversationId && this.conversations.has(row.conversationId)
      const session = this.rememberSummary(row)
      if (!session) continue
      sessions.push(session)
      // A conversation the app started on its own (a trigger job) is first seen here, after the
      // stores subscribed — so it gets its loop now, from the row's position, or its status would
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
    // IST-69. The transcript covers everything up to `cursor`, so the live loop starts there.
    // Without it the loop started from the beginning after a reload and replayed the whole log as
    // live events — and the live path drops `user` deltas, so the replay appended answers only.
    void this.ensurePoller(sessionId, { generation: snapshot.generation, seq: cursor })
    return transcriptOf(snapshot.turns)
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
    return { text: transcriptOf(page.turns), more: page.before !== null }
  }

  /**
   * `workspace.cli-sessions` — the conversations the CLI already has for one checkout (RLY-3-11).
   *
   * `target` is a `wks_` id, a project prefix or an issue code on this transport, never a path: the
   * desktop command took an unchecked `cwd` and would read any directory's CLI history, and the
   * relay replaces that argument with an id the target resolves through its own registry. A
   * workspace with no folder chosen answers `native_confirm_required`, which arrives here as the
   * typed `native` refusal rather than as an empty list.
   */
  async listCliSessions(target: string, limit = 30): Promise<CliSession[]> {
    const workspaceId = await this.workspaceIdFor(target)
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

  /**
   * `job.list` (RLY-3-4) — this server's jobs as the app holds them, masked.
   *
   * The answer replaces the two absolute log paths and the pid with `workspaceId`, so a record
   * from here is not the same shape as the desktop's: `stdoutLog`/`stderrLog` are simply absent,
   * and `readJobLog` is how the contents are reached instead.
   *
   * The live map is still merged in, because `job.progress` may have moved a job on since the
   * list was taken and the newer state is the true one.
   */
  async listJobs(): Promise<Job[]> {
    const result = await this.control('job.list', {})
    for (const job of readList<Job>(result, 'jobs')) {
      this.jobs.set(job.id, { ...this.jobs.get(job.id), ...job })
    }
    return [...this.jobs.values()]
  }

  async getJob(jobId: string): Promise<Job | null> {
    try {
      const job = (await this.control('job.get', { jobId })) as Job | null
      if (!job?.id) return this.jobs.get(jobId) ?? null
      const merged = { ...this.jobs.get(jobId), ...job }
      this.jobs.set(jobId, merged)
      return merged
    } catch (error) {
      // A job this app never had is `job_not_found`, which is a "no" rather than a failure — the
      // caller asked whether it exists. Anything else is a real fault and travels.
      if (error instanceof RelayCommandRejectedError && error.rejectionCode === 'job_not_found') {
        return null
      }
      throw error
    }
  }

  /**
   * `job.log` — the tail of the job's own log file on the target computer.
   *
   * The path is not an argument: it comes off the job record over there. `tailBytes` is a request
   * and the app caps it at 256 KiB, so asking for more is not an error and does not get more.
   *
   * Falls back to what the progress events carried when the job has no file yet — a job that only
   * ever streamed has its output here and nowhere else.
   */
  async readJobLog(jobId: string, stream: JobLogStream, tailBytes?: number): Promise<string> {
    const result = (await this.control('job.log', { jobId, stream, tailBytes })) as {
      text?: string
    } | null
    const text = typeof result?.text === 'string' ? result.text : ''
    if (text) return text
    const streamed = this.jobLogs.get(jobId) ?? ''
    return tailBytes && streamed.length > tailBytes ? streamed.slice(-tailBytes) : streamed
  }

  /**
   * `trigger.list` — what the relay app is running and which queued jobs it skipped and why
   * (RLY-3-7, IST-23). A read, so a control command with no arguments and no revision.
   */
  async listTriggerState(): Promise<TriggerState> {
    const result = await this.control('trigger.list', {})
    return {
      running: readList<TriggerRunningJob>(result, 'running'),
      // IST-23. An app from before IST-23 answers no such field; it reads as nothing skipped.
      skipped: readList<TriggerSkippedJob>(result, 'skipped'),
      // RLY-3-11 — an app with no trigger worker answers empty lists and `false`, because
      // "nothing is held up" and "nobody could be asked" are different facts and were
      // being drawn as the same screen (D-9). An answer with no such field is an older app, which
      // only ever answered when it *had* a worker.
      workerActive: readBoolean(result, 'workerActive') || !('workerActive' in ((result ?? {}) as object)),
    }
  }

  /** `trigger.poll-now` (IST-28). See `AgentTransport.pollTriggersNow`. */
  async pollTriggersNow(): Promise<void> {
    await this.control('trigger.poll-now', {})
  }

  /**
   * `draft.take` — the text a `sitk://draft` link left in the relay app (RLY-3-9).
   *
   * Not on `AgentTransport`: the draft hand-off is what a relay target has *instead of* the
   * desktop shell's widget bridge (`widget_open_agent`), so there is no second implementation for
   * the interface to abstract over. `web/src/agent/relay/draft.ts` is the only caller.
   *
   * Once-only by contract — the app deletes the draft as it answers — so a second call rejects
   * with `draft_not_found` and that is a `RelayCommandRejectedError`, not an empty answer.
   */
  async takeDraft(draftId: string): Promise<RelayDraft> {
    const result = await this.control('draft.take', { draftId })
    const row = (result && typeof result === 'object' ? result : {}) as Record<string, unknown>
    return {
      issueCode: typeof row['issueCode'] === 'string' ? row['issueCode'] : '',
      text: typeof row['text'] === 'string' ? row['text'] : '',
      // The origin the page *claimed*. Kept nullable rather than defaulted to the page's own
      // origin: "we do not know where this came from" and "it came from here" are different
      // things to put in front of a user.
      sourceOrigin: typeof row['sourceOrigin'] === 'string' ? row['sourceOrigin'] : null,
      createdAtMs: typeof row['createdAtMs'] === 'number' ? row['createdAtMs'] : 0,
    }
  }

  // ── 4. Message / control commands ──────────────────────────────────────────

  async startSession(args: StartSessionArgs): Promise<AgentSession> {
    const conversationId = this.client.newId('conv_')
    // `null` is fixed for a new conversation: there is no revision to compare against (§3.3).
    await this.send(conversationId, 'conversation.start', 0, null, {
      kind: args.issueCode ? 'issue' : 'quick',
      orgId: '',
      workspaceId: args.cwd ?? '',
      runnerId: args.runnerId,
      model: args.model ?? '',
      mode: args.permissionMode ?? '',
      issueCode: args.issueCode,
      title: args.title ?? args.issueTitle,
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

  // ── 4b. Quick chat (RLY-3-6) ───────────────────────────────────────────────
  //
  // The loop runs on the target computer, so what is here is four commands and nothing else: a
  // conversation, a question, a decision and a launch. Everything the turn does comes back as
  // events — which is what lets the tab be closed while it runs.

  async startQuickChat(args: QuickChatStartArgs): Promise<string> {
    const conversationId = this.client.newId('conv_')
    await this.send(conversationId, 'conversation.start', 0, null, {
      kind: 'quick',
      orgId: args.orgId,
      // A registered workspace or a picked folder (IST-6); empty is the app's configured default.
      workspaceId: args.workspaceId ?? '',
      runnerId: args.runnerId,
      model: args.model ?? '',
      mode: args.permissionMode ?? '',
      title: args.title,
    })
    const { snapshot, cursor } = await this.snapshot(conversationId)
    this.remember(conversationId, snapshot, cursor)
    return conversationId
  }

  async sendQuickPrompt(
    conversationId: string,
    text: string,
    browserTabId: string,
    attachmentIds?: string[],
  ): Promise<void> {
    await this.mutate(conversationId, 'conversation.prompt', {
      text,
      attachmentIds: attachmentIds?.length ? attachmentIds : undefined,
      // Omitted rather than sent empty: an empty string would name a tab that does not exist,
      // and the app would then address a navigation to nobody with a value that looks like a tab.
      browserTabId: browserTabId || undefined,
    })
  }

  async interruptQuickChat(conversationId: string): Promise<void> {
    await this.interruptSession(conversationId)
  }

  async approveQuickProposal(
    conversationId: string,
    proposalId: string,
    decision: 'allow' | 'deny',
    browserTabId?: string,
  ): Promise<void> {
    // `expectedRevision: null` is fixed by the contract: races are settled by "first decision
    // wins", so a revision check here would refuse the second tab for the wrong reason.
    await this.decide(conversationId, 'quick.approve', {
      proposalId,
      decision,
      // Omitted rather than sent empty, as on `conversation.prompt`: an empty string would name a
      // tab that does not exist (RLY-5-2).
      browserTabId: browserTabId || undefined,
    })
  }

  async startQuickIssueWork(
    conversationId: string,
    proposalId: string,
    browserTabId?: string,
  ): Promise<void> {
    await this.decide(conversationId, 'quick.start-issue-work', {
      proposalId,
      browserTabId: browserTabId || undefined,
    })
  }

  /** A conversation command that carries no `expectedRevision` (README §3.2, 빠른대화). */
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

  /**
   * `job.dispatch`. The directory is a `workspaceId` and never a path (design §5).
   *
   * `DispatchArgs.workspaceId` is what a caller on this transport should set; `cwd` is accepted
   * as the same thing because that is what an `AgentSession` on this transport already carries
   * (`listSessions` puts the workspace id there), and a prefix is resolved through the registry.
   *
   * The accumulated `messages` are deliberately not sent: the contract has no field for them, and
   * a follow-up turn is continued by `previousSessionId` — the runner resumes its own session, so
   * the transcript does not have to travel back to the machine that is holding it.
   */
  async dispatchJob(args: DispatchArgs): Promise<Job> {
    const requestedJobId = this.client.newId('job_')
    // Three sources, in order of how much they are worth trusting: what the caller named, the
    // session's own workspace (`AgentSession.cwd` is an id on this transport), and the issue code's
    // project prefix — which is what every existing caller has, because `cwd` comes from a project
    // mapping and a relay target has none.
    const workspaceId = await this.workspaceIdFor(
      args.workspaceId ?? (args.cwd?.startsWith('wks_') ? args.cwd : undefined) ?? args.issueCode,
    )
    const result = await this.send(CONTROL_CONVERSATION_ID, 'job.dispatch', 0, null, {
      jobId: requestedJobId,
      jobKind: args.mode,
      workspaceId,
      runnerId: args.runnerId,
      model: args.model,
      prompt: args.prompt,
      issueCode: args.issueCode,
      previousSessionId: args.previousSessionId,
    })
    // The app mints the job's real id (`dispatch::dispatch` → `Job::new`) and answers with it; the
    // id this browser proposed is only the command's idempotency handle. Tracking the record under
    // the proposed id would leave a phantom `queued` row that no later `job.*` event ever settles.
    // `readString` answers '' for a missing key, so `||` is the fallback that actually works.
    const jobId = readString(result, 'jobId') || requestedJobId
    const job: Job = {
      id: jobId,
      issueCode: args.issueCode,
      mode: args.mode,
      runnerId: args.runnerId,
      model: args.model,
      status: 'queued',
      createdAt: Date.now(),
      server: this.client.deploymentId,
      workspaceId,
    }
    this.jobs.set(jobId, job)
    return job
  }

  async cancelJob(jobId: string): Promise<void> {
    await this.send(CONTROL_CONVERSATION_ID, 'job.cancel', 0, null, { jobId, reason: 'user' })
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

  // ── 6. Git / file operations ───────────────────────────────────────────────
  // RLY-3-3. The desktop shell's git commands take an issue code and an absolute repository path;
  // the contract's take a `wks_` id. The gap between them is closed here and nowhere else:
  // `workspaceFor` turns the issue code's project prefix into a workspace id through
  // `workspace.list`, and everything the answers carry back — `RepoChanges.path`,
  // `BranchChanges.worktree` — is a handle the app minted, passed back untouched.

  /**
   * `workspace.list` — the checkouts this deployment has registered (README §3.2).
   *
   * Not on `AgentTransport`: the desktop shell has no workspace registry, so there is no second
   * implementation for the interface to abstract over. It is public because the agent screens
   * need it to offer a project picker that names ids rather than paths.
   */
  async listWorkspaces(): Promise<RelayWorkspace[]> {
    const result = await this.control('workspace.list', {})
    const rows = readList<RelayWorkspace>(result, 'workspaces')
    // Rebuilt rather than merged: a workspace removed on the target must disappear here too,
    // otherwise the next scan addresses an id that is gone and reads `workspace_not_found`.
    const index = new Map<string, string>()
    for (const row of rows) {
      if (row.projectPrefix) index.set(row.projectPrefix.toUpperCase(), row.workspaceId)
    }
    this.workspacesByPrefix = index
    return rows
  }

  /**
   * The workspace an issue code belongs to, by its project prefix (`DEV-412` → `DEV`).
   *
   * The list is cached because a screenful of issue rows asks for it once per row otherwise. A
   * miss refreshes once — a project registered while the tab was open is the ordinary case — and
   * only then gives up, with the same i18n key an unregistered root produces, because from the
   * user's side both mean "go to that computer and finish setting this up".
   */
  protected async workspaceFor(issueCode: string): Promise<string> {
    const prefix = (issueCode.split('-')[0] ?? '').trim().toUpperCase()
    if (!prefix) throw new Error(`not an issue code: ${issueCode}`)
    const hit = this.workspacesByPrefix?.get(prefix)
    if (hit) return hit
    await this.listWorkspaces()
    const found = this.workspacesByPrefix?.get(prefix)
    if (found) return found
    throw new AgentFeatureUnsupportedError('git', 'native')
  }

  /**
   * A workspace id from whatever a caller on this transport had to hand (RLY-3-4).
   *
   * The group 6 methods and `dispatchJob` are typed with a `cwd`, because the desktop shell takes
   * an absolute path there. On this transport that argument is **never** a path — the browser is
   * not given one (design §5) — so the three things it can legitimately be are accepted:
   *
   *  - a `wks_` id, which is what `listWorkspaces` and `AgentSession.cwd` hand out here;
   *  - a project prefix or an issue code (`DEV`, `DEV-412`), resolved through the registry;
   *  - nothing, when exactly one workspace is registered and there is no ambiguity to resolve.
   *
   * Anything else is refused rather than guessed at. Passing an absolute path through would make
   * the app answer `workspace_not_found` for a reason that reads like a missing folder, and
   * silently sending a path is the thing this whole indirection exists to prevent.
   */
  protected async workspaceIdFor(reference?: string | null): Promise<string> {
    const value = (reference ?? '').trim()
    if (value.startsWith('wks_')) return value
    if (value.includes('/') || value.includes('\\')) {
      // A path. There is no way to turn one into an id from here, and pretending otherwise would
      // send it to the target as an id.
      throw new AgentFeatureUnsupportedError('jobs', 'native')
    }
    if (value) return this.workspaceFor(value.includes('-') ? value : `${value}-0`)
    if (!this.workspacesByPrefix) await this.listWorkspaces()
    const only = [...(this.workspacesByPrefix?.values() ?? [])]
    if (only.length === 1) return only[0]!
    throw new AgentFeatureUnsupportedError('jobs', 'native')
  }

  async scanIssueGitStatus(issueCode: string, fetch: boolean): Promise<IssueGitStatus> {
    const workspaceId = await this.workspaceFor(issueCode)
    const result = await this.control('workspace.git-status', { workspaceId, issueCode, fetch })
    // No `root`: the app does not send one and this does not invent one (design §5).
    return { repos: readList<RepoStatus>(result, 'repos') }
  }

  /**
   * Codes arrive mixed from a list screen, and a workspace is one project's checkout — so they are
   * grouped by prefix and one command goes out per workspace. A prefix with no workspace is
   * dropped rather than failing the batch: the row simply has no stage, which is what it already
   * renders when a project is not mapped on the target computer.
   */
  async scanIssueStages(issueCodes: string[], releaseBranches?: string[]): Promise<IssueStage[]> {
    const byPrefix = new Map<string, string[]>()
    for (const code of issueCodes) {
      const prefix = (code.split('-')[0] ?? '').trim().toUpperCase()
      if (!prefix) continue
      const bucket = byPrefix.get(prefix)
      if (bucket) bucket.push(code)
      else byPrefix.set(prefix, [code])
    }
    if (!byPrefix.size) return []
    if (!this.workspacesByPrefix) await this.listWorkspaces()

    const out: IssueStage[] = []
    for (const [prefix, codes] of byPrefix) {
      const workspaceId = this.workspacesByPrefix?.get(prefix)
      if (!workspaceId) continue
      const result = await this.control('workspace.git-stages', {
        workspaceId,
        issueCodes: codes,
        // Only when set: an app older than the field refuses the whole command over it.
        ...(releaseBranches?.length ? { releaseBranches } : {}),
      })
      out.push(...readList<IssueStage>(result, 'stages'))
    }
    return out
  }

  async scanIssueChanges(issueCode: string): Promise<IssueChanges> {
    const workspaceId = await this.workspaceFor(issueCode)
    const result = await this.control('workspace.git-changes', { workspaceId, issueCode })
    return { repos: readList<RepoChanges>(result, 'repos') }
  }

  async readIssueFileDiff(issueCode: string, target: DiffTarget): Promise<string> {
    const workspaceId = await this.workspaceFor(issueCode)
    // The three pictures the app knows, chosen the same way the store already chose between them:
    // a commit wins, then an uncommitted file's checkout, then the branch against its baseline.
    const side: WorkspaceGitDiffSide = target.commit
      ? 'commit'
      : target.worktree
        ? 'worktree'
        : 'committed'
    const result = await this.control('workspace.git-file-diff', {
      workspaceId,
      issueCode,
      path: target.file.path,
      side,
      repo: target.repoPath || undefined,
      branch: target.branch || undefined,
      commit: target.commit ?? undefined,
      // `base` is deliberately not sent: it is a fact about the checkout (develop, else main, else
      // master) and the app resolves it there, so a stale page cannot ask for a comparison against
      // a branch that computer does not have.
    })
    return readString(result, 'diff')
  }

  async readCommitFiles(issueCode: string, repoPath: string, sha: string): Promise<ChangedFile[]> {
    // `repoPath` is the handle `workspace.git-changes` answered with — a name inside a workspace,
    // which does not say which workspace. The issue code does, and it is the same one the tree was
    // scanned under, so the two together address exactly the repository the reader is looking at.
    const workspaceId = await this.workspaceFor(issueCode)
    const result = await this.control('workspace.git-commit-files', {
      workspaceId,
      sha,
      repo: repoPath || undefined,
    })
    return readList<ChangedFile>(result, 'files')
  }

  async readGitLog(projectPrefix: string, skip = 0, repo?: string): Promise<GitLog> {
    // `workspaceFor` reads only the prefix off an issue code, so any number names the project.
    const workspaceId = await this.workspaceFor(`${projectPrefix}-0`)
    const result = (await this.control('workspace.git-log', {
      workspaceId,
      skip,
      ...(repo ? { repo } : {}),
    })) as
      | Partial<GitLog>
      | undefined
    return {
      name: result?.name ?? '',
      repos: readList<GitLogRepo>(result, 'repos'),
      commits: readList<GitLogCommit>(result, 'commits'),
      worktrees: readList<GitLogWorktree>(result, 'worktrees'),
      hasMore: result?.hasMore === true,
    }
  }

  /**
   * `workspace.run-task` — one of the project's own commands, named rather than written.
   *
   * `cwd` is a workspace id (or a project prefix) on this transport, not a path: the browser is
   * never given one and may not supply one. The allow-list lives on the target — the fixed
   * read/build-only list plus that workspace's `package.json` scripts — and a command outside it
   * comes back as `task_not_allowed` before anything spawns. Nothing here tries to pre-empt that
   * check: a second copy of an allow-list is a second copy to get wrong.
   */
  async runTask(command: string, cwd: string): Promise<TaskResult> {
    const workspaceId = await this.workspaceIdFor(cwd)
    const result = (await this.control('workspace.run-task', { workspaceId, command })) as {
      exitCode?: number | null
      stdout?: string
      stderr?: string
      truncated?: boolean
      durationMs?: number
      timedOut?: boolean
    }
    return {
      command,
      // The answer has no directory in it and this is the only handle there is. Putting the
      // workspace id here keeps `TaskResult.cwd` meaningful without inventing a path.
      cwd: workspaceId,
      exitCode: result.exitCode ?? null,
      stdout: result.stdout ?? '',
      stderr: result.stderr ?? '',
      truncated: !!result.truncated,
      durationMs: result.durationMs ?? 0,
      timedOut: !!result.timedOut,
    }
  }

  /**
   * `workspace.propose-file-change` — what the change would look like, without making it.
   *
   * `applied` is `false` by contract and there is no apply command in v1 (설계서 §3, 제안과 적용의
   * 구분); applying stays on the target computer's own screen. `resolvedPath` comes back empty
   * because it is the absolute path of the file, which design §5 keeps off the wire — `path` is
   * the workspace-relative one and is what a reviewer reads.
   */
  async proposeFileChange(cwd: string, path: string, content: string): Promise<FileProposal> {
    const workspaceId = await this.workspaceIdFor(cwd)
    const result = (await this.control('workspace.propose-file-change', {
      workspaceId,
      path,
      content,
    })) as {
      path?: string
      diff?: string
      addedLines?: number
      removedLines?: number
      isNew?: boolean
    }
    const isNew = !!result.isNew
    return {
      path: result.path ?? path,
      resolvedPath: '',
      exists: !isNew,
      diff: result.diff ?? '',
      addedLines: result.addedLines ?? 0,
      removedLines: result.removedLines ?? 0,
      isNew,
    }
  }

  /**
   * `workspace.create-branch` — creates a ref and nothing else: no checkout, no commit, no push.
   * An existing branch is `alreadyExisted: true` rather than a failure, so a retry after a lost
   * reply does not turn a success into an error.
   */
  async createBranch(cwd: string, name: string, base: string | null): Promise<BranchResult> {
    const workspaceId = await this.workspaceIdFor(cwd)
    const result = (await this.control('workspace.create-branch', {
      workspaceId,
      name,
      base: base ?? undefined,
    })) as { branch?: string; base?: string; alreadyExisted?: boolean }
    return {
      branch: result.branch ?? name,
      base: result.base ?? base ?? 'HEAD',
      cwd: workspaceId,
      alreadyExisted: !!result.alreadyExisted,
    }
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
      // RLY-4-6 — the relayed upload. An ordinary command here: the bytes went to the object store
      // and this only announces their shape, so it rides `/commands` like the four reads below and
      // not `attachment.put`'s raised-body route.
      | 'attachment.put-remote'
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
   * `conversationId: null` means "everything", which is what the stores ask for. It starts the
   * control loop — where job progress and anything not bound to a conversation arrives — plus one
   * loop per conversation already known. A conversation discovered later (started here, or listed)
   * gets its loop then.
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
      if (this.pollsControlConversation) await this.ensurePoller(CONTROL_CONVERSATION_ID)
      for (const id of this.conversations.keys()) await this.ensurePoller(id)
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
    const stopped = Promise.all(pollers.map(([, poller]) => poller.stop()))
    // The event socket is this transport's alone to keep open: left open, its heartbeat keeps the
    // app's session alive for a tab that stopped listening. Closed after `stop` has flagged the
    // loops, so the pulls it cuts short are discarded rather than asked again over HTTP.
    if (this.client instanceof RelayClient) this.client.closeSocket()
    await stopped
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
    if (this.pollsControlConversation) await this.ensurePoller(CONTROL_CONVERSATION_ID)
    for (const id of this.conversations.keys()) await this.ensurePoller(id)
  }

  /**
   * Whether the control conversation (`-`) has an event stream worth reading (RLY-5-76).
   *
   * **Not over the loopback.** A control command is answered in the sealed body of its own HTTP
   * response, and `-` is not a conversation: it has no row, so `GET /v1/conversations/-/events`
   * answers `404 unknown-conversation`, correctly. Polling it anyway produced one 404 per long-poll
   * timeout, forever — 69 of them in the few minutes of log that led here.
   *
   * Over the relay it is a different question and `RemoteRelayTransport` says so: there, an
   * enqueued command's outcome can arrive as an event instead of in the response (RLY-4-2), and
   * `routeAnswer` is what hands it to the caller still waiting.
   */
  protected get pollsControlConversation(): boolean {
    return false
  }

  // ── Commands ───────────────────────────────────────────────────────────────

  /**
   * Turns the server's copy of one conversation on or off (RLY-4-5, design §7).
   *
   * On the base transport rather than on `RemoteRelayTransport` because the normal order of events
   * is to share a conversation from the computer it runs on and only then go and open it somewhere
   * else — a toggle that only existed on the remote transport could never be reached before the
   * first remote connection, which is the one case it is needed for.
   *
   * The app does the deleting on the way off, and reports how long a backup may still hold the
   * ciphertext in its own result. See `desktop/protocol/README.md` §3.2.
   */
  async shareConversation(conversationId: string, enabled: boolean): Promise<ShareResult> {
    const result = (await this.mutate(conversationId, 'conversation.share', { enabled })) as
      | Record<string, unknown>
      | undefined
    const days = result?.['backupRetentionDays']
    const queued = result?.['queued']
    return {
      // The app's own answer, not the request: re-sharing something already shared answers
      // `enabled: true` with `queued: 0`, and a refusal never reaches here at all.
      enabled: typeof result?.['enabled'] === 'boolean' ? (result['enabled'] as boolean) : enabled,
      serverDeleteRequested: result?.['serverDeleteRequested'] === true,
      backupRetentionDays: typeof days === 'number' ? days : null,
      queued: typeof queued === 'number' ? queued : 0,
    }
  }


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
      issueCode: snapshot.issueCode ?? '',
      issueTitle: snapshot.title,
      title: snapshot.title,
      runnerId: snapshot.runnerId,
      model: snapshot.model,
      cwd: snapshot.workspaceId,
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
    return session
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
      issueCode: row.issueCode ?? '',
      issueTitle: row.title || undefined,
      title: row.title || undefined,
      runnerId: row.runnerId ?? '',
      model: row.model ?? '',
      cwd: row.workspaceId || undefined,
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
    return session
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
          issueCode: '',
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
    const existing = this.pollers.get(conversationId)
    if (existing) {
      if (cursor) existing.reset(cursor)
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
        if (event.channel === 'user') return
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
            streamId:
              event.channel === 'tool'
                ? `${event.turnId}:tool:${event.seq}`
                : `${event.turnId}:${event.channel}`,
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
        state.turnId = event.turnId
        state.revision = event.revision
        if (alreadyReflected(state, event)) return
        state.session.status = 'running'
        this.emit('session/update', conversationId, { ...state.session })
        return

      case 'turn.ended':
        state.revision = event.revision
        if (!alreadyReflected(state, event)) {
          state.session.status = event.outcome === 'failed' ? 'failed' : 'idle'
        }
        if (event.usage) state.session.contextTokens = event.usage.inputTokens
        // The turn boundary the timeline draws its divider on, and the one place a failed turn
        // says so in the conversation rather than only in the status chip.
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
          },
          server: this.client.deploymentId,
        })
        this.emit('session/update', conversationId, { ...state.session })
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

      case 'job.progress': {
        const job: Job = {
          ...(this.jobs.get(event.jobId) ?? {
            id: event.jobId,
            issueCode: '',
            mode: 'execute',
            runnerId: '',
            model: '',
            createdAt: Date.now(),
            server: this.client.deploymentId,
          }),
          status: jobStatusOf(event.state),
        }
        this.jobs.set(event.jobId, job)
        if (event.logDelta) {
          this.jobLogs.set(event.jobId, (this.jobLogs.get(event.jobId) ?? '') + event.logDelta)
          this.emit('job/stream', conversationId, {
            jobId: event.jobId,
            chunk: event.logDelta,
            server: this.client.deploymentId,
          })
        }
        this.emit('job/update', conversationId, job)
        return
      }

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

      // RLY-3-6. The three the quick chat adds. They are published on their own channels rather
      // than folded into `session/event`: a proposal is a decision to make and a navigation is a
      // move to perform, and neither is a line of transcript.
      case 'quick.proposal':
        this.emit('quick/proposal', conversationId, {
          conversationId,
          proposalId: event.proposalId,
          kind: event.kind,
          summary: event.summary,
          payload: event.payload,
        })
        return

      case 'quick.navigate':
        this.emit('quick/navigate', conversationId, {
          conversationId,
          targetTabId: event.targetTabId,
          route: event.route,
          label: event.label ?? '',
          params: event.params ?? {},
          filters: event.filters ?? null,
        })
        return

      case 'quick.tool-result':
        this.emit('quick/tool-result', conversationId, {
          conversationId,
          toolCallId: event.toolCallId,
          ok: event.ok,
          summary: event.summary,
        })
        return

      // RLY-5-2. A decision taken anywhere, on its own channel: every tab of every approved
      // browser hears it, and the tab that did not decide is the one it is for.
      case 'quick.decided':
        this.emit('quick/decided', conversationId, {
          conversationId,
          proposalId: event.proposalId,
          decision: event.decision,
          decidedByTabId: event.decidedByTabId ?? '',
          jobId: event.jobId ?? null,
        })
        return

      case 'runtime.error':
        // Shown rather than swallowed: `native_confirm_required` lands here, and the user has to
        // read that the target computer is asking for something (README §3.4).
        this.emit('session/event', conversationId, {
          sessionId: conversationId,
          event: { type: 'raw', text: `${event.code}: ${event.message}` },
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
 * One `workspace.list` row as the `ProjectMapping` the screens already read (RLY-3-11).
 *
 * `sourcePath` is deliberately **absent** rather than `''`. On this transport the target does not
 * say where the checkout is (design §5), and an empty string would be read as "no folder chosen" by
 * every caller that tests it — which is a different fact and one `hasRoot` answers truthfully.
 */
function mappingOf(row: RelayWorkspace): ProjectMapping {
  return {
    prefix: row.projectPrefix ?? '',
    orgId: row.orgId ?? undefined,
    workspaceId: row.workspaceId,
    hasRoot: row.hasRoot === true,
    // Spread, not `?? undefined`: the key is **absent** when the app did not name a root, because
    // "this road is not told where" is a different fact from "no folder is registered" — and
    // `hasRoot` is the one that answers the second. Present only on the loopback (RLY-5-55).
    ...(row.root ? { sourcePath: row.root } : {}),
    defaultRunnerId: row.defaultRunnerId ?? undefined,
    defaultModel: row.defaultModel ?? undefined,
    defaultEffort: row.defaultEffort ?? undefined,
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
      toolCall:
        record.summary && record.summary !== record.toolName
          ? { title: record.toolName, content: [{ type: 'content', content: { type: 'text', text: record.summary } }] }
          : { title: record.summary || record.toolName },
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
  if (row.kind === 'http') {
    return {
      kind: 'http',
      id: str(row.runnerId),
      type: row.type as HttpRunner['type'],
      name: str(row.name),
      baseUrl: '',
      models,
      hasApiKey: row.hasApiKey === true,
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
    protocol: row.protocol ?? null,
  }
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
  }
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

function jobStatusOf(state: string): Job['status'] {
  switch (state) {
    case 'running':
      return 'running'
    case 'succeeded':
      return 'succeeded'
    case 'failed':
      return 'failed'
    case 'cancelled':
      return 'cancelled'
    default:
      return 'queued'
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
function transcriptOf(turns: ConversationTurn[]): string {
  return turns
    .flatMap((turn) => {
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
          return part.text.trim() ? [{ type: 'relay', channel, text: part.text, streamId }] : []
        }
        const call = {
          type: 'relay',
          channel: 'tool-call',
          toolUseId: part.toolUseId,
          toolName: part.name,
          input: part.input,
          truncated: !!part.inputTruncated,
        }
        // The output is not in the snapshot, but whether there was one is: without it a finished
        // conversation would show every call as still running.
        if (part.ok === undefined) return [call]
        return [call, { type: 'relay', channel: 'tool-result', toolUseId: part.toolUseId, ok: part.ok, text: '' }]
      })
    })
    .map((line) => JSON.stringify(line))
    .join('\n')
}

// RLY-4-5. Declared here until `RemoteRelayTransport` needed the same ones; re-exported from their
// old home so that every `from '@/agent/transport/LocalRelayTransport'` in the tree — and
// `transport/index.ts`, and `agent/relay/draft.ts`, and four component tests — keeps working. The
// same rule `AgentTransport.ts` states for the wire types it took over from the stores.
export {
  AgentFeatureUnsupportedError,
  RelayCommandRejectedError,
  bindingOf,
} from '@/agent/relay/transportShared'
export type { RelayChannel, ShareResult } from '@/agent/relay/transportShared'

/** Helpers the remote transport reuses: one `AgentSession.status`/`Job.status` mapping, not two. */
export { statusOf, jobStatusOf, isDenial, millis, readList, mappingOf, permissionRequestOf }
