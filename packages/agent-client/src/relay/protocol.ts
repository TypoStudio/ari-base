// Relay protocol v1 contract, TS side. Derived from desktop/protocol/README.md (RLY-0-4);
// the Rust twin is desktop/src-tauri/src/runtime/protocol.rs. Byte layouts live in
// docs/relay-crypto-decision.md, not here — this file only names the JSON fields.
//
// Field names are camelCase and `direction` is kebab-case, matching desktop/protocol/fixtures/*.json
// and the EnvelopeHeader/CommandBinding of ./crypto.

export type Direction = 'device-to-browser' | 'browser-to-device'

/** Envelopes not bound to a conversation carry this reserved value (README §2.3). */
export const CONTROL_CONVERSATION_ID = '-'

/**
 * README §2.1. The first nine fields are exactly the AAD fields, in AAD byte order; `ciphertext`
 * and `signature` travel alongside but are not part of the AAD. `signature` is present on
 * commands and absent on events.
 */
export interface OuterEnvelope {
  protocolVersion: number
  /** Unique namespace of every other id in this contract (README §1, D8). */
  deploymentId: string
  keyGeneration: number
  senderId: string
  targetId: string
  conversationId: string
  seq: number
  expiresAtMs: number
  direction: Direction
  /** base64url of AES-256-GCM ct‖16B tag. */
  ciphertext: string
  /** base64url of the 64-byte r‖s ECDSA signature, 86 chars. Commands only. */
  signature?: string
}

/**
 * README §2.2. The four values the command signature covers that the envelope does not carry.
 * The other four (`deploymentId`, `conversationId`, `seq`, `expiresAtMs`) are read from the
 * envelope; together they form the `CommandBinding` of ./crypto/identity.ts.
 */
export interface CommandBindingFrame {
  commandId: string
  clientRequestId: string
  targetDeviceId: string
  generation: number
}

/** The POST body of `/v1/conversations/:id/commands` and the relayed equivalent. */
export interface CommandFrame {
  binding: CommandBindingFrame
  envelope: OuterEnvelope
}

// --- inner commands (README §3) ------------------------------------------------------------

/** README §3.0. Present on every command. */
/**
 * A P-256 public key, as `crypto/keys.ts` spells it. **Type-only** import: this module is otherwise
 * pure types and must stay importable by anything that only wants the shapes.
 */
import type { PublicJwk } from './crypto/keys'

export interface CommandBase {
  commandId: string
  clientRequestId: string
  /** Must equal `outer.conversationId`; mismatch is rejected at verification step 7. */
  conversationId: string
  /** Target execution generation. Control commands use 0. */
  generation: number
  issuedAtMs: number
  /** `null` means "run unconditionally"; never `null` on a state-changing command (§3.3). */
  expectedRevision: number | null
}

export type ConversationKind = 'issue' | 'quick'

export interface ConversationStartCommand extends CommandBase {
  type: 'conversation.start'
  kind: ConversationKind
  orgId: string
  workspaceId: string
  runnerId: string
  model: string
  mode: string
  projectId?: string
  issueCode?: string
  title?: string
}

export interface ConversationPromptCommand extends CommandBase {
  type: 'conversation.prompt'
  text: string
  attachmentIds?: string[]
  /**
   * Which tab asked (RLY-3-6, README §3.2).
   *
   * A quick chat's `navigate_to` moves the screen that asked and no other, and the app cannot
   * tell two tabs of one browser apart — they share a key, a session and a conversation. So the
   * tab names itself and the app puts the name back on `quick.navigate`. It authorises nothing.
   */
  browserTabId?: string
}

export interface ConversationInterruptCommand extends CommandBase {
  type: 'conversation.interrupt'
  turnId: string
  reason: string
}

export interface ConversationStopCommand extends CommandBase {
  type: 'conversation.stop'
  reason: string
}

export interface ConversationResumeCommand extends CommandBase {
  type: 'conversation.resume'
  runnerId: string
  resumeFromEventSeq: number
}

export interface ConversationSetModelCommand extends CommandBase {
  type: 'conversation.set-model'
  model: string
}

export interface ConversationSetModeCommand extends CommandBase {
  type: 'conversation.set-mode'
  mode: string
}

/** IST-111 — the composer's 사고모드. `''` is the runner's default. */
export interface ConversationSetEffortCommand extends CommandBase {
  type: 'conversation.set-effort'
  effort: string
}

/**
 * Forgets a conversation: its row, its events, its open prompts and the transcript on the target
 * computer (RLY-3-11).
 *
 * **No field.** The conversation removed is the envelope's own `conversationId`, so it goes through
 * the same ownership check every other `conversation.*` command gets rather than naming a target
 * that would have to be checked a second way. `expectedRevision` is `null`: there is no later state
 * for a revision to protect, and refusing a delete because another tab typed something is the wrong
 * answer. A conversation this server does not have is `no_conversation`.
 */
export interface ConversationRemoveCommand extends CommandBase {
  type: 'conversation.remove'
}

/**
 * Turns the server's copy of this conversation on or off (RLY-4-5, design §7).
 *
 * Sharing is **explicit and per conversation**: turning remote access on does not upload anything by
 * itself, and an unshared conversation has no row, no event and no key envelope on the server at all.
 * That is why this is a command rather than a browser-side setting — the plaintext lives on the
 * target computer, so only the app can encrypt it and only the app can decide to start.
 *
 * On `enabled: true` the app uploads the snapshot, the backlog and the attachments that conversation
 * needs, each sealed with the record key, and keeps syncing from then on — including while a browser
 * is connected over the loopback ("이때부터 공유 중인 대화는 직접 연결 중에도 동기화한다").
 *
 * On `enabled: false` it stops uploading **and then** deletes the server copy, in that order, because
 * the reverse races its own outbox. The `command.completed` result carries `backupRetentionDays` so
 * the screen can say how long a backup may still hold the ciphertext; a number the browser read from
 * its own `DELETE` response would be a delivery confirmation rather than an outcome (design §8).
 *
 * `expectedRevision` is `null`: sharing does not change what the conversation *is*, and refusing to
 * stop sharing because another tab typed a message would be the wrong answer.
 */
export interface ConversationShareCommand extends CommandBase {
  type: 'conversation.share'
  enabled: boolean
}

export type PermissionDecision = 'allow' | 'deny'

export interface PermissionRespondCommand extends CommandBase {
  type: 'permission.respond'
  permissionId: string
  turnId: string
  requestHash: string
  decision: PermissionDecision
  optionId: string
  /** Question text → chosen label, for a prompt that carried `questions`. Absent otherwise. */
  answers?: Record<string, string>
}

/**
 * Starts a background job on the target computer (RLY-3-4).
 *
 * **There is no `cwd`.** The directory is whatever the target resolves `workspaceId` to, and a
 * browser has no way to name one — design §5 in both directions. Every job-specific argument is
 * named here rather than left as an open bag, because the app parses this with
 * `deny_unknown_fields`: a field it cannot check is a field it must not accept.
 *
 * A follow-up turn carries `previousSessionId`, not a transcript — the runner resumes its own
 * session, so the conversation never has to travel back to the machine that holds it.
 */
export interface JobDispatchCommand extends CommandBase {
  type: 'job.dispatch'
  jobId: string
  jobKind: string
  workspaceId: string
  runnerId: string
  taskName?: string
  args?: string[]
  prompt?: string
  model?: string
  issueCode?: string
  previousSessionId?: string
}

export interface JobCancelCommand extends CommandBase {
  type: 'job.cancel'
  jobId: string
  reason: string
}

/** This server's jobs, newest first. Masked — no log paths, no pid, `workspaceId` for the tree. */
export interface JobListCommand extends CommandBase {
  type: 'job.list'
}

export interface JobGetCommand extends CommandBase {
  type: 'job.get'
  jobId: string
}

/**
 * A job's captured output. The log file's path comes off the job record on the target; there is
 * no path argument and no way to make one. `tailBytes` is a request, not a grant — the app caps
 * the answer at 256 KiB and sets `truncated` when it cut something off.
 */
export interface JobLogCommand extends CommandBase {
  type: 'job.log'
  jobId: string
  stream: 'stdout' | 'stderr'
  tailBytes?: number
}

/**
 * Runs one of the project's **own** commands (RLY-3-4).
 *
 * `command` is a name, not a shell line. The target checks it against a fixed read/build-only list
 * plus the workspace's own `package.json` scripts, and against shell metacharacters, *before
 * anything spawns*; anything else comes back as `task_not_allowed`. That is design §3's "브라우저
 * 요청을 범용 셸 실행으로 변환하지 않는다" — there is no field here in which an arbitrary program
 * could arrive, because the only field is compared against a list the user wrote.
 */
export interface WorkspaceRunTaskCommand extends CommandBase {
  type: 'workspace.run-task'
  workspaceId: string
  command: string
}

/**
 * Creates a branch — and only creates it. No checkout, no commit, no push: adding a ref cannot
 * lose work and everything past it can. A name git would read as an option or a ref expression is
 * `branch_name_invalid`, and `base` is checked by the same rule.
 */
export interface WorkspaceCreateBranchCommand extends CommandBase {
  type: 'workspace.create-branch'
  workspaceId: string
  name: string
  base?: string
}

/**
 * Describes a file change **without making it**. The answer is a unified diff and `applied: false`.
 *
 * There is deliberately no `workspace.apply-file-change` in v1. 설계서 §3 keeps 제안과 적용의
 * 구분, and applying is the larger decision: it stays on the target computer's own screen until a
 * ticket gives it its own approval step. `path` is workspace-relative; absolute or `..` is
 * `path_outside_workspace`, decided before the file is opened.
 */
export interface WorkspaceProposeFileChangeCommand extends CommandBase {
  type: 'workspace.propose-file-change'
  workspaceId: string
  path: string
  content: string
}

/**
 * The draft a site widget or a third-party page left behind (RLY-3-9). Taken, not read: the draft
 * is handed over once and the user still presses send — a page this app does not control fills an
 * input, never runs anything (설계서 §3, 사이트 위젯).
 */
export interface DraftTakeCommand extends CommandBase {
  type: 'draft.take'
  draftId: string
}

/**
 * The workspaces the target computer has registered (RLY-3-2). A read with no arguments.
 *
 * The answer deliberately carries **no `root`** — design §5. A workspace is addressed by its id,
 * and the absolute path it stands for stays on the machine that holds it; `hasRoot` is all the
 * browser is told, because a path in a response is a path a remote approval could learn.
 */
export interface WorkspaceListCommand extends CommandBase {
  type: 'workspace.list'
}

/**
 * Changes what a workspace starts a conversation with. An **omitted field is left unchanged**, not
 * cleared — so clearing a default is its own explicit empty string, and a form that only knows
 * about the model cannot wipe the runner it never rendered.
 */
export interface WorkspaceSetDefaultsCommand extends CommandBase {
  type: 'workspace.set-defaults'
  workspaceId: string
  defaultRunnerId?: string
  defaultModel?: string
  extraPrompt?: string
  /** IST-111. Same rule: omitted keeps, empty clears. */
  defaultEffort?: string
}

/**
 * Attaches a root folder to a workspace — and carries **no path**.
 *
 * The folder is chosen in the target computer's own native dialog; the browser only asks for that
 * dialog to be shown. A path field here would be the browser naming a directory to read, which is
 * the whole thing the native confirmation exists to prevent (README §3.2). When the dialog cannot
 * be shown or goes unanswered the answer is `native_confirm_required`, and there is no bypass.
 */
export interface WorkspaceRegisterRootCommand extends CommandBase {
  type: 'workspace.register-root'
  /** The workspace to (re-)register. Absent for a mapping that has none yet (RLY-5-53). */
  workspaceId?: string
  /** Addresses the mapping by prefix instead, creating the registry row if it is the first time. */
  projectPrefix?: string
  orgId?: string
}

/**
 * IST-6 — a working folder for a quick chat, chosen in the target computer's own folder dialog.
 *
 * No arguments and no path either way: the answer is `{ folderId: 'fld_…', name? }` — `name` (the
 * folder's last component) only for this computer's own browser — and the id goes into the quick
 * chat's `conversation.start.workspaceId`. It lives in the app's memory, so a restart forgets it.
 */
export interface WorkspacePickFolderCommand extends CommandBase {
  type: 'workspace.pick-folder'
}

export interface WorkspaceRemoveCommand extends CommandBase {
  type: 'workspace.remove'
  workspaceId: string
}

/**
 * The conversations the CLI itself already has on disk for one approved checkout (RLY-3-11).
 *
 * The desktop original took a `cwd` string and **checked nothing**, so the titles and opening
 * messages of any directory's CLI history were readable by whoever asked. Here the argument is a
 * `wks_` id and the directory comes from the registry on the target computer, which is the check the
 * original did not have — so an unregistered workspace answers `native_confirm_required` and another
 * server's id answers `workspace_not_found`. No path in either direction.
 */
export interface WorkspaceCliSessionsCommand extends CommandBase {
  type: 'workspace.cli-sessions'
  workspaceId: string
  /** A request, not a guarantee: the app caps it at 100 whatever is asked for. */
  limit?: number
}

/**
 * The git reads of RLY-3-3. Every one addresses a checkout by its `wks_` id — design §5 leaves the
 * browser no path to send and gives it none back. `repo` and `branch` are the **handles** an
 * earlier `workspace.git-changes` answered with (a directory name inside the workspace, a branch
 * name), which is why they are strings here and still not paths.
 */
export interface WorkspaceGitStatusCommand extends CommandBase {
  type: 'workspace.git-status'
  workspaceId: string
  issueCode: string
  /** Refresh remote-tracking refs first — the one git read that touches a network. */
  fetch?: boolean
}

export interface WorkspaceGitDiffCommand extends CommandBase {
  type: 'workspace.git-diff'
  workspaceId: string
  /** Repository-relative path. Absolute paths are never sent (README §3.2). */
  path?: string
  staged?: boolean
  ref?: string
  /** A ceiling the caller may lower, never raise — the app caps a diff answer at 512 KiB. */
  maxBytes?: number
}

export interface WorkspaceGitStagesCommand extends CommandBase {
  type: 'workspace.git-stages'
  workspaceId: string
  issueCodes: string[]
  /**
   * IST-115-4. Branches whose history counts as released, replacing the app's own rule
   * (`release/*`, else `main`/`master`). An entry is a branch name, or a prefix ending in `/*`.
   * Omitted when the user set none — an app older than the field rejects it (deny_unknown_fields).
   */
  releaseBranches?: string[]
}

export interface WorkspaceGitChangesCommand extends CommandBase {
  type: 'workspace.git-changes'
  workspaceId: string
  issueCode: string
}

/** `side` picks which picture is wanted; an unknown value is refused rather than defaulted. */
export type WorkspaceGitDiffSide = 'committed' | 'worktree' | 'commit'

export interface WorkspaceGitFileDiffCommand extends CommandBase {
  type: 'workspace.git-file-diff'
  workspaceId: string
  issueCode: string
  path: string
  side: WorkspaceGitDiffSide
  repo?: string
  branch?: string
  /** Required when `side` is `commit`. */
  commit?: string
}

export interface WorkspaceGitCommitFilesCommand extends CommandBase {
  type: 'workspace.git-commit-files'
  workspaceId: string
  sha: string
  repo?: string
}

/** IST-33. The commit graph and worktree list of one repository, paged with `skip`. */
export interface WorkspaceGitLogCommand extends CommandBase {
  type: 'workspace.git-log'
  workspaceId: string
  repo?: string
  limit?: number
  skip?: number
}

/**
 * One chunk of one upload (README §3.2, RLY-3-5).
 *
 * `conversationId` — the common field, not an extra one — is what the file belongs to and what its
 * quota is counted against; a composer with no conversation yet uses the control id. `sha256` is
 * the **whole file's** digest and rides on every chunk, so the last one is checked against a value
 * fixed before any byte was sent. `data` is this chunk's bytes, base64url.
 */
export interface AttachmentPutCommand extends CommandBase {
  type: 'attachment.put'
  attachmentId: string
  filename: string
  mimeType: string
  byteLength: number
  sha256: string
  chunkIndex: number
  chunkCount: number
  data: string
}

/**
 * A file a **remote** browser sealed and uploaded to the object store itself (RLY-4-6).
 *
 * The relayed counterpart of `attachment.put`, and deliberately not the same command. Over the
 * loopback the bytes ride in the frame; over the relay they would be megabytes through a queue whose
 * envelope cap is 256 KiB, so they go to S3 sealed with the conversation's **record key** — 1 MiB
 * chunks, with the name and the media type inside the sealed manifest that is chunk 0. What travels
 * here is only the shape of what is waiting.
 *
 * Nothing in it is trusted: the app presigns a GET for the same id, downloads, checks the digest,
 * opens every chunk under the record key, and re-runs every RLY-3-5 check against the plaintext
 * before a byte reaches its store (설계서 §7.1). A refusal deletes the object.
 */
export interface AttachmentPutRemoteCommand extends CommandBase {
  type: 'attachment.put-remote'
  attachmentId: string
  /** Including chunk 0, the sealed manifest. At least 2 for a file with any bytes in it. */
  chunkCount: number
  /** Ciphertext bytes of the whole object, as this browser uploaded it. */
  sizeBytes: number
  /** base64url of SHA-256 over the **ciphertext**. The app re-computes it over what it downloads. */
  sha256OfCiphertext: string
}

/** What the envelope's conversation has, masked — no path, no digest, no bytes. */
export interface AttachmentListCommand extends CommandBase {
  type: 'attachment.list'
}

/** A text excerpt or a small image, by id. There is deliberately no path argument. */
export interface AttachmentPreviewCommand extends CommandBase {
  type: 'attachment.preview'
  attachmentId: string
  maxBytes?: number
}

export interface AttachmentRemoveCommand extends CommandBase {
  type: 'attachment.remove'
  attachmentId: string
}

/**
 * A file that is already on the agent computer. No path argument by design (설계서 §8): the native
 * dialog over there is the only input, and what it returns still has to be inside a registered
 * project root. An unavailable dialog answers `native_confirm_required`.
 */
export interface AttachmentPickCommand extends CommandBase {
  type: 'attachment.pick'
}

export interface CapabilitiesGetCommand extends CommandBase {
  type: 'capabilities.get'
}

/**
 * The app's own diagnostics for **this** deployment (RLY-5-6, design §9).
 *
 * A control command with no arguments — there is nothing to name, because the answer is scoped to
 * the deployment the frame was opened under. See [`MetricsSnapshot`] for what comes back.
 */
export interface MetricsGetCommand extends CommandBase {
  type: 'metrics.get'
}

/**
 * The `metrics.get` result. Numbers only — `desktop/src-tauri/src/metrics.rs` has no field that could
 * hold anything else, which is what lets a status chip show it and a user paste it into a report.
 *
 * The three `commandToFirstEvent*` values are `null` until a command has run on this deployment:
 * "not measured" is not "zero milliseconds".
 */
export interface MetricsSnapshot {
  commandToFirstEventP50Ms: number | null
  commandToFirstEventP95Ms: number | null
  commandToFirstEventSamples: number
  pollRequestsTotal: number
  pollRequestsPerMinute: number
  pollWaitTotalMs: number
  outboxPendingBytes: number
  outboxPendingItems: number
  acksPending: number
  reconnectAttempts: number
  reconnectSuccesses: number
  leaseRenewOk: number
  leaseRenewFail: number
  commandsRelayedTotal: number
  eventsUploadedTotal: number
}

export interface RunnersListCommand extends CommandBase {
  type: 'runners.list'
  includeUnavailable?: boolean
}

export interface TemplatesGetCommand extends CommandBase {
  type: 'templates.get'
  templateId: string
  fallbackToDefault?: boolean
}

export interface TemplatesPutCommand extends CommandBase {
  type: 'templates.put'
  templateId: string
  scope: string
  body: string
  projectId?: string
}

/**
 * The personal-trigger pre-approval state of the target computer (RLY-3-7). A read with no
 * arguments, like `runners.list`: the browser asks what has been approved over there and what is
 * still waiting for a native confirmation. Approving is not on this list — it happens in the
 * target computer's own window and is deliberately not reachable by command (설계서 §8).
 */
export interface TriggerListCommand extends CommandBase {
  type: 'trigger.list'
}

/**
 * "List this server's queue now" (IST-28). Sent right after the user changed an issue, which is
 * when a personal trigger may have queued a job; the app's poll would otherwise come up to a
 * minute later. A hint — the server still decides what may be claimed. Answers `{ accepted }`.
 */
export interface TriggerPollNowCommand extends CommandBase {
  type: 'trigger.poll-now'
}

/**
 * What a page may say about a runner it wants registered (RLY-3-1).
 *
 * Deliberately **not** the stored `Runner` of `@/agent/transport`. That one carries the resolved
 * binary, the argument template and the stdin mode — what the app will actually spawn — and a page
 * composing one is the arbitrary local execution `runners::vet` exists to stop. Here a page says
 * *which* agent, and, if it insists on one the app does not ship, the exact command line it wants;
 * the app fills in the rest from its own preset table and puts anything outside it in front of the
 * person at that computer.
 *
 * `apiKey` and secret `env` values travel **one way**. They go to the target computer's credential
 * store and the answer is the masked record, whose only word on the subject is `hasApiKey`. On an
 * update, an omitted `apiKey` or an empty-string `env` value means "keep what is stored" — the page
 * has never been shown either, so it has nothing else it could send.
 */
export interface RelayRunnerSpec {
  type: string
  name: string
  /** The single-model form the app still reads when `models` is absent. Not sent any more. */
  model?: string
  /**
   * Every model this runner offers (RLY-5-75). An empty array is a decision — the user unticked
   * them all — and the app stores it as one; leaving the field out is what means "say nothing".
   */
  models?: string[]
  baseUrl?: string
  binary?: string
  /** argv, whole. Always a native confirmation on the target computer (README §3.2). */
  execCommand?: string[]
  env?: Record<string, string>
  /** IST-111 — thinking effort a new conversation starts at. Absent or empty = CLI default. */
  defaultEffort?: string
  /** IST-111 — permission mode a new conversation starts in when none is picked. */
  defaultMode?: string
  apiKey?: string
}

/** What every `runners.*` answer carries, and all it carries (README §3.2, design §5). */
export interface RelayMaskedRunner {
  runnerId: string
  kind: 'cli' | 'http'
  type: string
  name: string
  models: string[]
  /**
   * The resident-session protocol this runner speaks, or `null` when it can only run one-shot
   * (RLY-3-11). Derived on the target computer from the same allowlist its launcher uses, so it
   * cannot claim a protocol a session would not actually speak.
   */
  protocol?: SessionProtocol | null
  /** IST-111 — the runner's default thinking effort and permission mode. */
  defaultEffort?: string | null
  defaultMode?: string | null
  /** A credential is configured. Never the credential. */
  hasApiKey: boolean
  envCount: number
  /** A CLI runner's environment as stored, so the settings page can show and round-trip it. */
  env?: Record<string, string>
}

/** Wire protocol of a resident session, spelled as `runners.list` spells it. */
export type SessionProtocol = 'stream-json' | 'acp' | 'app-server'

/** One entry of `runners.list`'s `sessionRunners` — the desktop `session_runners` answer. */
export interface RelaySessionRunner {
  runnerId: string
  protocol: SessionProtocol
}

/** One row of `runners.probe`. **No `binaryPath`** — design §5 keeps paths off the wire. */
export interface RelayRunnerCandidate {
  kind: 'cli' | 'http'
  type: string
  name: string
  available: boolean
  /** The program's own one-line banner, dropped when it looks like a path. */
  version?: string | null
  /** HTTP candidates only: the preset's own address, a constant of the target app's build. */
  baseUrl?: string
  models?: string[]
}

/**
 * `settings.get` / `settings.put`'s session block.
 *
 * `defaultCwd` is absent on purpose: it is an absolute path, and design §5 keeps those off the
 * protocol in both directions. The answer carries `hasDefaultCwd` instead, and a `put` preserves
 * whatever is stored — a directory is granted by the folder dialog on the target computer and by
 * nothing a page can type.
 */
export interface RelaySessionSettings {
  idleTimeoutMin: number
  connectMcp: boolean
  defaultRunnerId?: string | null
}

/** One row of `templates.list`. The body comes from `templates.get`. */
export interface RelayTemplateEntry {
  templateId: string
  kind: string
  /** This server has saved its own copy, so "revert to the shipped text" has something to do. */
  hasCustom: boolean
}

/**
 * What agent CLIs and local model servers the target computer has (RLY-3-1).
 *
 * A read of that machine, so it is driven from the browser like any other read rather than being a
 * native confirmation — consenting to nothing, writing nothing. What would make it a leak is the
 * binary path, and the answer does not carry one.
 */
export interface RunnersProbeCommand extends CommandBase {
  type: 'runners.probe'
}

export interface RunnersAddCommand extends CommandBase {
  type: 'runners.add'
  runner: RelayRunnerSpec
}

export interface RunnersUpdateCommand extends CommandBase {
  type: 'runners.update'
  runnerId: string
  runner: RelayRunnerSpec
}

export interface RunnersRemoveCommand extends CommandBase {
  type: 'runners.remove'
  runnerId: string
}

export interface RunnersTestCommand extends CommandBase {
  type: 'runners.test'
  runnerId: string
}

/**
 * What models this runner can be asked for (RLY-5-74).
 *
 * Answers `{ models: string[] }`. An HTTP runner's list already rides on `runners.probe`; this is
 * for the CLI ones, where only codex can say — `codex app-server` speaks `model/list`. A runner
 * with nothing to ask answers an **empty list rather than an error**: "this one cannot say" is not
 * a failure, and the screen's answer to it is the manual entry it already has.
 */
export interface RunnersModelsCommand extends CommandBase {
  type: 'runners.models'
  runnerId: string
}

/**
 * One question to a runner, one answer back: `{ text }` (RLY-5-106). Nothing is recorded as a
 * conversation or a job. `attachmentIds` are uploads to the control conversation's bucket.
 */
export interface RunnersAskCommand extends CommandBase {
  type: 'runners.ask'
  runnerId: string
  model?: string
  prompt: string
  attachmentIds?: string[]
  /** RLY-5-112. Absent: the runner's own default. */
  effort?: 'low' | 'medium' | 'high'
}

/** App-wide (D8): every server's page reads and writes the same file on that computer. */
export interface SettingsGetCommand extends CommandBase {
  type: 'settings.get'
}

export interface SettingsPutCommand extends CommandBase {
  type: 'settings.put'
  session: RelaySessionSettings
}

/**
 * RLY-5-122 — the default working folder, which `settings.put` cannot carry (design §5).
 *
 * No path argument: the folder dialog on the target computer is the only input. `clear` goes back
 * to the app's own scratch directory without a dialog. Answered like `settings.get`, with the path
 * itself (`defaultCwd`) only for this computer's own browser.
 */
export interface SettingsPickDefaultCwdCommand extends CommandBase {
  type: 'settings.pick-default-cwd'
  clear?: boolean
}

export interface TemplatesListCommand extends CommandBase {
  type: 'templates.list'
}

// --- RLY-3-6: 빠른대화 -------------------------------------------------------------------------

/**
 * Decides a held write of a quick chat. The app applies it with its own login, so this says what
 * to do and carries nothing that could change what is applied.
 *
 * `expectedRevision` is `null`: two tabs answering at once are settled by "first decision wins",
 * exactly as `permission.respond` is (README §3.3).
 */
export interface QuickApproveCommand extends CommandBase {
  type: 'quick.approve'
  proposalId: string
  decision: PermissionDecision
  /**
   * Which tab decided (RLY-5-2). Echoed on `quick.decided` so a sibling tab can tell somebody
   * else's decision from its own answer landing. Optional, and authorises nothing.
   */
  browserTabId?: string
}

/**
 * Carries out an approved `start_issue_work` — the one approved change that finishes on the target
 * computer. Two tabs sending the same `commandId` dispatch one job (README §3.2, 빠른대화).
 */
export interface QuickStartIssueWorkCommand extends CommandBase {
  type: 'quick.start-issue-work'
  proposalId: string
  /** As on `quick.approve`: the launcher's own name, echoed on the `quick.decided` with the job. */
  browserTabId?: string
}

/**
 * Hands the target app the long-term ECDH key this browser wants its **record keys** wrapped to,
 * with the browser's own signature over it (RLY-4-4, README §3.2 기록 키 수신자 등록).
 *
 * A control command (`conversationId: '-'`): it is about this browser, not about one conversation.
 *
 * There is deliberately **no `browserKeyId` field**. The subject is the approved key the transport
 * saw sign the frame; a claim that named its own subject would let one approved browser register a
 * record-key recipient for another. And it travels on the **loopback** rather than through the
 * relay because design §7.2 does not let the app trust a public key the deployment server offered —
 * the loopback is the path that paragraph already calls the trusted one.
 */
export interface BrowserRegisterAgreementCommand extends CommandBase {
  type: 'browser.register-agreement'
  /** P-256 JWK. The public half of `BrowserIdentity.recordAgreeKeys`. */
  agreePublicJwk: PublicJwk
  /**
   * base64url of the 64-byte `r ‖ s` this browser's **identity** key made over
   * `"SITKRELAY-RECAGREE-v1" ‖ lp(deploymentId) ‖ lp(browserKeyId) ‖ lp(agreePub SEC1)`.
   * Built by `crypto/records.ts::claimAgreementKey`.
   */
  claim: string
}

export type InnerCommand =
  | ConversationStartCommand
  | ConversationPromptCommand
  | ConversationInterruptCommand
  | ConversationStopCommand
  | ConversationResumeCommand
  | ConversationSetModelCommand
  | ConversationSetModeCommand
  | ConversationSetEffortCommand
  | ConversationRemoveCommand
  | ConversationShareCommand
  | PermissionRespondCommand
  | JobDispatchCommand
  | JobCancelCommand
  | JobListCommand
  | JobGetCommand
  | JobLogCommand
  | WorkspaceRunTaskCommand
  | WorkspaceCreateBranchCommand
  | WorkspaceProposeFileChangeCommand
  | DraftTakeCommand
  | TriggerListCommand
  | TriggerPollNowCommand
  | WorkspaceListCommand
  | WorkspaceSetDefaultsCommand
  | WorkspaceRegisterRootCommand
  | WorkspacePickFolderCommand
  | WorkspaceRemoveCommand
  | WorkspaceCliSessionsCommand
  | WorkspaceGitStatusCommand
  | WorkspaceGitDiffCommand
  | WorkspaceGitStagesCommand
  | WorkspaceGitChangesCommand
  | WorkspaceGitFileDiffCommand
  | WorkspaceGitCommitFilesCommand
  | WorkspaceGitLogCommand
  | AttachmentPutCommand
  | AttachmentPutRemoteCommand
  | AttachmentListCommand
  | AttachmentPreviewCommand
  | AttachmentRemoveCommand
  | AttachmentPickCommand
  | CapabilitiesGetCommand
  | MetricsGetCommand
  | RunnersListCommand
  | TemplatesGetCommand
  | TemplatesPutCommand
  | TemplatesListCommand
  | RunnersProbeCommand
  | RunnersAddCommand
  | RunnersUpdateCommand
  | RunnersRemoveCommand
  | RunnersTestCommand
  | RunnersModelsCommand
  | RunnersAskCommand
  | SettingsGetCommand
  | SettingsPutCommand
  | SettingsPickDefaultCwdCommand
  | QuickApproveCommand
  | QuickStartIssueWorkCommand
  | BrowserRegisterAgreementCommand

// --- inner events (README §4) ---------------------------------------------------------------

/** README §4.1. Present on every event. */
export interface EventBase {
  conversationId: string
  generation: number
  /** Runtime event counter: gapless under (deploymentId, conversationId, generation). §3.1. */
  seq: number
  emittedAtMs: number
}

export type TurnRole = 'user' | 'assistant'

export interface ConversationTurn {
  turnId: string
  role: TurnRole
  startedAtMs: number
  endedAtMs: number | null
  /** Every text piece joined in order — all an app older than `parts` sends. */
  text: string
  /**
   * The turn in the order the runner produced it, with the tool calls between the text pieces
   * (IST-37). Absent from an older app.
   */
  parts?: TurnPart[]
}

/** One entry of `ConversationTurn.parts`. A call carries whether it succeeded, never its output. */
export type TurnPart =
  | { kind: 'text'; text: string }
  | {
      kind: 'toolCall'
      toolUseId: string
      name: string
      input: unknown
      inputTruncated?: boolean
      ok?: boolean
    }

export interface ConversationSnapshotEvent extends EventBase {
  type: 'conversation.snapshot'
  revision: number
  state: string
  kind: ConversationKind
  orgId: string
  projectId: string | null
  issueCode: string | null
  workspaceId: string
  runnerId: string
  model: string
  mode: string
  /** IST-111 — absent until an effort is picked, and from an app that predates it. */
  effort?: string
  title: string
  turns: ConversationTurn[]
  pendingPermissionIds: string[]
  /**
   * The same prompts as `pendingPermissionIds`, with everything needed to draw one and answer it
   * (RLY-3-11). Optional because an older app answers without it.
   *
   * This is what a tab that opens *after* a prompt was raised has to read: `permission.requested`
   * is long past the cursor a fresh snapshot starts from, so the ids alone left the browser with a
   * prompt it could neither render nor reply to — and the agent looked stopped for no reason.
   */
  pendingPermissions?: RelayPendingPermission[]
  /** Retention cut the head of the conversation off before this event number. */
  truncatedBeforeSeq: number | null
  /**
   * The first event `turns` was built from, when older events exist before it (IST-26). Older
   * turns are read page by page from here with `GET /v1/conversations/:id/history`. Absent when
   * `turns` already reaches the start, and from an app that predates the route.
   */
  historyBefore?: HistoryCursor
}

/** §4.3's `(generation, seq)` pair, as a position in the whole transcript (IST-26). */
export interface HistoryCursor {
  generation: number
  seq: number
}

export interface ConversationDeltaEvent extends EventBase {
  type: 'conversation.delta'
  turnId: string
  channel: string
  textDelta: string
}

/**
 * One tool the runner called, with the arguments it was called with (RLY-5-66).
 *
 * Replaces what the `tool` channel of `conversation.delta` used to carry — a display string built
 * from the arguments and then discarding them, which left the browser a row it could not expand.
 */
export interface ConversationToolCallEvent extends EventBase {
  type: 'conversation.tool-call'
  turnId: string
  /** The runner's own id. `conversation.tool-result` quotes it to find this row. */
  toolUseId: string
  name: string
  input: unknown
  /** The app trims long arguments; absent means they arrived whole. */
  inputTruncated?: boolean
}

/**
 * What that call answered (RLY-5-66).
 *
 * **Loopback only.** Tool output is file contents and command output, so `share::record_event`
 * leaves it off the relayed road: a browser on another computer sees the calls without them.
 */
export interface ConversationToolResultEvent extends EventBase {
  type: 'conversation.tool-result'
  turnId: string
  toolUseId: string
  ok: boolean
  text: string
  truncated?: boolean
}

export interface TurnStartedEvent extends EventBase {
  type: 'turn.started'
  turnId: string
  commandId: string
  role: TurnRole
  revision: number
}

export type TurnOutcome = 'completed' | 'interrupted' | 'failed' | 'unknown'

export interface TurnUsage {
  inputTokens: number
  outputTokens: number
}

export interface TurnEndedEvent extends EventBase {
  type: 'turn.ended'
  turnId: string
  commandId: string
  outcome: TurnOutcome
  revision: number
  usage?: TurnUsage
}

/**
 * A turn the app cannot account for (RLY-5-3, 설계서 §8).
 *
 * The app died between starting the CLI and recording the turn's end, so whether the outside world
 * changed cannot be established. Deliberately not a `turn.ended` with an `outcome`: there is no
 * outcome to state, and the UI's job is to say so and let a person decide. The app never re-sends
 * the prompt and never hands the conversation to another device — a "resume" offered on
 * `nativeSessionFound` is a button the user presses, not something that happens.
 */
export interface TurnUnverifiedEvent extends EventBase {
  type: 'turn.unverified'
  turnId: string
  /** Why it cannot be verified. `app_restart` is the only value the app emits. */
  reason: string
  /** The CLI still has a session of its own for this conversation, so a manual resume is possible. */
  nativeSessionFound?: boolean
}

export interface PermissionOption {
  optionId: string
  label: string
}

/**
 * One entry of `conversation.snapshot.pendingPermissions[]` (RLY-3-11).
 *
 * The same seven fields `permission.requested` carries — the snapshot is simply where a tab that was
 * not listening at the time gets them. The CLI's own request id is not among them, here either.
 */
export interface RelayPendingPermission {
  permissionId: string
  turnId: string
  requestHash: string
  toolName: string
  summary: string
  options: PermissionOption[]
  expiresAtMs: number
  /** Answerable only at the target computer (RLY-4-7). Absent means `false` — see the event. */
  native?: boolean
  /** `AskUserQuestion`'s choices — see the event. */
  questions?: RelayAskQuestion[]
}

/** One question of an `AskUserQuestion` prompt, as the CLI sent it. */
export interface RelayAskQuestion {
  question: string
  header?: string
  multiSelect?: boolean
  options?: Array<{ label: string; description?: string }>
}

export interface PermissionRequestedEvent extends EventBase {
  type: 'permission.requested'
  /** Opaque id; the CLI's own request id stays inside the app (README §4.2). */
  permissionId: string
  turnId: string
  requestHash: string
  toolName: string
  summary: string
  options: PermissionOption[]
  expiresAtMs: number
  /**
   * The decision can only be taken at the target computer (RLY-4-7).
   *
   * Design §8's last line — "대상 컴퓨터의 네이티브 확인이 필요한 동작은 원격 승인으로 우회하지
   * 않는다". Optional because the app leaves it off when it is false, so a prompt without the key is
   * an ordinary prompt rather than an unknown one. A prompt that has it is drawn **with no approve
   * button**: the app refuses such an answer anyway (`native_confirm_required`), and offering a
   * button that is guaranteed to be refused is the silent failure design §3 forbids.
   */
  native?: boolean
  /**
   * `AskUserQuestion`'s choices. Without them the box can only offer 허용/거부 over a prompt whose
   * whole point is its choices. Absent for every other prompt.
   */
  questions?: RelayAskQuestion[]
}

export interface PermissionDecidedEvent extends EventBase {
  type: 'permission.decided'
  permissionId: string
  turnId: string
  decision: PermissionDecision
  optionId: string
  decidedBy: string
  commandId: string
}

export interface JobProgressEvent extends EventBase {
  type: 'job.progress'
  jobId: string
  jobKind: string
  state: string
  percent: number
  logDelta: string
}

/** Accepted means "stored", not "executed" (README §4.2). */
export interface CommandAcceptedEvent extends EventBase {
  type: 'command.accepted'
  commandId: string
  clientRequestId: string
  revision: number
  duplicate: boolean
}

export interface CommandRejectedEvent extends EventBase {
  type: 'command.rejected'
  commandId: string
  clientRequestId: string
  code: string
  message: string
  currentRevision: number | null
  retryable: boolean
}

export interface CommandCompletedEvent extends EventBase {
  type: 'command.completed'
  commandId: string
  clientRequestId: string
  outcome: string
  revision: number
  /** Read commands return their response body here. */
  result: unknown
}

export interface RuntimeErrorEvent extends EventBase {
  type: 'runtime.error'
  code: string
  message: string
  fatal: boolean
  commandId?: string
}

/** A write the model asked for, run as a preview by the server and held for a decision. */
export interface QuickProposalEvent extends EventBase {
  type: 'quick.proposal'
  proposalId: string
  /** The tool that would run — `create_issue`, `start_issue_work`, … */
  kind: string
  summary: string
  /** The server's own preview of the change. Tracker data, never a path on that computer. */
  payload: Record<string, unknown>
}

/** Where the screen that asked should go. A tab that does not recognise `targetTabId` ignores it. */
export interface QuickNavigateEvent extends EventBase {
  type: 'quick.navigate'
  targetTabId: string
  /** The route **name** `navigate_to` answered with, not a URL. */
  route: string
  label?: string
  /** What that route needs. `issue-detail` without its code is not a screen. */
  params?: Record<string, unknown>
  filters?: Record<string, unknown>
}

/** One tool call of a quick chat, settled. A summary — the result body arrives as conversation text. */
export interface QuickToolResultEvent extends EventBase {
  type: 'quick.tool-result'
  toolCallId: string
  ok: boolean
  summary: string
}

/**
 * A held write, settled — heard by **every** tab (RLY-5-2, README §4.2).
 *
 * `quick.approve` answers only the tab that sent it, so a sibling kept an approval box open for a
 * change already applied. This is what `permission.decided` is for a permission prompt: first
 * decision wins, and the decision itself is an event. One per settled thing — the decision, and
 * then the launch of an approved `start_issue_work`, which carries `jobId`.
 */
export interface QuickDecidedEvent extends EventBase {
  type: 'quick.decided'
  proposalId: string
  decision: PermissionDecision
  /** The tab that decided, when the command named one. A recipient name, not a credential. */
  decidedByTabId?: string
  /** Present only on the launch of an approved `start_issue_work`. */
  jobId?: string
}

/**
 * An attachment of a shared conversation is on the server, sealed (RLY-4-6, 설계서 §7).
 *
 * Recorded by the app when it seals a stored attachment into a shared conversation, so a remote
 * browser learns the id exists without asking — the event stream is the only channel it has.
 *
 * **Three fields, and no name.** The name, the media type and the plaintext size are inside chunk 0,
 * which is ciphertext by the time this event is sealed; a browser that wants the chip's label
 * downloads the object and opens the manifest.
 */
export interface AttachmentSharedEvent extends EventBase {
  type: 'attachment.shared'
  attachmentId: string
  /** Including chunk 0, the sealed manifest. */
  chunkCount: number
  /** Ciphertext bytes of the object this browser will download. */
  sizeBytes: number
}

export type InnerEvent =
  | ConversationSnapshotEvent
  | ConversationDeltaEvent
  | ConversationToolCallEvent
  | ConversationToolResultEvent
  | TurnStartedEvent
  | TurnEndedEvent
  | TurnUnverifiedEvent
  | PermissionRequestedEvent
  | PermissionDecidedEvent
  | JobProgressEvent
  | CommandAcceptedEvent
  | CommandRejectedEvent
  | CommandCompletedEvent
  | RuntimeErrorEvent
  | QuickProposalEvent
  | QuickNavigateEvent
  | QuickToolResultEvent
  | QuickDecidedEvent
  | AttachmentSharedEvent

export type InnerMessage = InnerCommand | InnerEvent

export const COMMAND_TYPES = [
  'conversation.start',
  'conversation.prompt',
  'conversation.interrupt',
  'conversation.stop',
  'conversation.resume',
  'conversation.set-model',
  'conversation.set-mode',
  // IST-111 — the composer's 사고모드 picker.
  'conversation.set-effort',
  'permission.respond',
  // RLY-3-11 — the two rows of docs/relay-command-map.md that had no command at all.
  'conversation.remove',
  // RLY-4-5 — the 원격 공유 toggle.
  'conversation.share',
  'workspace.cli-sessions',
  'job.dispatch',
  'job.cancel',
  'draft.take',
  'trigger.list',
  'trigger.poll-now',
  'workspace.list',
  'workspace.set-defaults',
  'workspace.register-root',
  // IST-6 — the quick chat's 폴더 선택.
  'workspace.pick-folder',
  'workspace.remove',
  'workspace.git-status',
  'workspace.git-diff',
  'workspace.git-stages',
  'workspace.git-changes',
  'workspace.git-file-diff',
  'workspace.git-commit-files',
  'workspace.git-log',
  'attachment.put',
  'attachment.list',
  'attachment.preview',
  'attachment.remove',
  'attachment.pick',
  'capabilities.get',
  // RLY-5-6 — the 진단 read (design §9).
  'metrics.get',
  'runners.list',
  'templates.get',
  'templates.put',
  // RLY-3-1 — the 러너·설정·템플릿 group.
  'templates.list',
  'runners.probe',
  'runners.add',
  'runners.update',
  'runners.remove',
  'runners.test',
  'runners.models',
  'runners.ask',
  'settings.get',
  'settings.put',
  'settings.pick-default-cwd',
  // RLY-3-4 — the 작업 group.
  'job.list',
  'job.get',
  'job.log',
  'workspace.run-task',
  'workspace.create-branch',
  'workspace.propose-file-change',
  // RLY-3-6 — the 빠른대화 group.
  'quick.approve',
  'quick.start-issue-work',
  // RLY-4-4 — the record-key recipient registration.
  'browser.register-agreement',
  // RLY-4-6 — a remote upload, which went to the object store rather than into an envelope.
  'attachment.put-remote',
] as const satisfies readonly InnerCommand['type'][]

export const EVENT_TYPES = [
  'conversation.snapshot',
  'conversation.delta',
  'conversation.tool-call',
  'conversation.tool-result',
  'turn.started',
  'turn.ended',
  // RLY-5-3 — the 중단·확인 불가 mark a restart leaves on a turn it cannot account for.
  'turn.unverified',
  'permission.requested',
  'permission.decided',
  'job.progress',
  'command.accepted',
  'command.rejected',
  'command.completed',
  'runtime.error',
  // RLY-3-6 — the 빠른대화 group.
  'quick.proposal',
  'quick.navigate',
  'quick.tool-result',
  // RLY-5-2 — the decision itself, so the tab that did not press the button hears it too.
  'quick.decided',
  // RLY-4-6 — an attachment of a shared conversation is on the server, sealed. No name: it is in
  // chunk 0, which is ciphertext (설계서 §7.1).
  'attachment.shared',
] as const satisfies readonly InnerEvent['type'][]

const COMMAND_TYPE_SET: ReadonlySet<string> = new Set(COMMAND_TYPES)
const EVENT_TYPE_SET: ReadonlySet<string> = new Set(EVENT_TYPES)

export function isCommandType(type: string): type is InnerCommand['type'] {
  return COMMAND_TYPE_SET.has(type)
}

export function isEventType(type: string): type is InnerEvent['type'] {
  return EVENT_TYPE_SET.has(type)
}

export class ProtocolError extends Error {}

const OUTER_AAD_FIELDS = [
  'protocolVersion',
  'deploymentId',
  'keyGeneration',
  'senderId',
  'targetId',
  'conversationId',
  'seq',
  'expiresAtMs',
  'direction',
] as const

const DIRECTIONS: ReadonlySet<string> = new Set<Direction>(['device-to-browser', 'browser-to-device'])

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

/**
 * Narrows a `{ outer, inner }` fixture (desktop/protocol/fixtures/*.json) to the typed contract.
 * Throws on anything the contract does not name — an unknown `inner.type` above all, because a
 * message this build cannot interpret must not be handled as if it were understood (README §7:
 * no silent downgrade).
 */
export function parseFixture(json: unknown): { outer: OuterEnvelope; inner: InnerMessage } {
  if (!isRecord(json)) throw new ProtocolError('fixture must be an object')
  const { outer, inner } = json
  if (!isRecord(outer)) throw new ProtocolError('fixture.outer must be an object')
  if (!isRecord(inner)) throw new ProtocolError('fixture.inner must be an object')

  for (const field of OUTER_AAD_FIELDS) {
    if (!(field in outer)) throw new ProtocolError(`outer is missing "${field}"`)
  }
  if (typeof outer['ciphertext'] !== 'string') throw new ProtocolError('outer.ciphertext must be a string')
  if (typeof outer['direction'] !== 'string' || !DIRECTIONS.has(outer['direction'])) {
    throw new ProtocolError(`outer.direction is not a protocol direction: ${String(outer['direction'])}`)
  }

  const type = inner['type']
  if (typeof type !== 'string') throw new ProtocolError('inner.type must be a string')
  const command = isCommandType(type)
  if (!command && !isEventType(type)) throw new ProtocolError(`unknown inner.type "${type}"`)

  if (inner['conversationId'] !== outer['conversationId']) {
    throw new ProtocolError('inner.conversationId must equal outer.conversationId')
  }
  if (command && outer['direction'] !== 'browser-to-device') {
    throw new ProtocolError(`command "${type}" must be browser-to-device`)
  }
  if (!command && outer['direction'] !== 'device-to-browser') {
    throw new ProtocolError(`event "${type}" must be device-to-browser`)
  }

  return { outer: outer as unknown as OuterEnvelope, inner: inner as unknown as InnerMessage }
}
