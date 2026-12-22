// View models: what the components render. A store adapter (P5, `useSyncExternalStore` over the
// framework-free stores in `@ari/agent-client`) fills these; nothing here imports that package.
//
// The shapes follow what the Vue components read from the Pinia stores (`AgentSession`,
// `SessionItem`, `PermissionRequest`, `AgentToast`, `AgentTargetStatus`, runner and settings
// records) and the relay protocol events, with issue fields replaced by an opaque `context`
// (protocol v2, design §5.2). See `.omc/reports/p5a-agent-ui.md` for the field-by-field mapping.

import type { ReactNode } from 'react'

// ── sessions ────────────────────────────────────────────────────────────────────────────────

export type SessionStatus = 'starting' | 'idle' | 'running' | 'exited' | 'failed'
export type SessionProtocol = 'stream-json' | 'acp' | 'app-server'

/** Protocol v2 `conversation.start.context` — opaque to the runtime, shown as the title fallback. */
export interface ConversationContext {
  kind: string
  id: string
  title?: string
}

/** One row of the session list. */
export interface SessionSummary {
  id: string
  title?: string
  context?: ConversationContext
  status: SessionStatus
  /** Epoch ms. */
  createdAt: number
  /** Epoch ms of the last prompt or event. */
  lastActivityAt: number
  /** Pending permission prompts or questions for this session. Non-zero on a live session = needs a reply. */
  pendingPermissions: number
  runnerName?: string
  model?: string
  /** Last path segment of the working folder — never an absolute path (design §5). */
  folderLabel?: string
  /** `--permission-mode`; '' or 'default' is not shown. */
  permissionMode?: string
  /** Ended, and the CLI kept its own session, so "resume" can continue it. */
  resumable?: boolean
  /** Which origin's screen started it, when that is not the current one. Shown in the meta line. */
  originLabel?: string
  /** The app no longer has it (removed elsewhere): it is over, and a start under its id begins it anew. */
  lost?: boolean
}

export type SessionGroupKey = 'needsReply' | 'running' | 'idle' | 'ended'

// ── conversation ────────────────────────────────────────────────────────────────────────────

export interface AuthMethodView {
  id: string
  name: string
  description?: string
}

export interface SessionModeView {
  id: string
  name: string
  description?: string
}

/** The conversation shown in the chat window (`AgentSession` + the store's turn state). */
export interface ChatSessionView {
  id: string
  title?: string
  context?: ConversationContext
  workspaceId?: string
  status: SessionStatus
  /** A prompt was sent and its turn has not started yet. */
  awaitingReply?: boolean
  /** Epoch ms the current turn started; drives the elapsed timer while running. */
  turnStartedAt?: number | null
  protocol?: SessionProtocol
  runnerId: string
  model: string
  effort?: string
  permissionMode?: string
  /** Modes named by the agent (ACP). Empty means the fixed PERMISSION_MODES list applies. */
  modes?: SessionModeView[]
  /** The next prompt restarts an ended session by itself, so the composer stays usable. */
  revivesOnPrompt?: boolean
  resumable?: boolean
  /** Non-empty = the agent asked for sign-in. */
  authMethods?: AuthMethodView[]
  error?: string
  contextTokens?: number
  contextWindow?: number
  /** Older history: true = more available, 'loading' = a page is on its way. */
  olderHistory?: boolean | 'loading'
}

export interface RunnerOption {
  id: string
  name: string
  models: string[]
  /** The name shown for a model whose stored name is a made-up alias, by model. */
  modelLabels?: Record<string, string>
  kind?: 'cli' | 'http'
  provider?: string
  protocol?: SessionProtocol | null
}

export interface SentAttachmentView {
  name: string
  /** Image URL to draw a thumbnail from — blob:, same-origin or attachment URL only. */
  preview?: string
}

export type TurnOutcome = 'completed' | 'interrupted' | 'failed' | 'unknown'

/**
 * One row of the conversation. `key` must be stable for the row's lifetime (React key, expand state):
 * the adapter derives it from turnId / toolUseId / event seq — the Vue store had no ids.
 */
export type TimelineItem =
  | { kind: 'user'; key: string; text: string; attachments?: SentAttachmentView[] }
  | { kind: 'assistant'; key: string; text: string; streaming?: boolean }
  | { kind: 'thinking'; key: string; text: string; streaming?: boolean }
  | {
      kind: 'tool'
      key: string
      name: string
      /** Raw arguments (protocol `input: unknown`), or the store's pre-formatted string. */
      input?: unknown
      inputTruncated?: boolean
      /** `undefined` while the call is still running. */
      result?: string
      /** `false` = the call failed. */
      resultOk?: boolean
      resultTruncated?: boolean
      durationMs?: number
      /** This call started a sub-agent; its `input` has `description` and `prompt`. */
      subagent?: boolean
      /** Sub-agent call only: what that sub-agent did, in order (text, calls, sub-agents it started). */
      children?: TimelineItem[]
      /** Sub-agent call only: how many of its oldest steps were left out. */
      childrenDropped?: number
    }
  /** `durationMs` — how long the answer took, from the question to the turn's end; absent when not known. */
  | { kind: 'turnEnd'; key: string; outcome?: TurnOutcome; durationMs?: number }
  | { kind: 'error'; key: string; text: string }
  /** A stream-json call the CLI denied outright and reported afterwards. */
  | { kind: 'denied'; key: string; toolName: string; text: string }
  /** The app restarted mid-turn and cannot say what happened (protocol `turn.unverified`). */
  | { kind: 'unverified'; key: string; resumable?: boolean }
  /** The middle of a long transcript was dropped. */
  | { kind: 'elided'; key: string }
  | { kind: 'notice'; key: string; text: string }

// ── artifacts ───────────────────────────────────────────────────────────────────────────────

/**
 * Something a conversation made that is worth reading beside it — a document the agent wrote. The
 * conversation window finds them with a function over its rows (`AgentChatWindowProps.artifacts`),
 * draws a card under the tool call that made each, and opens the one clicked in a panel at its side.
 */
export interface ChatArtifact {
  /** The same id is the same thing; a later one in the conversation is its newer state, and the panel shows the newest. */
  id: string
  /** The `key` of the tool row it came from: the card is drawn under that row. */
  callKey: string
  title: string
  /** What kind of thing it is, in the reader's language. Default: "Document". */
  label?: string
  /** How `text` is drawn. Default `markdown` (through the safe Markdown: no raw HTML, links and images by the page's policy). */
  format?: 'markdown' | 'text'
  /** What the panel draws when nothing reads the thing itself. */
  text?: string
  /** `text` is only the start. */
  partial?: boolean
  /** A local file, as the tool call named it. With `onReadArtifact` the panel asks for the file as it is now. */
  path?: string
  /** Draw the panel's body yourself; `text`, `format` and `onReadArtifact` are then not used. */
  render?: () => ReactNode
}

/** What a read of an artifact gave: its text now, and whether that is only the start. */
export interface ArtifactText {
  text: string
  partial?: boolean
}

export type AttachmentState = 'uploading' | 'ready' | 'failed'

/** A file in the composer, before it is sent. */
export interface AttachmentChipView {
  key: string
  name: string
  size: number
  /** Bytes uploaded so far. */
  sent: number
  state: AttachmentState
  preview?: string
  error?: string
}

// ── permissions ─────────────────────────────────────────────────────────────────────────────

export interface PermissionOptionView {
  id: string
  label: string
  /** allow_once | allow_always | reject_once | reject_always — decides the button style. */
  kind?: string
}

export interface QuestionView {
  question: string
  header?: string
  multiSelect?: boolean
  options?: Array<{ label: string; description?: string }>
}

/** What the agent wants to change, when the request carries it. */
export type PermissionChange =
  | {
      kind: 'diff'
      path?: string
      oldText?: string
      newText?: string
      /** `newText` becomes the whole file; the current content is not known here. */
      wholeFile?: boolean
      /** A text was cut by the app; only its start is here. */
      truncated?: boolean
    }
  | {
      kind: 'unified'
      path?: string
      diff: string
      /** The diff was cut by the app; only its start is here. */
      truncated?: boolean
    }

export interface PermissionRequestView {
  /** `String(requestId)` / `permissionId` — what an answer is addressed by. */
  id: string
  toolName?: string
  /** `toolCall.title` or the relay `summary`. */
  title?: string
  /** Free text the request carries instead of arguments (relay `summary`, ACP text content). */
  text?: string
  change?: PermissionChange
  /** The app knows the call changes a file but left the content out: why. */
  changeOmitted?: 'binary' | 'too_large'
  /** Raw tool arguments (desktop path). Summarised when there is no `change`. */
  input?: Record<string, unknown>
  /** Paths the call touches (ACP `locations`). */
  paths?: string[]
  options: PermissionOptionView[]
  /** Present = an AskUserQuestion prompt rather than an approval. */
  questions?: QuestionView[]
  /** Answerable only on the target computer — drawn without buttons. */
  native?: boolean
  expiresAtMs?: number
  /** 'sent' = answered, waiting for the decision; 'pending' = queued, can be answered again. */
  sendState?: 'sent' | 'pending' | ''
}

// ── target, toasts ──────────────────────────────────────────────────────────────────────────

export type TargetStatus = 'direct' | 'remote' | 'connecting' | 'disconnected' | 'needsReauth'

export interface TargetMetricsView {
  firstEventP95Ms: number | null
  pollsPerMinute: number
  pending: number
}

export type ToastSource = 'session' | 'job' | 'notice'

export interface ToastView {
  id: string
  source: ToastSource
  title: string
  body?: string
  failed?: boolean
  /** The toast asks for a decision (a permission prompt). */
  asks?: boolean
  /** Has an action: clicking "open" calls `onOpen(id)`. */
  hasAction?: boolean
}

// ── settings (account model, design §6.5) ───────────────────────────────────────────────────

export type BillingKind = 'subscription' | 'metered' | 'local'
/** `always`; `per-model` (the app checks each model); `opt-in` (only once switched on); `none`. */
export type AccountToolSupport = 'always' | 'per-model' | 'opt-in' | 'none'
export type RunnerKind = 'cli' | 'http'

export interface AccountView {
  /** The runner id the account is stored as (`runners.json`). */
  id: string
  /** Provider type: claude, codex, gemini, ollama, anthropic, openai-compat … */
  provider: string
  kind: RunnerKind
  /** 이름표 — what the user calls this account. */
  label: string
  /** Who pays, as the app derives it. Absent from an app before P4. */
  billing?: BillingKind
  /** CLI command name, or the HTTP base URL. Never a credential. */
  endpoint?: string
  models: string[]
  /** The name shown for a model whose stored name is a made-up alias (the built-in model's), by model. */
  modelLabels?: Record<string, string>
  hasCredential?: boolean
  envCount?: number
  protocol?: SessionProtocol | null
  defaultEffort?: string
  defaultMode?: string
  defaultModel?: string
  test?: { state: 'testing' } | { state: 'done'; ok: boolean; detail: string }
  /** The app keeps this account's own config directory (P4 plan §5.2). */
  managed?: boolean
  /** The app keeps this account whole: the list offers no edit, rename, models, key, prices, tools or remove. */
  fixed?: boolean
  /** Signed in to the provider; absent = not known (shown only when set). */
  signedIn?: boolean
  /** The provider said a limit was reached, until a turn succeeds again (P4 plan §5.6). */
  limited?: boolean
  /** Provider-reported subscription limits. Times are milliseconds since the epoch. */
  quota?: { updatedAt?: number; windows: Array<{ label: string; usedPercent?: number; remainingPercent?: number; resetsAt?: number }> }
  /** Whether its conversations get the app's tools. */
  tools?: AccountToolSupport
  /** A CLI without a resident session: `unrestricted` runs without asking, so each conversation needs this computer's confirmation. */
  oneshot?: 'restricted' | 'unrestricted'
  /** Its prompt can only be a command-line argument, which other users of that computer can read (S-36). */
  promptInArgv?: boolean
  /** Usable for `agent.ask`. */
  ask?: boolean
  /** Usage over the range the host shows (`accounts_usage`, P4 plan §5.6). Absent = not counted. */
  usage?: AccountUsageView
  /** Prices the user entered, per model, for working out cost (P4 plan §5.1 `account.prices`). */
  prices?: Record<string, { inPerMTok: number; outPerMTok: number }>
}

export interface AccountUsageView {
  inputTokens: number
  outputTokens: number
  /** The runner's own cost figure, else tokens × prices; absent when neither exists. Millionths of the currency unit. */
  costMicros?: number
  /** What the numbers cover, already worded by the host ("최근 30일"). */
  range?: string
}

export interface DetectedRunnerView {
  key: string
  kind: RunnerKind
  provider: string
  name: string
  version?: string
  baseUrl?: string
  models?: string[]
  /** Found, but it answers only that it wants a key: `onAdopt` adds it with one. */
  needsKey?: boolean
  /** Already registered as an account. */
  registered?: boolean
}

export type AgentRole = 'chat' | 'work' | 'screen'

export interface RoleDefault {
  accountId?: string
  model?: string
}

export interface SessionDefaultsView {
  idleTimeoutMin: number
  connectMcp: boolean
  /** Whether the target holds an MCP credential; null = still checking. */
  mcpConfigured?: boolean | null
  /** Folder name of the default working folder, if one is set. Paths stay on the target computer. */
  defaultFolderLabel?: string
}

export interface WorkspaceFolderView {
  /** `workspaceId` (`wks_…`) — the handle the target addresses the folder by. */
  id: string
  /** v2 `workspace.register-root{ key }`. */
  key: string
  /** Folder name; the full path stays in the app (design §5). */
  label?: string
  hasRoot: boolean
  defaultAccountId?: string
  defaultModel?: string
  defaultEffort?: string
  extraPrompt?: string
}

