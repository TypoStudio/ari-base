// AgentTransport over the existing Tauri desktop shell's IPC.
//
// A 1:1 wrapper: one method per command that `localAgent.ts` and the agent stores used to call
// directly, with the same command names and the same argument keys. Nothing is retried, cached or
// reshaped here — behaviour has to stay identical to the shell that is already shipping.
//
// The shell has no envelope protocol, so `capabilities()` reports protocol version 0.

import { invoke, listen } from '@/utils/tauri'
import type {
  AgentCapabilities,
  AgentEventChannel,
  AgentEventHandler,
  AgentEventMap,
  AgentSession,
  AgentTransport,
  BranchResult,
  Candidate,
  ChangedFile,
  GitLog,
  CliSession,
  DiffTarget,
  DispatchArgs,
  FileProposal,
  IssueChanges,
  IssueGitStatus,
  IssueStage,
  Job,
  JobLogStream,
  JobStreamEvent,
  PermissionAnswer,
  PermissionRequest,
  ProjectMapping,
  Runner,
  SessionRunner,
  SessionSettings,
  SessionStreamEvent,
  StartSessionArgs,
  TaskResult,
  TemplateKind,
  TestResult,
  TriggerState,
  Unsubscribe,
} from './AgentTransport'

/** Shell event name for each contract channel. */
const EVENT_NAMES: Record<AgentEventChannel, string> = {
  'session/update': 'agent://session/update',
  'session/event': 'agent://session/event',
  'session/permission': 'agent://session/permission',
  'session/permission-resolved': 'agent://session/permission-resolved',
  'session/widget-open': 'agent://widget/open',
  'job/update': 'agent://job/update',
  'job/stream': 'agent://job/stream',
  // RLY-3-6. The shell has no such events: its quick chat runs the loop in the tab, so nothing
  // is published about it. The names are here because the map has to cover every channel; a
  // subscription to one of them simply never fires.
  'quick/proposal': 'agent://quick/proposal',
  'quick/navigate': 'agent://quick/navigate',
  'quick/tool-result': 'agent://quick/tool-result',
  'quick/decided': 'agent://quick/decided',
}

/**
 * The shell publishes one stream per event kind covering every conversation, so a subscription
 * scoped to one conversation is filtered on arrival. Returns null when the channel is not
 * conversation-scoped at all (the widget draft belongs to a page, not to a conversation).
 */
function conversationIdOf(channel: AgentEventChannel, payload: unknown): string | null {
  if (!payload || typeof payload !== 'object') return null
  switch (channel) {
    case 'session/update':
      return (payload as AgentSession).id ?? null
    case 'session/event':
    case 'session/permission':
    case 'session/permission-resolved':
      return (payload as SessionStreamEvent).sessionId ?? null
    case 'job/update':
      return (payload as Job).id ?? null
    case 'job/stream':
      return (payload as JobStreamEvent).jobId ?? null
    default:
      return null
  }
}

/**
 * What the desktop shell can do. A constant rather than only a method body, because the target
 * store has to answer `supports(feature)` synchronously — every agent screen gates its buttons on
 * it during render, and an await there would draw the whole UI as unsupported for a frame.
 */
export const TAURI_CAPABILITIES: AgentCapabilities = {
  // 0 = legacy Tauri IPC. The envelope protocol starts at 1 with the relay app.
  protocolVersions: [0],
  features: {
    session: 'direct',
    sessionDelete: 'direct',
    runners: 'direct',
    // Runner secrets never leave the machine; editing them is a native confirmation.
    runnerSecrets: 'native',
    runnerDiscovery: 'direct',
    // The desktop shell has no single-question command, and `desktop/` is not changed for it.
    runnerAsk: 'unsupported',
    projects: 'direct',
    settings: 'direct',
    folderPick: 'native',
    git: 'direct',
    // IST-33 is a relay command; the retired desktop shell has no counterpart.
    gitGraph: 'unsupported',
    jobs: 'direct',
    attachments: 'direct',
    filePick: 'native',
    templates: 'direct',
    // The palette conversation works here, with the loop in the tab (`utils/agentLocalLoop.ts`).
    // RLY-3-6 moved it into the app for the relay target only; the shell's path is untouched.
    quickChat: 'direct',
    triggers: 'direct',
    widget: 'direct',
  },
}

export class TauriAgentTransport implements AgentTransport {
  // 1. Capabilities
  async capabilities(): Promise<AgentCapabilities> {
    return TAURI_CAPABILITIES
  }

  // 2. Runner / project metadata
  probeRunners(): Promise<Candidate[]> {
    return invoke<Candidate[]>('probe_runners')
  }

  listRunners(): Promise<Runner[]> {
    return invoke<Runner[]>('list_runners')
  }

  addRunner(runner: Runner): Promise<Runner> {
    return invoke<Runner>('add_runner', { runner })
  }

  updateRunner(id: string, runner: Runner): Promise<Runner> {
    return invoke<Runner>('update_runner', { id, runner })
  }

  removeRunner(id: string): Promise<void> {
    return invoke<void>('remove_runner', { id })
  }

  testRunner(id: string): Promise<TestResult> {
    return invoke<TestResult>('test_runner', { id })
  }

  /**
   * RLY-5-74 is a relay command; the shell has no `runner_models`. Answering `[]` rather than
   * throwing on purpose — the caller's next move is the same as for a runner that cannot say, and
   * this *is* a target that cannot say.
   */
  async listRunnerModels(): Promise<string[]> {
    return []
  }

  async askRunner(): Promise<string> {
    const { AgentFeatureUnsupportedError } = await import('@/agent/relay/transportShared')
    throw new AgentFeatureUnsupportedError('runnerAsk', 'unsupported')
  }

  listSessionRunners(): Promise<SessionRunner[]> {
    return invoke<SessionRunner[]>('session_runners')
  }

  listProjectMappings(): Promise<ProjectMapping[]> {
    return invoke<ProjectMapping[]>('list_projects')
  }

  setProjectMapping(mapping: ProjectMapping): Promise<ProjectMapping> {
    return invoke<ProjectMapping>('set_project_mapping', { mapping })
  }

  removeProjectMapping(prefix: string, orgId?: string): Promise<void> {
    return invoke<void>('remove_project_mapping', { prefix, orgId })
  }

  pickFolder(title?: string): Promise<string | null> {
    return invoke<string | null>('pick_folder', { title })
  }

  getSessionSettings(): Promise<SessionSettings> {
    return invoke<SessionSettings>('get_session_settings')
  }

  setSessionSettings(settings: SessionSettings): Promise<SessionSettings> {
    return invoke<SessionSettings>('set_session_settings', { settings })
  }

  readTemplate(kind: TemplateKind): Promise<string> {
    return invoke<string>('read_template', { kind })
  }

  readDefaultTemplate(kind: TemplateKind): Promise<string> {
    return invoke<string>('read_default_template', { kind })
  }

  writeTemplate(kind: TemplateKind, content: string): Promise<void> {
    return invoke<void>('write_template', { kind, content })
  }

  // 3. Conversation / job queries
  listSessions(): Promise<AgentSession[]> {
    return invoke<AgentSession[]>('list_sessions')
  }

  readSessionTranscript(sessionId: string, maxBytes: number): Promise<string> {
    return invoke<string>('read_session_transcript', { sessionId, maxBytes })
  }

  listCliSessions(cwd: string, limit: number): Promise<CliSession[]> {
    return invoke<CliSession[]>('list_cli_sessions', { cwd, limit })
  }

  listPendingPermissions(sessionId: string): Promise<PermissionRequest[]> {
    return invoke<PermissionRequest[]>('pending_session_permissions', { sessionId })
  }

  listJobs(): Promise<Job[]> {
    return invoke<Job[]>('list_jobs')
  }

  getJob(jobId: string): Promise<Job | null> {
    return invoke<Job | null>('get_job', { jobId })
  }

  readJobLog(jobId: string, stream: JobLogStream, tailBytes?: number): Promise<string> {
    return invoke<string>('read_job_log', { jobId, stream, tailBytes })
  }

  /**
   * The shell has no pre-approval step, so both approval lists are empty (RLY-3-7).
   *
   * The shell's own store loop claims a job directly and reports unmapped jobs itself
   * (`triggerJobStore.unmapped`), so `skipped` is empty here. Only `running` is real state — the
   * supervisor's held job, which is what `agent_job_active` already reports.
   */
  async listTriggerState(): Promise<TriggerState> {
    const active = await invoke<Array<{ jobId: string; sessionId: string | null; claimedBy: string }>>(
      'agent_job_active',
    )
    // The shell's row carries neither the trigger nor the abort deadline; it keeps the deadline
    // itself. Left empty/0 rather than guessed from the browser clock.
    return {
      running: (active || []).map((row) => ({
        jobId: row.jobId,
        triggerId: '',
        sessionId: row.sessionId ?? null,
        deadlineMs: 0,
      })),
      skipped: [],
      // `true` because the shell *can* answer, and just did (RLY-3-11).
      workerActive: true,
    }
  }

  // 4. Message / control commands
  startSession(args: StartSessionArgs): Promise<AgentSession> {
    return invoke<AgentSession>('start_session', { args })
  }

  /**
   * `attachmentIds` here are the staged **paths** `stageDroppedFile`/`pickFiles` returned — this
   * target's ids are paths, because the runner is a local process that opens files (RLY-3-5).
   * Inlined above the question in the wording the palette has always used, rather than dropped:
   * a target that quietly ignored them would send a question about a screenshot nobody attached.
   */
  sendPrompt(sessionId: string, prompt: string, attachmentIds?: string[]): Promise<void> {
    const text = attachmentIds?.length
      ? `[첨부 파일 — 아래 경로를 직접 읽어서 답하세요]\n${attachmentIds.join('\n')}\n\n${prompt}`
      : prompt
    return invoke<void>('send_session_prompt', { sessionId, prompt: text })
  }

  interruptSession(sessionId: string): Promise<void> {
    return invoke<void>('interrupt_session', { sessionId })
  }

  stopSession(sessionId: string): Promise<void> {
    return invoke<void>('stop_session', { sessionId })
  }

  removeSession(sessionId: string): Promise<void> {
    return invoke<void>('remove_session', { sessionId })
  }

  resumeSession(sessionId: string, permissionMode?: string): Promise<AgentSession> {
    return invoke<AgentSession>('resume_session', { sessionId, permissionMode })
  }

  setSessionModel(sessionId: string, model: string): Promise<void> {
    return invoke<void>('set_session_model', { sessionId, model })
  }

  setSessionMode(sessionId: string, modeId: string): Promise<void> {
    return invoke<void>('set_session_mode', { sessionId, modeId })
  }

  /** The retired desktop app has no command for it (IST-111) — the relay app does. */
  setSessionEffort(): Promise<void> {
    return Promise.reject(new Error('unsupported: setSessionEffort'))
  }

  authenticateSession(sessionId: string, methodId: string): Promise<void> {
    return invoke<void>('authenticate_session', { sessionId, methodId })
  }

  dispatchJob(args: DispatchArgs): Promise<Job> {
    return invoke<Job>('dispatch_job', { args })
  }

  cancelJob(jobId: string): Promise<void> {
    return invoke<void>('cancel_job', { jobId })
  }

  // 5. Permission responses
  respondPermission(answer: PermissionAnswer): Promise<void> {
    return invoke<void>('respond_session_permission', {
      sessionId: answer.sessionId,
      requestId: answer.requestId,
      optionId: answer.optionId,
      answers: answer.answers,
    })
  }

  // 6. Git / file operations
  scanIssueGitStatus(issueCode: string, fetch: boolean): Promise<IssueGitStatus> {
    return invoke<IssueGitStatus>('scan_issue_git_status', { issueCode, fetch })
  }

  scanIssueStages(issueCodes: string[]): Promise<IssueStage[]> {
    return invoke<IssueStage[]>('scan_issue_stages', { issueCodes })
  }

  // RLY-3-3. The shell resolves the repository from the issue's project mapping and takes an
  // absolute `repoPath` back for the per-file reads, so `DiffTarget` is unpacked into the same
  // argument keys the store used to pass. `issueCode` is not one of them: the shell's
  // `read_issue_file_diff` never took it.
  scanIssueChanges(issueCode: string): Promise<IssueChanges> {
    return invoke<IssueChanges>('scan_issue_changes', { issueCode })
  }

  readIssueFileDiff(_issueCode: string, target: DiffTarget): Promise<string> {
    return invoke<string>('read_issue_file_diff', {
      repoPath: target.repoPath,
      branch: target.branch,
      base: target.base ?? null,
      // Only an uncommitted file is read from the checkout; a committed one is a branch range.
      worktree: target.worktree ?? null,
      commit: target.commit ?? null,
      path: target.file.path,
    })
  }

  readCommitFiles(_issueCode: string, repoPath: string, sha: string): Promise<ChangedFile[]> {
    return invoke<ChangedFile[]>('read_commit_files', { repoPath, sha })
  }

  /** IST-33 is a relay command; the retired desktop shell has no counterpart. */
  async readGitLog(): Promise<GitLog> {
    const { AgentFeatureUnsupportedError } = await import('@/agent/relay/transportShared')
    throw new AgentFeatureUnsupportedError('gitGraph', 'unsupported')
  }

  runTask(command: string, cwd: string): Promise<TaskResult> {
    return invoke<TaskResult>('run_task', { command, cwd })
  }

  proposeFileChange(cwd: string, path: string, content: string): Promise<FileProposal> {
    return invoke<FileProposal>('propose_file_change', { cwd, path, content })
  }

  createBranch(cwd: string, name: string, base: string | null): Promise<BranchResult> {
    return invoke<BranchResult>('create_branch', { cwd, name, base })
  }

  // 7. Attachments
  pickFiles(title?: string): Promise<string[]> {
    return invoke<string[]>('pick_files', { title })
  }

  stageDroppedFile(name: string, data: string): Promise<string> {
    return invoke<string>('stage_dropped_file', { name, data })
  }

  readAttachmentPreview(path: string): Promise<string | null> {
    return invoke<string | null>('read_attachment_preview', { path })
  }

  // 8. Event subscription
  subscribe<C extends AgentEventChannel>(
    channel: C,
    conversationId: string | null,
    handler: AgentEventHandler<C>,
  ): Promise<Unsubscribe> {
    return listen(EVENT_NAMES[channel], (payload) => {
      const event = (payload ?? null) as AgentEventMap[C] | null
      if (conversationId && conversationIdOf(channel, event) !== conversationId) return
      handler(event)
    })
  }
}
