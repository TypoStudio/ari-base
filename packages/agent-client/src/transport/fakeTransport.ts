// An `AgentTransport` with nothing behind it, for the component tests (RLY-2-10).
//
// `DeviceDouble` stands in for the relay app one layer down — real handshake, real AEAD — and is
// what the transport itself is checked against. This one stands in one layer up: it answers the
// contract directly so a mounted dialog can be handed events in the order a conversation produces
// them, without a crypto session or a poll loop in the way.
//
// It implements the interface rather than stubbing the methods a test happens to call. A partial
// stub passes until the component reaches for the one method nobody thought of, and then fails as
// `undefined is not a function` in a place that says nothing about what changed.
//
// Lives outside a `.test.ts` file because two test files use it. Nothing in the app imports it.

import type {
  AgentCapabilities,
  AgentEventChannel,
  AgentEventHandler,
  AgentEventMap,
  AgentFeature,
  AgentFeatureSupport,
  AgentSession,
  AgentTransport,
  AskAnswer,
  Candidate,
  CliSession,
  HistoryCursor,
  PermissionAnswer,
  PermissionRequest,
  Runner,
  RunnerAskArgs,
  SessionRunner,
  SessionSettings,
  StartSessionArgs,
  TestResult,
  TurnPage,
  Unsubscribe,
  WorkspaceDefaults,
  WorkspaceFolder,
} from './AgentTransport'
import capabilityFixture from '../../../../protocol/fixtures/capabilities/capabilities.json'
import { PROTOCOL_VERSION } from '../relay/protocol'

/** The app's own answer — the feature table `GET /v1/capabilities` returns (the shared fixture). */
export const RELAY_LOCAL_CAPABILITIES: AgentCapabilities = {
  protocolVersions: [PROTOCOL_VERSION],
  features: { ...capabilityFixture.features } as Record<AgentFeature, AgentFeatureSupport>,
}

export function capabilitiesWith(
  overrides: Partial<Record<AgentFeature, AgentFeatureSupport>>,
): AgentCapabilities {
  return {
    protocolVersions: [...RELAY_LOCAL_CAPABILITIES.protocolVersions],
    features: { ...RELAY_LOCAL_CAPABILITIES.features, ...overrides },
  }
}

type Listener = { conversationId: string | null; handler: (event: unknown) => void }

export class FakeAgentTransport implements AgentTransport {
  private readonly listeners = new Map<AgentEventChannel, Set<Listener>>()

  /** Every prompt the component sent, in order — what "did the send actually happen" reads. */
  readonly prompts: { sessionId: string; text: string }[] = []
  readonly answered: PermissionAnswer[] = []
  /**
   * Whether a permission box waits for `permission.decided` rather than closing on the answer
   * (RLY-4-7). The relay transports say `true`; the desktop shell has no stream to hear back from.
   */
  decidesPermissionsOnStream = false
  readonly stopped: string[] = []
  readonly interrupted: string[] = []
  readonly modelChanges: { sessionId: string; model: string }[] = []
  readonly modeChanges: { sessionId: string; modeId: string }[] = []
  readonly effortChanges: { sessionId: string; effort: string }[] = []
  readonly resumed: string[] = []
  readonly removed: string[] = []

  sessions: AgentSession[] = []
  pendingPermissions: PermissionRequest[] = []
  transcript = ''
  /** Set to make the next command fail the way a refusal or a dead loopback would. */
  failNext: Error | null = null

  constructor(public caps: AgentCapabilities = RELAY_LOCAL_CAPABILITIES) {}

  /** Pushes one event at everyone subscribed to the channel, as the real transports do. */
  emit<C extends AgentEventChannel>(
    channel: C,
    conversationId: string,
    payload: AgentEventMap[C],
  ): void {
    for (const entry of this.listeners.get(channel) ?? []) {
      if (entry.conversationId && entry.conversationId !== conversationId) continue
      entry.handler(payload)
    }
  }

  private take(): void {
    const error = this.failNext
    if (!error) return
    this.failNext = null
    throw error
  }

  // 1. Capabilities
  async capabilities(): Promise<AgentCapabilities> {
    return this.caps
  }

  // 2. Runner / project metadata
  /** What a probe of the target computer answers. Set by a test that renders discovered models. */
  candidates: Candidate[] = []
  async probeRunners(): Promise<Candidate[]> {
    return this.candidates
  }
  /** What `listRunners` answers. A test that renders the runner list fills this first. */
  runners: Runner[] = []
  async listRunners(): Promise<Runner[]> {
    return this.runners
  }
  async addRunner(runner: Runner): Promise<Runner> {
    return runner
  }
  async updateRunner(_id: string, runner: Runner): Promise<Runner> {
    return runner
  }
  async removeRunner(): Promise<void> {}
  async testRunner(): Promise<TestResult> {
    return { ok: true, detail: '' }
  }
  /** What `runners.models` answers, per runner id. Absent means "this one cannot say" — `[]`. */
  runnerModels: Record<string, string[]> = {}
  async listRunnerModels(id: string): Promise<string[]> {
    return this.runnerModels[id] ?? []
  }
  /** Every `runners.ask` a screen sent, and what the runner answers (a string is `{ text }`). */
  readonly asks: RunnerAskArgs[] = []
  askAnswer: string | AskAnswer | Error = ''
  async ask(args: RunnerAskArgs): Promise<AskAnswer> {
    this.asks.push(args)
    if (this.askAnswer instanceof Error) throw this.askAnswer
    return typeof this.askAnswer === 'string' ? { text: this.askAnswer } : this.askAnswer
  }
  /** Settable so a screen test can have a runner that speaks a session protocol. */
  sessionRunners: SessionRunner[] = []
  async listSessionRunners(): Promise<SessionRunner[]> {
    return this.sessionRunners
  }
  /** Settable so a screen test can have a workspace row to look at. */
  workspaces: WorkspaceFolder[] = []
  async listWorkspaces(): Promise<WorkspaceFolder[]> {
    return this.workspaces
  }
  /**
   * The app's road to a folder: the dialog runs on this computer and the answer is the workspace,
   * so this double answers one with a root chosen and no path.
   */
  async registerWorkspaceRoot(key: string): Promise<WorkspaceFolder> {
    this.take()
    const found = this.workspaces.find((w) => w.key === key)
    const workspace = { ...(found ?? { workspaceId: `wks_${this.workspaces.length + 1}`, key }), hasRoot: true }
    this.workspaces = [...this.workspaces.filter((w) => w.key !== key), workspace]
    return workspace
  }
  async setWorkspaceDefaults(workspaceId: string, defaults: WorkspaceDefaults): Promise<WorkspaceFolder> {
    const found = this.workspaces.find((w) => w.workspaceId === workspaceId)
    if (!found) throw new Error(`no workspace ${workspaceId}`)
    return { ...found, ...defaults }
  }
  async removeWorkspace(workspaceId: string): Promise<void> {
    this.workspaces = this.workspaces.filter((w) => w.workspaceId !== workspaceId)
  }
  async pickFolder(): Promise<string | null> {
    return null
  }
  /** What `settings.get` answers. Settable so a test can fix `mcpConfigured` (RLY-3-8). */
  sessionSettings: SessionSettings = { idleTimeoutMin: 0, connectMcp: false }
  async getSessionSettings(): Promise<SessionSettings> {
    return this.sessionSettings
  }
  async setSessionSettings(settings: SessionSettings): Promise<SessionSettings> {
    return settings
  }
  /**
   * RLY-5-122. What the target computer's dialog "chose". The answer carries the path, which is
   * what the app tells a browser on that computer; `null` is a cancelled dialog.
   */
  pickedDefaultCwd: string | null = '/Users/me/work'
  async pickDefaultCwd(opts: { clear?: boolean } = {}): Promise<SessionSettings> {
    if (opts.clear) return { ...this.sessionSettings, defaultCwd: '' }
    if (this.pickedDefaultCwd === null) {
      throw Object.assign(new Error('cancelled'), { rejectionCode: 'native_confirm_required' })
    }
    return { ...this.sessionSettings, defaultCwd: this.pickedDefaultCwd }
  }
  // 3. Conversation queries
  async listSessions(): Promise<AgentSession[]> {
    return this.sessions
  }
  async readSessionTranscript(): Promise<string> {
    return this.transcript
  }
  /**
   * What `readTurns` answers: the snapshot's page first, then each older page — the page after the
   * one whose `before` was asked for. Every read is logged in `turnReads`.
   */
  turnPages: TurnPage[] = []
  readonly turnReads: { sessionId: string; before?: HistoryCursor }[] = []
  async readTurns(sessionId: string, before?: HistoryCursor): Promise<TurnPage> {
    this.turnReads.push({ sessionId, ...(before ? { before } : {}) })
    if (!before) return this.turnPages[0] ?? { turns: [], before: null }
    const at = this.turnPages.findIndex((p) => p.before?.generation === before.generation && p.before.seq === before.seq)
    return (at >= 0 && this.turnPages[at + 1]) || { turns: [], before: null }
  }
  /**
   * Settable, so a test can distinguish the two answers RLY-3-11 separated (D-3): a target that has
   * no CLI history answers `[]`, and a target that could not be asked **throws**.
   */
  cliSessionsError: unknown = null
  async listCliSessions(): Promise<CliSession[]> {
    if (this.cliSessionsError) throw this.cliSessionsError
    return []
  }
  async listPendingPermissions(): Promise<PermissionRequest[]> {
    return this.pendingPermissions
  }
  // 4. Message / control commands
  async startSession(args: StartSessionArgs): Promise<AgentSession> {
    this.take()
    const session: AgentSession = {
      id: args.conversationId ?? `conv_${this.sessions.length + 1}`,
      runnerId: args.runnerId,
      ...(args.title || args.context?.title ? { title: args.title || args.context?.title } : {}),
      ...(args.context ? { context: args.context } : {}),
      ...(args.workspaceId ? { workspaceId: args.workspaceId } : {}),
      model: args.model ?? '',
      status: 'idle',
      createdAt: Date.now(),
      lastActivityAt: Date.now(),
    }
    this.sessions = [...this.sessions, session]
    return session
  }
  async sendPrompt(sessionId: string, prompt: string): Promise<void> {
    this.take()
    this.prompts.push({ sessionId, text: prompt })
  }
  async interruptSession(sessionId: string): Promise<void> {
    this.take()
    this.interrupted.push(sessionId)
  }
  async stopSession(sessionId: string): Promise<void> {
    this.take()
    this.stopped.push(sessionId)
  }
  async removeSession(sessionId: string): Promise<void> {
    this.take()
    this.removed.push(sessionId)
  }
  async resumeSession(sessionId: string): Promise<AgentSession> {
    this.take()
    this.resumed.push(sessionId)
    const found = this.sessions.find((s) => s.id === sessionId)
    if (!found) throw new Error(`no session ${sessionId}`)
    return { ...found, status: 'idle' }
  }
  async setSessionModel(sessionId: string, model: string): Promise<void> {
    this.take()
    this.modelChanges.push({ sessionId, model })
  }
  async setSessionMode(sessionId: string, modeId: string): Promise<void> {
    this.take()
    this.modeChanges.push({ sessionId, modeId })
  }
  async setSessionEffort(sessionId: string, effort: string): Promise<void> {
    this.take()
    this.effortChanges.push({ sessionId, effort })
  }
  async authenticateSession(): Promise<void> {
    this.take()
  }
  // 5. Permission responses
  async respondPermission(answer: PermissionAnswer): Promise<void> {
    this.take()
    this.answered.push(answer)
  }

  // 7. Attachments
  async pickFiles(): Promise<string[]> {
    return []
  }
  async stageDroppedFile(): Promise<string> {
    return ''
  }
  async readAttachmentPreview(): Promise<string | null> {
    return null
  }

  // 8. Event subscription
  async subscribe<C extends AgentEventChannel>(
    channel: C,
    conversationId: string | null,
    handler: AgentEventHandler<C>,
  ): Promise<Unsubscribe> {
    const entry: Listener = { conversationId, handler: handler as (event: unknown) => void }
    const set = this.listeners.get(channel) ?? new Set<Listener>()
    set.add(entry)
    this.listeners.set(channel, set)
    return () => {
      set.delete(entry)
    }
  }
}
