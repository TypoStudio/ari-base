// The contract every agent execution target is reached through.
//
// One interface, three implementations: `TauriAgentTransport` (the existing desktop shell),
// `LocalRelayTransport` (the relay app on this computer) and `RemoteRelayTransport` (the relay app
// on another computer, via the server). See docs/design-browser-desktop-agent.md §5.
//
// Two rules hold the shape of this file:
//   1. Methods are domain verbs, never command names. A transport that is not Tauri has no
//      `invoke`, and a generic `invoke(command, args)` passthrough would put arbitrary local
//      execution one network hop away from the browser.
//   2. Every argument and return value is a named type exported from here. The wire types were
//      moved out of the stores that used to own them and are re-exported from their old homes,
//      so nothing downstream had to change its imports.
//
// The eight contract groups below are the ones named in design §5.

// ── Group 1: capabilities ────────────────────────────────────────────────────

/**
 * A capability group as listed in the dev plan §3 command map. A target answers for each one
 * whether the browser can drive it (`direct`), whether it needs a confirmation on the machine
 * running the agent (`native`), or whether this target cannot do it at all (`unsupported`).
 */
export type AgentFeature =
  | 'session'
  /**
   * Removing a conversation and its transcript, which is not the same question as whether a
   * conversation can be held. The desktop shell owns the record and can drop it; the relay app
   * keeps it on the target computer and v1 has no command for it (design §7). Split out so the
   * 에이전트 관리 screen can hide a delete button instead of offering one that throws.
   */
  | 'sessionDelete'
  | 'runners'
  | 'runnerSecrets'
  /**
   * Asking the target computer what agent CLIs and local model servers it has (`runners.probe`,
   * RLY-3-1). Split from `runners` because the two are different questions — "may I choose one"
   * and "may I ask what is installed over there" — and because a target can answer yes to the
   * first and no to the second.
   *
   * `direct` on the relay: probing consents to nothing and writes nothing, and the answer is
   * masked (no binary paths, README §3.2).
   */
  | 'runnerDiscovery'
  /**
   * Asking a runner one question and getting its answer (`runners.ask`, RLY-5-106) — the issue
   * form's 에이전트로 다듬기. Only the loopback: over the relay a control command's result has no
   * way back yet, and the desktop shell has no such command.
   */
  | 'runnerAsk'
  | 'projects'
  /**
   * App-wide session defaults — idle timeout, MCP connection, default runner (RLY-3-1). They used
   * to ride on `projects`, which made a target with no project mappings look as though it had no
   * settings either; they are app-wide (D8) and the mappings are per server, so they are two
   * answers.
   */
  | 'settings'
  | 'folderPick'
  | 'git'
  /**
   * The commit graph and worktree list (`workspace.git-log`, IST-33). Its own key because an older
   * relay app answers `git` without this command and refuses the frame outright.
   */
  | 'gitGraph'
  | 'jobs'
  | 'attachments'
  | 'filePick'
  | 'templates'
  /**
   * Holding a quick chat — the command palette's conversation (RLY-3-6).
   *
   * Separate from `session` because the two are different questions. `session` is "may I hold a
   * conversation with a CLI on that computer"; this is "is there a quick chat here at all", and
   * the server-model target answers yes to the second and no to the first. Where the loop runs
   * differs per target and is not this flag's business: the relay app runs it in the app, the
   * desktop shell still runs it in the tab, the server target answers through `/api/agent/ask`.
   */
  | 'quickChat'
  | 'triggers'
  | 'widget'

export type AgentFeatureSupport = 'direct' | 'native' | 'unsupported'

export interface AgentCapabilities {
  /** Protocol versions the target speaks. `0` is the legacy Tauri IPC, which has no envelope. */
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

export interface CliRunner {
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
  /** Resident-session protocol, as the target computer reports it — decides which efforts apply. */
  protocol?: SessionProtocol | null
}

export interface HttpRunner {
  kind: 'http'
  id: string
  type: HttpType
  name: string
  baseUrl: string
  apiKey?: string
  models: string[]
  /** A credential is configured on the target computer — never which one. See `CliRunner`. */
  hasApiKey?: boolean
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
}

export type Candidate = CliCandidate | HttpCandidate

export interface ProjectMapping {
  prefix: string
  /** Organization the prefix belongs to, recorded when the mapping was saved. */
  orgId?: string
  /** Kept with the id so the label still shows after switching to another org. */
  orgName?: string
  /**
   * The checkout on the target computer — **desktop shell only** (RLY-3-11).
   *
   * A relay target never sends one: design §5 keeps absolute paths off the protocol in both
   * directions, and `workspace.list` answers `hasRoot` instead. Optional rather than empty-string so
   * that "this target does not say where" cannot be mistaken for "no folder is registered"; use
   * `hasRoot` for the second question and `workspaceId` to address the checkout.
   */
  sourcePath?: string
  /**
   * The handle a relay target addresses this checkout by (`wks_…`). Absent on the desktop shell,
   * which has no registry and uses `sourcePath` for both jobs.
   */
  workspaceId?: string
  /**
   * Whether a folder has actually been chosen for this mapping on the target computer.
   *
   * On the relay this is the only truthful answer to "can work start here" — the path that would
   * have answered it is not sent. The desktop shell has a path or it has nothing, so it fills this
   * from that.
   */
  hasRoot?: boolean
  defaultRunnerId?: string
  defaultModel?: string
  extraPrompt?: string
  /** Thinking effort a new conversation here starts at (IST-111). Wins over the runner's. */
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
}

/** The one prompt template. Design used to be a second kind; it is gone — see AgentActions. */
export type TemplateKind = 'execute'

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
  issueCode: string
  runnerId: string
  model: string
  cwd?: string
  status: SessionStatus
  createdAt: number
  /** Epoch ms of the last prompt or event. */
  lastActivityAt: number
  /** What the session is called in lists. The palette conversation passes the question that
   *  started it; an issue work session leaves it to the desktop, which takes the first line of
   *  the opening prompt — the same rendered template every time, so prefer issueTitle there. */
  title?: string
  /** Title of the attached issue, captured when the session started. */
  issueTitle?: string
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

export type JobStatus = 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled'
export type JobMode = 'design' | 'execute'

export interface ChatMessage {
  role: 'user' | 'assistant' | 'system'
  content: string
}

export interface Job {
  id: string
  issueCode: string
  mode: JobMode
  runnerId: string
  model: string
  status: JobStatus
  createdAt: number
  /** Origin of the server this was dispatched from. Absent on records written before the
   *  desktop started stamping it. See `onThisServer`. */
  server?: string | null
  startedAt?: number
  finishedAt?: number
  output?: string
  error?: string
  messages?: ChatMessage[]
  /** Native session id (e.g. claude --resume). Passed as-is to subsequent turn dispatches. */
  sessionId?: string
  /** CLI transport only — PID of the spawned child process. */
  pid?: number
  /** Child is still alive past the soft timeout; continuing to wait. */
  detached?: boolean
  /** CLI transport only — absolute path of the file to which the child's stdout is redirected. */
  stdoutLog?: string
  /** CLI transport only — absolute path of the file to which the child's stderr is redirected. */
  stderrLog?: string
  /**
   * The workspace the job ran in (RLY-3-4). Present on a relay target and absent on the desktop,
   * which names the directory instead.
   *
   * On a relay target this is the *only* handle to the checkout: `job.list` masks the two log
   * paths and the pid out of every record, so `stdoutLog`/`stderrLog` are undefined there and
   * `readJobLog` is how the contents are reached.
   */
  workspaceId?: string
}

export type JobLogStream = 'stdout' | 'stderr'

/**
 * A queued job the target computer saw and left alone, with the reason (IST-23).
 *
 * Not a refusal — another of the owner's computers may have the checkout — but without it the row
 * just sits at "queued". `no_subject`: the server sent no subject code, so there is no project
 * prefix to map. `no_mapping`: no folder mapping for `prefix` on that computer.
 */
export interface TriggerSkippedJob {
  jobId: string
  triggerId: string
  reason: 'no_subject' | 'no_mapping'
  prefix: string | null
}

/** A trigger job the target computer is running right now. */
export interface TriggerRunningJob {
  jobId: string
  triggerId: string
  sessionId: string | null
  deadlineMs: number
}

export interface TriggerState {
  running: TriggerRunningJob[]
  skipped: TriggerSkippedJob[]
  /**
   * Whether the target computer has a trigger worker at all (RLY-3-11).
   *
   * `false` means the question could not be asked — the relay app builds its worker only once it
   * holds a permission lease for this server, so before sign-in there is nobody to ask. Without this
   * flag "nothing is held up" and "we could not find out" are the same empty screen, which is the
   * silent failure RLY-3-10 recorded as D-9.
   */
  workerActive: boolean
}

// ── Group 4: message / control commands ──────────────────────────────────────

export interface StartSessionArgs {
  issueCode: string
  issueTitle?: string
  /** Label for lists. Left out, the desktop takes the first line of the opening prompt — which is
   *  the system preamble for the palette conversation, identical across every session. */
  title?: string
  runnerId: string
  model?: string
  cwd?: string
  resumeSessionId?: string
  permissionMode?: string
  /** Start without the MCP servers the runner's own config registers. Used by the agent
   *  conversation, whose tools all run on the connected server. */
  isolated?: boolean
  /** The credential a trigger job's session runs under, instead of the shared per-server token.
   *  It is what lets the server tell an agent's write apart from its owner's — which is what the
   *  chain limit and the unattended-shell rule are enforced with.
   *  See docs/design-personal-triggers.md §2. */
  jobToken?: string
  /** Everything Rust needs to supervise the job's local abort deadline itself. The webview cannot
   *  be the one holding that timer: if it freezes, the agent carries on editing files. §3. */
  jobLease?: {
    jobId: string
    claimedBy: string
    /** Epoch ms captured *before* the claim request went out — the round trip is time already
     *  spent out of the lease. */
    requestStartedMs: number
    serverNow: string
    leaseUntil: string
  }
}

export interface DispatchArgs {
  issueCode: string
  mode: JobMode
  runnerId: string
  model: string
  prompt: string
  /** Absolute working directory. The desktop target's way of naming where to run. */
  cwd?: string
  /**
   * The workspace to run in, for a target that addresses checkouts by id (RLY-3-4).
   *
   * Preferred over `cwd` on a relay target, which is never given a path and may not supply one
   * (design §5). Left unset, the relay transport resolves the issue code's project prefix through
   * the workspace registry.
   */
  workspaceId?: string
  messages?: ChatMessage[]
  previousSessionId?: string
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

// ── Group 6: git / file operations ───────────────────────────────────────────

export interface WorktreeStatus {
  path: string
  /** null = detached HEAD */
  branch: string | null
  dirty: boolean
}

/** A feature branch as it exists on a remote. `authorName` is the commit author —
 *  git records no pusher identity anywhere. */
export interface RemoteBranch {
  remote: string
  authorName: string
  authorEmail: string
  committedAt: string
  subject: string
}

/** Local branch vs its remote counterpart. */
export type PushState = 'notPushed' | 'inSync' | 'localAhead' | 'remoteAhead' | 'diverged'

export interface BranchStatus {
  branch: string
  /** False when only a remote carries this branch (someone else pushed it). */
  local: boolean
  /** Author of the tip commit — of the local ref when present, else of the remote ref. */
  authorName: string | null
  remotes: RemoteBranch[]
  /** null for remote-only branches. */
  pushState: PushState | null
  pushAhead: number
  pushBehind: number
  lastCommitAt: string | null
  lastCommitSubject: string | null
  /** Commits ahead of develop (or main when develop is absent) */
  ahead: number | null
  /** True when the branch never moved from its creation commit — merge state is undecidable. */
  untouched: boolean
  worktree: WorktreeStatus | null
  /** null = the target branch does not exist in this repo */
  mergedDevelop: boolean | null
  mergedMain: boolean | null
  mergedReleaseReady: string[]
  mergedRelease: string[]
}

export interface RepoStatus {
  name: string
  branches: BranchStatus[]
  extraWorktrees: WorktreeStatus[]
}

/** Coarse dev progress used by issue lists. Ordered: none < working < releaseReady < released. */
export type DevStage = 'none' | 'working' | 'releaseReady' | 'released'

export interface RepoStage {
  name: string
  stage: DevStage
  /** Extra tooltip detail, not a stage of its own. */
  mergedDevelop: boolean
  branches: string[]
}

export interface IssueStage {
  code: string
  stage: DevStage
  /** Only repos carrying a branch for this issue. */
  repos: RepoStage[]
}

export interface IssueGitStatus {
  /**
   * The checkout the scan walked. Present only on the desktop shell, which answers with an
   * absolute path; a relay target omits it, because design §5 does not let a path reach a browser
   * and a field that is always empty is a field somebody eventually fills.
   */
  root?: string
  repos: RepoStatus[]
}

// The changed-source viewer's wire types (RLY-3-3). They lived in `sourceDiffStore` while the
// only way to reach them was `invoke`; they are here now for the reason rule 2 of this file's
// header gives — an argument or a return value of the contract is named here — and re-exported
// from the store so nothing downstream changed its imports.

export interface ChangedFile {
  /** Repository-relative, which is what git itself prints. */
  path: string
  /** git's own letter: A added, M modified, D deleted, R renamed… */
  status: string
  additions: number
  deletions: number
  /** A working-tree change that is not in any commit yet. */
  uncommitted: boolean
}

/** Why a branch has nothing to show. Listed rather than hidden — see the Rust side. */
export type EmptyReason = 'noCommits' | 'merged' | 'noBaseline'

/** One commit behind a branch. `merged` means it was found in the baseline by issue code. */
export interface CommitInfo {
  sha: string
  short: string
  author: string
  date: string
  subject: string
  merged: boolean
  /** IST-41. Baselines (`develop`, `main`…) that contain a merged commit. Absent from an older
   *  relay app, and empty for a commit still ahead of the baseline. */
  baselines?: string[]
}

export interface BranchChanges {
  branch: string
  /** Baseline the committed files are measured against. */
  base?: string | null
  /**
   * Set when the branch has a checkout whose uncommitted changes are readable. **Opaque** — it is
   * an absolute path on the desktop shell and a repository handle on a relay target, and the only
   * thing a caller does with it is pass it back or test it for null.
   */
  worktree?: string | null
  files: ChangedFile[]
  commits: CommitInfo[]
  emptyReason?: EmptyReason | null
}

export interface RepoChanges {
  name: string
  /**
   * The handle this repository is addressed by on the next call. An absolute path on the desktop
   * shell; on a relay target the directory name inside the workspace (design §5 — no path reaches
   * the browser). Passed back verbatim as `DiffTarget.repoPath`, never parsed.
   */
  path: string
  branches: BranchChanges[]
}

export interface IssueChanges {
  /** Absent on a relay target, for the same reason as `IssueGitStatus.root`. */
  root?: string
  repos: RepoChanges[]
}

// The Git graph popup's wire types (IST-33).

export interface GitLogRef {
  /** `develop`, `origin/develop`, `v1.2.0` — without the `refs/…/` prefix. */
  name: string
  kind: 'branch' | 'remote' | 'tag'
}

export interface GitLogCommit {
  sha: string
  /** First parent first; two or more make it a merge. */
  parents: string[]
  author: string
  /** ISO 8601 author date. */
  date: string
  subject: string
  refs: GitLogRef[]
}

export interface GitLogWorktree {
  /** A masked name, not a location — relative to the workspace, or the directory's own name. */
  path: string
  /** Null when the checkout is detached. */
  branch: string | null
  head: string
  /** The checkout the workspace itself points at. */
  current: boolean
  dirty: boolean
}

export interface GitLogRepo {
  /** The handle `readGitLog` takes as `repo`: the root's directory name, or a submodule path. */
  name: string
  worktrees: GitLogWorktree[]
}

export interface GitLog {
  name: string
  /**
   * Every repository the workspace answers to — the root first, then its submodules — each with
   * its worktrees. Empty from a relay that predates submodule graphs, which reads as "only the
   * root".
   */
  repos: GitLogRepo[]
  /** Newest first, every child before its parents. */
  commits: GitLogCommit[]
  worktrees: GitLogWorktree[]
  hasMore: boolean
}

/** Which file a diff is wanted for, and from which of the three pictures. */
export interface DiffTarget {
  /** `RepoChanges.path` — a handle, not something to build a path out of. */
  repoPath: string
  branch: string
  base?: string | null
  /** `BranchChanges.worktree` when the file is uncommitted, else null. */
  worktree?: string | null
  /** Set when the file was picked under a commit rather than under the branch itself. */
  commit?: string | null
  file: ChangedFile
}

export interface TaskResult {
  command: string
  cwd: string
  exitCode: number | null
  stdout: string
  stderr: string
  durationMs: number
  truncated: boolean
  timedOut: boolean
}

export interface FileProposal {
  path: string
  resolvedPath: string
  exists: boolean
  diff: string
  addedLines: number
  removedLines: number
  isNew: boolean
}

export interface BranchResult {
  branch: string
  base: string
  cwd: string
  alreadyExisted: boolean
}

// ── Group 8: event subscription ──────────────────────────────────────────────

/**
 * The page a site widget was sitting on when it asked for the agent: the payload of the retired
 * desktop shell's `agent://widget/open`, and the answer to the app's `widget_take_pending`. It comes
 * from a page this app does not control and may be sent with no user action, so nothing here is
 * acted on until the user accepts it (`agentSessionStore.onWidgetOpen`, IST-87).
 */
export interface WidgetAgentContext {
  /** Server the widget addressed. Not every window that receives the event is on it. */
  trackerOrigin: string
  /** Widget integration key from the host page's script tag. Public by nature. */
  key: string
  /** Origin of the calling page as the desktop shell observed it — the one worth showing. */
  hostOrigin: string | null
  /** Origin the page claimed to be. Kept apart from the observed one on purpose. */
  claimedHostOrigin: string
  pageUrl: string
  pageTitle?: string | null
  issueCode?: string | null
  selection?: string | null
}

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

export interface JobStreamEvent {
  jobId?: string
  chunk?: string
  server?: string | null
}

/** The event streams a target publishes, and what each one carries. */
export interface AgentEventMap {
  'session/update': AgentSession
  'session/event': SessionStreamEvent
  'session/permission': SessionPermissionEvent
  'session/permission-resolved': SessionPermissionResolvedEvent
  'session/widget-open': WidgetAgentContext
  'job/update': Job
  'job/stream': JobStreamEvent
  // RLY-3-6 — a quick chat whose loop runs on the target computer reports through these.
  'quick/proposal': QuickProposal
  'quick/navigate': QuickNavigation
  'quick/tool-result': QuickToolResult
  // RLY-5-2 — a proposal settled, on every tab rather than only on the one that decided it.
  'quick/decided': QuickDecision
}

/** A write the target computer is holding for a decision (`quick.proposal`). */
export interface QuickProposal {
  conversationId: string
  proposalId: string
  /** The tool that would run — `create_issue`, `start_issue_work`, … */
  kind: string
  summary: string
  payload: Record<string, unknown>
}

/**
 * Where the screen that asked should go (`quick.navigate`).
 *
 * `targetTabId` is the id the prompt carried. A tab applies it only when it is its own —
 * one question must not move every open tab (design §5).
 */
export interface QuickNavigation {
  conversationId: string
  targetTabId: string
  /** A route name, with whatever that route needs — the `navigate_to` answer, carried across. */
  route: string
  label: string
  params: Record<string, unknown>
  filters: Record<string, unknown> | null
}

/**
 * A held write of a quick chat, settled (`quick.decided`).
 *
 * Published to every tab: the one that pressed the button already knows, and the one that did not
 * is the reason the event exists (design §8 "첫 응답만 적용하고 다른 탭에는 결정 상태를 전달한다").
 * `decidedByTabId` is what lets a tab tell the two apart. `jobId` appears on the launch of an
 * approved `start_issue_work`, not on the decision itself.
 */
export interface QuickDecision {
  conversationId: string
  proposalId: string
  decision: 'allow' | 'deny'
  decidedByTabId: string
  jobId: string | null
}

/** One settled tool call of a quick chat (`quick.tool-result`). A summary, not a result body. */
export interface QuickToolResult {
  conversationId: string
  toolCallId: string
  ok: boolean
  summary: string
}

/**
 * What a target that runs the quick-chat loop itself offers on top of `AgentTransport` (RLY-3-6).
 *
 * Deliberately not part of `AgentTransport`: the desktop shell answers `quickChat: 'direct'` and
 * has none of these, because there the loop runs in the tab (`utils/agentLocalLoop.ts`). A method
 * that threw on a target whose capabilities say `direct` would be a contradiction, so the methods
 * only exist where they work and the store narrows with `runsQuickChat()`.
 */
export interface QuickChatTransport {
  /** Starts a `kind: "quick"` conversation and answers with its id. */
  startQuickChat(args: QuickChatStartArgs): Promise<string>
  /**
   * One question. The turn runs on the target computer and reports as events. `attachmentIds` are
   * uploads to this conversation (IST-7), resolved by the app as `conversation.prompt`'s are.
   */
  sendQuickPrompt(
    conversationId: string,
    text: string,
    browserTabId: string,
    attachmentIds?: string[],
  ): Promise<void>
  /** Ends the turn in flight. The conversation and its transcript stay. */
  interruptQuickChat(conversationId: string): Promise<void>
  /**
   * Decides a held write. `browserTabId` is this tab's own name, echoed back on `quick.decided` so
   * the sibling tabs can tell this decision from their own (RLY-5-2).
   */
  approveQuickProposal(
    conversationId: string,
    proposalId: string,
    decision: 'allow' | 'deny',
    browserTabId?: string,
  ): Promise<void>
  /** Launches an approved `start_issue_work`. Once per command id, wherever it is sent from. */
  startQuickIssueWork(
    conversationId: string,
    proposalId: string,
    browserTabId?: string,
  ): Promise<void>
}

/** `runners.ask` (RLY-5-106). */
export interface RunnerAskArgs {
  runnerId: string
  /** Empty or absent: the runner's own default. */
  model?: string
  prompt: string
  /** Handles `stageDroppedFile` returned, uploaded without a conversation. */
  attachmentIds?: string[]
  /** How hard to think (RLY-5-112). Absent: the runner's own default. */
  effort?: 'low' | 'medium' | 'high'
}

export interface QuickChatStartArgs {
  orgId: string
  runnerId: string
  model?: string
  permissionMode?: string
  title?: string
  /**
   * Where the runner works (IST-6): a `wks_` workspace or a `fld_` folder from `pickWorkFolder`.
   * Absent is the app's default folder.
   */
  workspaceId?: string
}

/** Whether this target runs the quick-chat loop itself. */
export function runsQuickChat(
  transport: AgentTransport | null,
): transport is AgentTransport & QuickChatTransport {
  return !!transport && typeof (transport as Partial<QuickChatTransport>).startQuickChat === 'function'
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

  // 2. Runner / project metadata (runners, mappings, session defaults, templates).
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
  /** One question to a runner, its answer as text (RLY-5-106). See `RunnerAskArgs`. */
  askRunner(args: RunnerAskArgs): Promise<string>
  listSessionRunners(): Promise<SessionRunner[]>
  listProjectMappings(): Promise<ProjectMapping[]>
  setProjectMapping(mapping: ProjectMapping): Promise<ProjectMapping>
  removeProjectMapping(prefix: string, orgId?: string): Promise<void>
  /** Native folder picker. Resolves to null when the user cancels, which is not an error. */
  pickFolder(title?: string): Promise<string | null>
  /**
   * Gives a project mapping its checkout, by asking the **target computer** to open its folder
   * chooser (RLY-5-53).
   *
   * Separate from [`pickFolder`](AgentTransport.pickFolder) because the two answer different
   * questions. `pickFolder` returns a path to this window, which only a shell running on the target
   * machine can do. This one returns the *mapping*: over the relay the path never crosses, so
   * `hasRoot` is the whole answer, and the dialog happens over there.
   *
   * Optional: a transport with no registry (the server model) does not implement it.
   */
  registerProjectRoot?(mapping: {
    prefix: string
    orgId?: string
    workspaceId?: string
  }): Promise<ProjectMapping>
  /**
   * A working folder for the quick chat, chosen in the **target computer's** folder dialog (IST-6).
   *
   * `id` is what the quick chat is started with: the path itself on the desktop shell, a `fld_`
   * handle on a relay, where the path never crosses the protocol. `name` is the folder's last
   * component for the picker label, when the target says it. Null when the user cancels.
   *
   * Optional: without it the caller falls back to [`pickFolder`](AgentTransport.pickFolder).
   */
  pickWorkFolder?(): Promise<{ id: string; name?: string } | null>
  /**
   * The default working folder, chosen in the **target computer's** folder dialog (RLY-5-122).
   *
   * `setSessionSettings` cannot carry it over a relay — it is an absolute path (design §5) — so this
   * is the relay's road, like `registerProjectRoot` is for a project's checkout. `clear` goes back
   * to the app's own folder without a dialog. The answer is the settings as `getSessionSettings`
   * reads them; `defaultCwd` holds the path only when this browser is on that computer. A cancelled
   * dialog is `native_confirm_required`.
   *
   * Optional: a shell that owns the disk picks with `pickFolder` and saves the path itself.
   */
  pickDefaultCwd?(opts?: { clear?: boolean }): Promise<SessionSettings>
  getSessionSettings(): Promise<SessionSettings>
  setSessionSettings(settings: SessionSettings): Promise<SessionSettings>
  readTemplate(kind: TemplateKind): Promise<string>
  /** The template as it ships. `readTemplate` returns the edited copy, so it cannot answer this. */
  readDefaultTemplate(kind: TemplateKind): Promise<string>
  writeTemplate(kind: TemplateKind, content: string): Promise<void>

  // 3. Conversation / job queries — state that already exists on the target.
  listSessions(): Promise<AgentSession[]>
  readSessionTranscript(sessionId: string, maxBytes: number): Promise<string>
  /**
   * The part of the transcript just before what was last read, one page, as NDJSON (IST-26).
   * `more: false` once the start is reached. Optional: a transport without it shows only what
   * `readSessionTranscript` returned.
   */
  readOlderTranscript?(sessionId: string): Promise<{ text: string; more: boolean }>
  /**
   * The conversations the CLI already has on disk for one checkout.
   *
   * `target` is whatever addresses a checkout on this transport: an absolute path on the desktop
   * shell, a `wks_` workspace id (or a project prefix) on a relay. It is never parsed by the caller.
   */
  listCliSessions(target: string, limit: number): Promise<CliSession[]>
  listPendingPermissions(sessionId: string): Promise<PermissionRequest[]>
  listJobs(): Promise<Job[]>
  getJob(jobId: string): Promise<Job | null>
  readJobLog(jobId: string, stream: JobLogStream, tailBytes?: number): Promise<string>
  /**
   * The personal-trigger state of the target computer: which jobs it is running, and which queued
   * jobs it left alone and why (RLY-3-7, IST-23).
   *
   * A read and only a read. Nothing in the answer carries a prompt, an issue title or a path.
   */
  listTriggerState(): Promise<TriggerState>

  /**
   * Asks the target to list its trigger queue now instead of at the end of its poll interval
   * (IST-28). Only the loopback relay has it; elsewhere the queue is polled on its own timer.
   */
  pollTriggersNow?(): Promise<void>

  // 4. Message / control commands — everything that moves a conversation or job forward.
  startSession(args: StartSessionArgs): Promise<AgentSession>
  /**
   * `attachmentIds` are what `stageDroppedFile`/`pickFiles` returned for this target (RLY-3-5).
   * The relay resolves them to files on the agent computer; the Tauri target's ids *are* paths and
   * it inlines them the way the palette always has. Either way the caller never holds a path.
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
  dispatchJob(args: DispatchArgs): Promise<Job>
  cancelJob(jobId: string): Promise<void>

  // 5. Permission responses — the one call that unblocks a waiting agent.
  respondPermission(answer: PermissionAnswer): Promise<void>

  // 6. Git / file operations. Read-only scans plus the two guarded writes.
  scanIssueGitStatus(issueCode: string, fetch: boolean): Promise<IssueGitStatus>
  /** `releaseBranches` (IST-115-4) replaces the target's own idea of "released"; omitted = its own. */
  scanIssueStages(issueCodes: string[], releaseBranches?: string[]): Promise<IssueStage[]>
  /** The changed-file tree behind an issue's branches (RLY-3-3). */
  scanIssueChanges(issueCode: string): Promise<IssueChanges>
  /** One file's unified diff. `issueCode` names the scan the target came out of. */
  readIssueFileDiff(issueCode: string, target: DiffTarget): Promise<string>
  /**
   * The files one commit touched — how work that has already merged is reached. `issueCode` and
   * `repoPath` say which checkout: the shell resolves the second, a relay target the first.
   */
  readCommitFiles(issueCode: string, repoPath: string, sha: string): Promise<ChangedFile[]>
  /**
   * A project's commit graph and worktrees (IST-33). `skip` asks for the page after the first;
   * `repo` is a handle from `GitLog.repos`, and none means the root.
   */
  readGitLog(projectPrefix: string, skip?: number, repo?: string): Promise<GitLog>
  runTask(command: string, cwd: string): Promise<TaskResult>
  proposeFileChange(cwd: string, path: string, content: string): Promise<FileProposal>
  createBranch(cwd: string, name: string, base: string | null): Promise<BranchResult>

  // 7. Attachments. The strings these return and take are **opaque handles**, not paths: the
  //    Tauri target mints staged file paths, the relay mints `att_` ids (RLY-3-5). A caller that
  //    parses one is reading something the next target will spell differently.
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
