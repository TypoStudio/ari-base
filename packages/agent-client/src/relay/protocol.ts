// Agent protocol v2 contract, TS side. Derived from protocol/README.md (the contract); the Rust
// twin is app/src-tauri/src/base/runtime/protocol.rs. Byte layouts are README §2 — this file only names
// the JSON fields.
//
// Field names are camelCase and `direction` is kebab-case, matching protocol/fixtures/*.json and the
// EnvelopeHeader/CommandBinding of ./crypto.

/**
 * The version this build speaks — the one definition (README §7). It is a byte of every envelope's
 * AAD, so a frame of another version does not open, and a page that met a v1 app does not fall back.
 */
export const PROTOCOL_VERSION = 2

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
  /**
   * The page's origin — `app://bundled` for a bundled screen — and the namespace of every other id
   * (README §1, §2). The wire name is v1's and stays: the vectors spell it.
   */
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

/**
 * What a conversation is about, in the terms of the product built on this app (README §3.2,
 * design §5.2) — an issue, a document, an order. The runtime does not interpret it: it stores it
 * sealed and hands it back on the snapshot and the list.
 *
 * Bounds the app enforces at decode: `kind` 1–64 of `[A-Za-z0-9_.:-]`; `id` 1–256 characters;
 * `title` ≤ 512; no control character in `id` or `title`; `meta` a JSON object ≤ 8 KiB serialised.
 * No other key.
 */
export interface ConversationContext {
  kind: string
  id: string
  title?: string
  meta?: Record<string, unknown>
}

export interface ConversationStartCommand extends CommandBase {
  type: 'conversation.start'
  runnerId: string
  model: string
  mode: string
  /** Absent: the app's default folder. Never the empty string. */
  workspaceId?: string
  /** At most 512 characters (code points), no control character; checked at decode, as `context.title`. */
  title?: string
  context?: ConversationContext
  /** Role instructions for this conversation only, ≤ 32 KiB (design §5.4). Applied from P4. */
  instructions?: string
}

export interface ConversationPromptCommand extends CommandBase {
  type: 'conversation.prompt'
  text: string
  attachmentIds?: string[]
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
 * The asking origin's workspaces (README §3.2, §8). A read with no arguments. A workspace is
 * addressed by its id; the folder `root` is added only for a screen on this computer, and
 * `hasRoot` is what every asker is told.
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
 * Chooses a workspace's root folder — and carries **no path**.
 *
 * The folder is chosen in the target computer's own native dialog; the browser only asks for that
 * dialog to be shown. A path field here would be the browser naming a directory to read, which is
 * the whole thing the native confirmation exists to prevent (README §3.2). When the dialog cannot
 * be shown or goes unanswered the answer is `native_confirm_required`, and there is no bypass.
 */
export interface WorkspaceRegisterRootCommand extends CommandBase {
  type: 'workspace.register-root'
  /**
   * The workspace's key under this origin, `^[A-Za-z0-9][A-Za-z0-9._:/-]{0,127}$`. A storage key and
   * part of the dialog's title, never a path component. An existing key re-registers that
   * workspace's root; a new key creates the row. A fork puts its own identifier here.
   */
  key: string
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
  /** Unpadded, canonical base64url of the 32-byte digest (43 characters); checked at decode. */
  sha256: string
  chunkIndex: number
  chunkCount: number
  data: string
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
 * The `metrics.get` result. Integers only — `app/src-tauri/src/base/metrics.rs` has no field that could
 * hold anything else. Every field is optional: the list is the app's, not a fixture's (README §3.2).
 *
 * The three `commandToFirstEvent*` values are `null` until a command has run on this deployment:
 * "not measured" is not "zero milliseconds".
 */
export interface MetricsSnapshot {
  commandToFirstEventP50Ms?: number | null
  commandToFirstEventP95Ms?: number | null
  commandToFirstEventSamples?: number
  pollRequestsTotal?: number
  pollRequestsPerMinute?: number
  pollWaitTotalMs?: number
  reconnectAttempts?: number
  reconnectSuccesses?: number
  /** Any other integer field `metrics.rs` emits. README §3.2: the list is not pinned by a fixture. */
  [field: string]: number | null | undefined
}

export interface RunnersListCommand extends CommandBase {
  type: 'runners.list'
  includeUnavailable?: boolean
}

/**
 * What a page may say about a runner it wants registered (RLY-3-1).
 *
 * Deliberately **not** the stored `Runner` of `transport/AgentTransport.ts`. That one carries the resolved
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
  defaultModel?: string
  apiKey?: string
  /** P4 — tools for an OpenAI-compatible server the app cannot probe. Absent keeps what is stored. */
  tools?: 'on' | 'off'
  /** P4 — output ceiling of one model request. Absent keeps what is stored; the app's default is 8192. */
  maxOutputTokens?: number
}

/** P4 — who pays for a runner's turns. Derived by the app from the runner; a page cannot set it. */
export type RunnerBilling = 'subscription' | 'metered' | 'local'

/** P4 — whether a runner's conversations get the app's tools (README §3.2, 러너). */
export type RunnerToolSupport = 'always' | 'per-model' | 'opt-in' | 'none'

/**
 * P4 — how a CLI runner without a resident session is launched. `unrestricted` runs without asking,
 * so each such conversation needs this computer's own confirmation.
 */
export type RunnerOneshotForm = 'restricted' | 'unrestricted'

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
  defaultModel?: string | null
  /**
   * The name a person is shown for a model, by model, where the record's name is an alias made up
   * to be unique (the built-in model's `hf-…`). Absent when every name is shown as it is.
   */
  modelLabels?: Record<string, string>
  /** A credential is configured. Never the credential. */
  hasApiKey: boolean
  envCount: number
  /**
   * A CLI runner's environment, so the settings page can show and round-trip it. From P4 the value
   * of a credential-shaped key is empty — which `runners.update` reads as "keep what is stored".
   */
  env?: Record<string, string>
  // ── P4 account fields (README §3.2, 러너). Optional: a P3 app does not send them. ──
  billing?: RunnerBilling
  /** The app made and owns this account's configuration directory. */
  managed?: boolean
  /** The account's sign-in was checked. Absent when it was not or cannot be. */
  signedIn?: boolean
  /** The CLI reported a usage limit and no turn has succeeded since. */
  limited?: boolean
  /** Provider-reported subscription limits; absent when the provider did not supply them. */
  quota?: { updatedAt?: number; windows: Array<{ label: string; usedPercent?: number; remainingPercent?: number; resetsAt?: number }> }
  tools?: RunnerToolSupport
  oneshot?: RunnerOneshotForm
  /**
   * S-36 — `true` when this one-shot CLI can take its prompt only as a command-line argument, which
   * every user of the target computer can read (`ps`). Absent otherwise, and from an app that does not say.
   */
  promptInArgv?: boolean
  /** Usable for `runners.ask`. */
  ask?: boolean
  /**
   * The prices the user stored for this account, USD per million tokens by model — the map
   * `accounts_set_prices` replaces. Present (`{}` when none) once the app sends it; absent from an
   * app that does not, so a page cannot tell "no prices" from "not told".
   */
  prices?: Record<string, ModelPrice>
}

/** USD per million tokens, as the user entered it (`accounts::Price`). */
export interface ModelPrice {
  inPerMTok: number
  outPerMTok: number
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
  /** HTTP candidates only: the server answered only that it wants a key (401/403), so no models. */
  needsKey?: boolean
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
  /** P4 — role defaults. Absent on a `put` keeps what is stored. */
  roles?: RelayRoleDefaults
}

/** P4 — one role's runner, and optionally its model (README §3.2, 설정). */
export interface RelayRoleChoice {
  runnerId: string
  model?: string
}

/**
 * P4 — `chat` is what a conversation picker pre-selects; `work` is the runner of a `runners.ask`
 * that names none (then `chat`, then `defaultRunnerId`); `screen` is a fork's own screen's.
 */
export interface RelayRoleDefaults {
  chat?: RelayRoleChoice
  work?: RelayRoleChoice
  screen?: RelayRoleChoice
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
  /** P4 — absent: the role default (`work`, else `chat`, else `defaultRunnerId`); none is `runner_required`. */
  runnerId?: string
  model?: string
  prompt: string
  attachmentIds?: string[]
  /** RLY-5-112. Absent: the runner's own default. */
  effort?: 'low' | 'medium' | 'high'
}

/** `runners.ask`'s `command.completed.result` (P4): cut at 1 MiB with `truncated: true`. */
export interface RelayAskAnswer {
  text: string
  truncated?: boolean
  usage?: TurnUsage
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
  | PermissionRespondCommand
  | WorkspaceListCommand
  | WorkspaceSetDefaultsCommand
  | WorkspaceRegisterRootCommand
  | WorkspaceRemoveCommand
  | WorkspaceCliSessionsCommand
  | AttachmentPutCommand
  | AttachmentListCommand
  | AttachmentPreviewCommand
  | AttachmentRemoveCommand
  | AttachmentPickCommand
  | CapabilitiesGetCommand
  | MetricsGetCommand
  | RunnersListCommand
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
  /** P4 — the turn's `turn.ended.outcome`. Absent while it runs, and from an older app. */
  outcome?: TurnOutcome
}

/** One entry of `ConversationTurn.parts`. A call carries whether it succeeded, never its output. */
export type TurnPart =
  // `parentToolUseId`: a sub-agent wrote it — kept as its own part, and not in the turn's `text`.
  | { kind: 'text'; text: string; parentToolUseId?: string }
  | {
      kind: 'toolCall'
      toolUseId: string
      name: string
      input: unknown
      inputTruncated?: boolean
      ok?: boolean
      /** P4 — the call's `conversation.tool-call.source`: `host` for the app's own tool. */
      source?: 'host'
      /** The call started a sub-agent (its `input` has `description` and `prompt`). */
      subagent?: true
      /** A sub-agent made this call: the `toolUseId` of the call that started that sub-agent. */
      parentToolUseId?: string
    }

export interface ConversationSnapshotEvent extends EventBase {
  type: 'conversation.snapshot'
  revision: number
  state: string
  /** The workspace chosen at start; absent means the app's default folder. */
  workspaceId?: string
  /** The object `conversation.start` carried, unchanged. */
  context?: ConversationContext
  runnerId: string
  model: string
  mode: string
  /** IST-111 — absent until an effort is picked, and from an app that predates it. */
  effort?: string
  /** `start.title`, else `context.title`. */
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
  /** A `user` question the app's own code sent: `textDelta` is the plain line shown for it. */
  fromApp?: boolean
  /** A sub-agent wrote this (`assistant` or `thought`): the `toolUseId` of the call that started it. */
  parentToolUseId?: string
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
  /**
   * P4 — `host` when the app's tool host answered the call; `name` is then the host's own tool name
   * on every runner. Absent for a runner's own tool.
   */
  source?: 'host'
  /** This call starts a sub-agent. Its `input` has `description` and `prompt`. */
  subagent?: true
  /** A sub-agent made this call: the `toolUseId` of the call that started that sub-agent. */
  parentToolUseId?: string
}

/** What that call answered (RLY-5-66). `toolUseId` pairs it with its `conversation.tool-call`. */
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

/**
 * `turn.ended.usage` and a `runners.ask` answer's `usage` (README §4.2). Every key optional: a runner
 * reports what it knows. `contextTokens`/`contextWindow` describe a resident session's context; the
 * token counts are this turn's; `costUsd` is the runner's own figure.
 */
export interface TurnUsage {
  contextTokens?: number
  contextWindow?: number
  inputTokens?: number
  outputTokens?: number
  cacheReadTokens?: number
  cacheWriteTokens?: number
  costUsd?: number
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
  /** The change a write or edit would make — see the event. */
  change?: RelayPermissionChange
}

/**
 * What a file write or edit would change, bounded, so an approval is a decision on content rather
 * than on a path. Proposed, additive: absent for every other tool and from an app that does not
 * send it, and then the request is drawn as before (the tool over its `summary`).
 */
export interface RelayPermissionChange {
  /**
   * `edit`: replaces `oldText` by `newText` in the file. `write`: `newText` becomes the whole file.
   * `patch`: `newText` is a unified diff (`@@ -a,b +c,d @@` hunks, a header's trailing words saying
   * what the hunk is) — several edits, every occurrence, a notebook cell, several files — no `oldText`.
   */
  tool: 'edit' | 'write' | 'patch'
  /** The file as the tool names it (several, comma-separated, for a patch of several files). */
  path: string
  /** `edit` only. */
  oldText?: string
  newText?: string
  /** A text was cut at the app's bound; what is shown is its start. */
  truncated?: boolean
  /** The texts were left out: one holds a NUL byte (`binary`) or is past the app's limit (`too_large`). */
  omitted?: 'binary' | 'too_large'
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
  /** What a write or edit would change (`RelayPermissionChange`). Absent for every other tool. */
  change?: RelayPermissionChange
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
  | CommandAcceptedEvent
  | CommandRejectedEvent
  | CommandCompletedEvent
  | RuntimeErrorEvent

export type InnerMessage = InnerCommand | InnerEvent

// --- feature messages (README §3.8, §4.5) -----------------------------------------------------

/**
 * A command an app feature adds to the protocol (README §3.8): `type` is `<prefix>.<name>`, where
 * `<prefix>` is the feature's label, with the common fields of §3.0 and the feature's own fields. The
 * app decodes it against the feature's own table and refuses anything that table does not name.
 */
export interface FeatureCommand extends CommandBase {
  type: string
  [field: string]: unknown
}

/** An event an app feature records in a conversation (README §4.5): the fields of §4.1 and its own. */
export interface FeatureEvent extends EventBase {
  type: string
  [field: string]: unknown
}

export type FeatureMessage = FeatureCommand | FeatureEvent

/** README §3.2 — the 33 commands, in the table's order. */
export const COMMAND_TYPES = [
  'conversation.start',
  'conversation.prompt',
  'conversation.interrupt',
  'conversation.stop',
  'conversation.resume',
  'conversation.set-model',
  'conversation.set-mode',
  'conversation.set-effort',
  'conversation.remove',
  'permission.respond',
  'workspace.list',
  'workspace.set-defaults',
  'workspace.register-root',
  'workspace.remove',
  'workspace.cli-sessions',
  'attachment.put',
  'attachment.list',
  'attachment.preview',
  'attachment.remove',
  'attachment.pick',
  'capabilities.get',
  'metrics.get',
  'runners.list',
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
] as const satisfies readonly InnerCommand['type'][]

/** README §4.2 — the 13 events. */
export const EVENT_TYPES = [
  'conversation.snapshot',
  'conversation.delta',
  'conversation.tool-call',
  'conversation.tool-result',
  'turn.started',
  'turn.ended',
  'turn.unverified',
  'permission.requested',
  'permission.decided',
  'command.accepted',
  'command.rejected',
  'command.completed',
  'runtime.error',
] as const satisfies readonly InnerEvent['type'][]

const COMMAND_TYPE_SET: ReadonlySet<string> = new Set(COMMAND_TYPES)
const EVENT_TYPE_SET: ReadonlySet<string> = new Set(EVENT_TYPES)

export function isCommandType(type: string): type is InnerCommand['type'] {
  return COMMAND_TYPE_SET.has(type)
}

export function isEventType(type: string): type is InnerEvent['type'] {
  return EVENT_TYPE_SET.has(type)
}

/**
 * Whether `type` is a feature's message under `featurePrefix` (README §3.8, §4.5): `<prefix>.<name>`
 * with a non-empty name, and never a type of the base's tables — a name the base has is the base's.
 * Without a prefix nothing is a feature's.
 */
export function isFeatureType(type: string, featurePrefix: string | undefined): boolean {
  if (!featurePrefix) return false
  return (
    type.length > featurePrefix.length + 1 &&
    type.startsWith(`${featurePrefix}.`) &&
    !COMMAND_TYPE_SET.has(type) &&
    !EVENT_TYPE_SET.has(type)
  )
}

/** Narrows an event to a feature's (README §4.5), for a client built with that feature's prefix. */
export function isFeatureEvent(
  event: { type: string },
  featurePrefix: string | undefined,
): event is FeatureEvent {
  return isFeatureType(event.type, featurePrefix)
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

/** What a reader that knows one app feature passes: that feature's label (README §3.8). */
export interface FeatureOptions {
  featurePrefix: string
}

/**
 * Narrows a `{ outer, inner }` fixture (protocol/fixtures/*.json) to the typed contract.
 * Throws on anything the contract does not name — an unknown `inner.type` above all, because a
 * message this build cannot interpret must not be handled as if it were understood (README §7:
 * no silent downgrade).
 *
 * With `featurePrefix`, a feature's message (`<prefix>.<name>`, README §3.8, §4.5) is read too. Its
 * kind comes from the direction — a command travels browser-to-device and carries `commandId`, an
 * event travels device-to-browser and carries `seq` — because the name alone does not say.
 */
export function parseFixture(json: unknown): { outer: OuterEnvelope; inner: InnerMessage }
export function parseFixture(
  json: unknown,
  options: FeatureOptions,
): { outer: OuterEnvelope; inner: InnerMessage | FeatureMessage }
export function parseFixture(
  json: unknown,
  options?: FeatureOptions,
): { outer: OuterEnvelope; inner: InnerMessage | FeatureMessage } {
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
  const feature = isFeatureType(type, options?.featurePrefix)
  const command = isCommandType(type) || (feature && outer['direction'] === 'browser-to-device')
  if (!command && !isEventType(type) && !feature) throw new ProtocolError(`unknown inner.type "${type}"`)
  if (feature && command && typeof inner['commandId'] !== 'string') {
    throw new ProtocolError(`feature command "${type}" is missing commandId`)
  }
  if (feature && !command && typeof inner['seq'] !== 'number') {
    throw new ProtocolError(`feature event "${type}" is missing seq`)
  }

  if (inner['conversationId'] !== outer['conversationId']) {
    throw new ProtocolError('inner.conversationId must equal outer.conversationId')
  }
  if (command && outer['direction'] !== 'browser-to-device') {
    throw new ProtocolError(`command "${type}" must be browser-to-device`)
  }
  if (!command && outer['direction'] !== 'device-to-browser') {
    throw new ProtocolError(`event "${type}" must be device-to-browser`)
  }

  return {
    outer: outer as unknown as OuterEnvelope,
    inner: inner as unknown as InnerMessage | FeatureMessage,
  }
}
