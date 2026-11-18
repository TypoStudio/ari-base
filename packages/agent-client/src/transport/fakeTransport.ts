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
  BranchResult,
  Candidate,
  ChangedFile,
  GitLog,
  CliSession,
  DispatchArgs,
  FileProposal,
  IssueChanges,
  IssueGitStatus,
  IssueStage,
  Job,
  PermissionAnswer,
  PermissionRequest,
  ProjectMapping,
  Runner,
  SessionRunner,
  SessionSettings,
  StartSessionArgs,
  TaskResult,
  TemplateKind,
  TestResult,
  TriggerState,
  Unsubscribe,
  QuickChatStartArgs,
  QuickChatTransport,
} from './AgentTransport'

/** The relay app's own answer as of RLY-2-9 — the table `GET /v1/capabilities` returns today. */
export const RELAY_LOCAL_CAPABILITIES: AgentCapabilities = {
  protocolVersions: [1],
  features: {
    session: 'direct',
    sessionDelete: 'unsupported',
    runners: 'direct',
    runnerSecrets: 'native',
    runnerDiscovery: 'direct',
    runnerAsk: 'direct',
    projects: 'unsupported',
    settings: 'direct',
    folderPick: 'native',
    git: 'unsupported',
    gitGraph: 'unsupported',
    jobs: 'direct',
    attachments: 'unsupported',
    filePick: 'native',
    templates: 'direct',
    quickChat: 'direct',
    triggers: 'direct',
    widget: 'unsupported',
  },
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

export class FakeAgentTransport implements AgentTransport, QuickChatTransport {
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

  // RLY-3-6 — what a quick chat sent, so a test can read the four commands it produces.
  readonly quickStarts: QuickChatStartArgs[] = []
  readonly quickPrompts: { conversationId: string; text: string; browserTabId: string; attachmentIds?: string[] }[] = []
  readonly quickDecisions: {
    conversationId: string
    proposalId: string
    decision: string
    /** RLY-5-2 — which tab decided, as the store passed it. */
    browserTabId?: string
  }[] = []
  readonly quickLaunches: {
    conversationId: string
    proposalId: string
    browserTabId?: string
  }[] = []
  /** The conversation `startQuickChat` hands back. */
  quickConversationId = 'conv_quick'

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
  /** Every `runners.ask` a screen sent, and what the runner answers. */
  readonly asks: import('./AgentTransport').RunnerAskArgs[] = []
  askAnswer: string | Error = ''
  async askRunner(args: import('./AgentTransport').RunnerAskArgs): Promise<string> {
    this.asks.push(args)
    if (this.askAnswer instanceof Error) throw this.askAnswer
    return this.askAnswer
  }
  /** Settable so a screen test can have a runner that speaks a session protocol. */
  sessionRunners: SessionRunner[] = []
  async listSessionRunners(): Promise<SessionRunner[]> {
    return this.sessionRunners
  }
  /** Settable so a screen test can have a mapping row to look at. */
  projectMappings: ProjectMapping[] = []
  async listProjectMappings(): Promise<ProjectMapping[]> {
    return this.projectMappings
  }
  async setProjectMapping(mapping: ProjectMapping): Promise<ProjectMapping> {
    return mapping
  }
  async removeProjectMapping(): Promise<void> {}
  async pickFolder(): Promise<string | null> {
    return null
  }
  /**
   * The relay's road to a folder (RLY-5-53): the dialog runs on the target computer and the answer
   * is `hasRoot`, never a path — so this double returns a mapping, not a directory.
   */
  async registerProjectRoot(mapping: {
    prefix: string
    orgId?: string
    workspaceId?: string
  }): Promise<ProjectMapping> {
    return { prefix: mapping.prefix, orgId: mapping.orgId, workspaceId: 'wks_fake', hasRoot: true }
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
  async readTemplate(_kind: TemplateKind): Promise<string> {
    return ''
  }
  async readDefaultTemplate(_kind: TemplateKind): Promise<string> {
    return ''
  }
  async writeTemplate(): Promise<void> {}

  // 3. Conversation / job queries
  async listSessions(): Promise<AgentSession[]> {
    return this.sessions
  }
  async readSessionTranscript(): Promise<string> {
    return this.transcript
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
  async listJobs(): Promise<Job[]> {
    return []
  }
  async getJob(): Promise<Job | null> {
    return null
  }
  async readJobLog(): Promise<string> {
    return ''
  }
  /** Settable, so a test can put a definition this computer has not approved in front of a store. */
  triggerState: TriggerState = { running: [], skipped: [], workerActive: true }
  async listTriggerState(): Promise<TriggerState> {
    return this.triggerState
  }

  // 4. Message / control commands
  async startSession(args: StartSessionArgs): Promise<AgentSession> {
    this.take()
    const session: AgentSession = {
      id: `conv_${this.sessions.length + 1}`,
      issueCode: args.issueCode,
      runnerId: args.runnerId,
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
  async dispatchJob(args: DispatchArgs): Promise<Job> {
    this.take()
    return {
      id: `job_${Date.now()}`,
      issueCode: args.issueCode,
      mode: args.mode,
      runnerId: args.runnerId,
      model: args.model,
      status: 'queued',
      createdAt: Date.now(),
    }
  }
  async cancelJob(): Promise<void> {}

  // 5. Permission responses
  async respondPermission(answer: PermissionAnswer): Promise<void> {
    this.take()
    this.answered.push(answer)
  }

  // 6. Git / file operations
  async scanIssueGitStatus(): Promise<IssueGitStatus> {
    return { root: '', repos: [] }
  }
  async scanIssueStages(): Promise<IssueStage[]> {
    return []
  }
  async scanIssueChanges(): Promise<IssueChanges> {
    return { repos: [] }
  }
  async readIssueFileDiff(): Promise<string> {
    return ''
  }
  async readCommitFiles(): Promise<ChangedFile[]> {
    return []
  }
  async readGitLog(): Promise<GitLog> {
    return { name: '', repos: [], commits: [], worktrees: [], hasMore: false }
  }
  async runTask(): Promise<TaskResult> {
    return {
      command: '',
      cwd: '',
      exitCode: 0,
      stdout: '',
      stderr: '',
      durationMs: 0,
      truncated: false,
      timedOut: false,
    }
  }
  async proposeFileChange(): Promise<FileProposal> {
    return {
      path: '',
      resolvedPath: '',
      exists: false,
      diff: '',
      addedLines: 0,
      removedLines: 0,
      isNew: true,
    }
  }
  async createBranch(): Promise<BranchResult> {
    return { branch: '', base: '', cwd: '', alreadyExisted: false }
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
  // 4b. Quick chat (RLY-3-6)
  async startQuickChat(args: QuickChatStartArgs): Promise<string> {
    this.take()
    this.quickStarts.push(args)
    return this.quickConversationId
  }

  async sendQuickPrompt(
    conversationId: string,
    text: string,
    browserTabId: string,
    attachmentIds?: string[],
  ): Promise<void> {
    this.take()
    this.quickPrompts.push({ conversationId, text, browserTabId, attachmentIds })
  }

  async interruptQuickChat(conversationId: string): Promise<void> {
    this.interrupted.push(conversationId)
  }

  async approveQuickProposal(
    conversationId: string,
    proposalId: string,
    decision: 'allow' | 'deny',
    browserTabId?: string,
  ): Promise<void> {
    this.take()
    this.quickDecisions.push({ conversationId, proposalId, decision, browserTabId })
  }

  async startQuickIssueWork(
    conversationId: string,
    proposalId: string,
    browserTabId?: string,
  ): Promise<void> {
    this.take()
    this.quickLaunches.push({ conversationId, proposalId, browserTabId })
  }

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
