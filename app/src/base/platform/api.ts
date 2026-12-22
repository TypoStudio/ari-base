// The only screen/app boundary. AgentSide is imported, never duplicated or widened here.
import type {
  AccountView,
  AgentRole,
  DetectedRunnerView,
  RoleDefault,
  SessionDefaultsView,
  WorkspaceFolderView,
} from '@ari/agent-ui'
import type { AgentSide, MiniChatTopic } from '@ari/agent-ui'
import type { ConfirmView, DeploymentView, SettingsView, UpdateStatusView, LogLine } from './dto'
import type { LocalModelAdded, LocalModelFound, LocalModelHub, LocalModelStatus, StandaloneView } from './dto'
export type { AgentSide, ConfirmView, DeploymentView, SettingsView, UpdateStatusView, LogLine, StandaloneView, LocalModelStatus, LocalModelAdded, LocalModelFound, LocalModelHub, WorkspaceFolderView }
export const BUNDLED_ORIGIN = 'app://bundled' as const
export type Dispose = () => void
export interface SubjectChat {
  chatId?: string | null
  title: string
  workspaceKey: string
  instructions: string
}
export interface ServerEntry {
  url: string
  lastUsedAt: number
  confirmed: boolean
  label?: string
  standalone?: boolean
}
export interface Account extends AccountView {
  tools?: 'always' | 'per-model' | 'opt-in' | 'none'
  ask?: boolean
}
export interface AddAccount {
  provider:
    | 'claude'
    | 'codex'
    | 'gemini'
    | 'anthropic'
    | 'openai-compat'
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
  name: string
  endpoint?: string
  credential?: string
  // Billing is derived by Rust, never accepted from the page.
}
export interface AgentSettingsView {
  accounts: Account[]
  defaultAccountId?: string
  detected: DetectedRunnerView[]
  roles: Partial<Record<AgentRole, RoleDefault>>
  session: SessionDefaultsView
  folders: WorkspaceFolderView[]
}
export interface SignInEvent {
  accountId: string
  state: 'running' | 'done' | 'failed'
  text: string
}
export interface Usage {
  accountId: string
  model: string
  day: string
  input: number
  output: number
  costUsd?: number
}
/** The windows a page may open (`open_app_window`): the base's, or an app screen's by its page name. */
export type AppWindow = 'agent' | 'settings' | 'guide' | (string & {})
/** Something on this computer the guide window can put to use with one press (`agent_setup`). */
export interface SetupOffer {
  /** Handed back to `useFound`. */
  key: string
  /** An agent program, or a local model server. */
  kind: 'cli' | 'server'
  name: string
  version?: string
  /** A server's model count. */
  models: number
  /** A server's model names (the first few that may be shown). */
  modelNames: string[]
  /** A server that answers only with a key: added in Settings, with one. */
  needsKey: boolean
  usedBefore: boolean
}
/** What the guide window shows (`setup_status`, the guide window's alone). */
export interface SetupStatusView {
  /** Some runner can hold a conversation now. */
  usable: boolean
  offers: SetupOffer[]
  /** Claude Code is on this computer (then it is among `offers`). */
  claudeCodeFound: boolean
  /** Claude Code as the window's install and sign-in show it (`shell::claude_code_setup`). */
  claudeCode: ClaudeCodeView
}
/**
 * Claude Code as the guide window shows it: found here or not, whether the window may install it and
 * open its sign-in (macOS and Windows), and the documented command to install it by hand.
 */
export interface ClaudeCodeView {
  found: boolean
  installable: boolean
  command: string
}
/** An agent on this computer the app can put its tools into (`external_agents_*`, the settings window's). */
export type ExternalAgentKey = 'claude-code' | 'codex' | 'gemini' | 'claude-desktop'
/** What that agent's own settings say about this app. */
export type ExternalAgentStatus = 'not_installed' | 'not_registered' | 'registered' | 'registered_elsewhere'
export interface ExternalAgentView {
  agent: ExternalAgentKey
  /** The vendor's product name. */
  name: string
  status: ExternalAgentStatus
}
/** The settings window's card for agents on this computer. No path. */
export interface ExternalAgentsView {
  /** Agents on this computer may use the app's tools (off by default). */
  enabled: boolean
  /** Every agent the app knows, in order, installed or not. */
  agents: ExternalAgentView[]
}
export interface OpenWindowOptions {
  /** Settings only: the section to show. */
  section?: 'accounts'
  /** Agent only: the conversation to select once the list has it. */
  conversationId?: string
}
export type FolderPatch = Partial<
  Pick<WorkspaceFolderView, 'defaultAccountId' | 'defaultModel' | 'defaultEffort' | 'extraPrompt'>
>
export interface AppApi {
  readonly storageResetAvailable: boolean
  readonly origin: typeof BUNDLED_ORIGIN
  readonly agent: AgentSide
  boot(): Promise<void>
  listServers(): Promise<ServerEntry[]>
  probeServer(url: string): Promise<string>
  openServer(url: string, tabbed: boolean): Promise<void>
  removeServer(url: string): Promise<ServerEntry[]>
  pickerError(): Promise<string | null>
  openStandalone(): Promise<void>
  getCapabilities(): Promise<{ protocolVersions: number[]; features: Record<string, string> }>
  getMetrics(): Promise<{
    takenAtMs: number
    deployments: Array<{ deploymentId: string } & Record<string, string | number | null>>
  }>
  getSettings(): Promise<SettingsView>
  setDeviceName(name: string): Promise<string>
  setAutostart(enabled: boolean): Promise<boolean>
  setKeepLogins(enabled: boolean): Promise<boolean>
  setStartInTray(enabled: boolean): Promise<boolean>
  setUpdateAddress(address: string): Promise<string>
  pauseOrigin(origin: string, paused: boolean): Promise<DeploymentView>
  removeOrigin(origin: string): Promise<void>
  /** Removes every conversation of the origin (and what belongs to them); answers how many. */
  clearOriginHistory(origin: string): Promise<number>
  setOriginLabel(origin: string, label: string): Promise<DeploymentView>
  getUpdates(): Promise<UpdateStatusView>
  checkUpdates(): Promise<void>
  installAppUpdate(): Promise<void>
  restartUi(): Promise<void>
  resetStorage(): Promise<void>
  getAgentSettings(): Promise<AgentSettingsView>
  addAccount(input: AddAccount): Promise<Account>
  signIn(id: string): Promise<void>
  cancelSignIn(id: string): Promise<void>
  onSignIn(handler: (event: SignInEvent) => void): Promise<Dispose>
  accountStatus(id: string): Promise<Account>
  removeAccount(id: string): Promise<void>
  setAccountTools(id: string, tools: 'on' | 'off'): Promise<void>
  setAccountPrices(id: string, prices: Record<string, { inPerMTok: number; outPerMTok: number }>): Promise<void>
  /** The models an account could be asked for (its server's list, its CLI's answer, known aliases). */
  accountModels(id: string): Promise<string[]>
  /** The models an account offers to conversations: the whole list, in this order. */
  setAccountModels(id: string, models: string[]): Promise<void>
  /** Where a new conversation on a CLI account starts when nothing is picked; '' leaves it to the CLI. */
  setAccountDefaults(id: string, defaults: { effort?: string; mode?: string; model?: string }): Promise<void>
  /** The CLI agent's environment variables, shown in the local settings window. */
  accountEnv(id: string): Promise<{ name: string; value: string }[]>
  /** Replaces a CLI agent's environment. An entry without a value keeps the stored one. */
  setAccountEnv(id: string, env: { name: string; value?: string }[]): Promise<void>
  setAccountName(id: string, name: string): Promise<void>
  setAccountCredential(id: string, credential: string): Promise<void>
  accountUsage(range: { from: number; to: number }): Promise<Usage[]>
  /** Registers a runner found on this computer; answers the new account's id. */
  adoptRunner(key: string, name?: string): Promise<string>
  pickDefaultFolder(): Promise<void>
  clearDefaultFolder(): Promise<void>
  detectRunners(): Promise<DetectedRunnerView[]>
  testAccount(id: string): Promise<NonNullable<Account['test']>>
  setRole(role: AgentRole, value: RoleDefault): Promise<void>
  setDefaultAccount(id: string): Promise<void>
  setSession(patch: Partial<Pick<SessionDefaultsView, 'idleTimeoutMin' | 'connectMcp'>>): Promise<void>
  registerFolder(key: string): Promise<WorkspaceFolderView | null>
  updateFolder(id: string, patch: FolderPatch): Promise<void>
  removeFolder(id: string): Promise<void>
  logsRecent(): Promise<LogLine[]>
  logsClear(): Promise<void>
  copyText(text: string): Promise<void>
  confirmPending(): Promise<ConfirmView | null>
  confirmAnswer(id: number, approved: boolean): Promise<void>
  standaloneStatus(): Promise<StandaloneView>
  standaloneInstallLatest(): Promise<StandaloneView>
  standaloneInstallLocal(archivePath: string): Promise<StandaloneView>
  standaloneCheckUpdate(): Promise<StandaloneView>
  standaloneCancelInstall(): Promise<void>
  standaloneStart(): Promise<StandaloneView>
  standaloneStop(): Promise<StandaloneView>
  standaloneOpen(): Promise<void>
  standaloneReveal(): Promise<void>
  standaloneDeleteData(): Promise<StandaloneView>
  standaloneDeletePackage(): Promise<StandaloneView>
  /**
   * The built-in model's (the settings window; the guide window also has status, download, cancel
   * and use): each answers the status after it.
   */
  localModelStatus(): Promise<LocalModelStatus>
  localModelDownload(id: string): Promise<LocalModelStatus>
  /** Pauses the download: what came is kept (`paused`), and downloading the same id again goes on from it. */
  localModelCancel(): Promise<LocalModelStatus>
  /** Deletes what a paused download kept; refused (`BUSY`) while a download runs. */
  localModelDiscard(): Promise<LocalModelStatus>
  /** Takes added model `id` off the list: a downloaded file is deleted unless another Ari app uses it, a found one only forgotten. */
  localModelRemove(id: string): Promise<LocalModelStatus>
  /** Stops added model `id`'s server — every one with no id — and clears a failure. */
  localModelStop(id?: string): Promise<LocalModelStatus>
  /** Model files other tools keep here; `rescan: false` returns the last list and never scans. */
  localModelFound(rescan: boolean): Promise<LocalModelFound>
  /** Opens the native file dialog; the list is unchanged when it is cancelled. */
  localModelPickFile(): Promise<LocalModelFound>
  /** Adds a found model as the default without starting it (the status returned shows it; poll only while its engine downloads); for a model added already, makes it the default. A conversation starts a server. */
  localModelUse(id: string): Promise<LocalModelStatus>
  /**
   * Hugging Face's popular models, or with `query` the ones whose name matches it (words of
   * `[A-Za-z0-9._-]`, or an `owner/name` repo id); a query searches every author on Hugging Face;
   * `refresh: false` returns the cache and never uses the network.
   */
  localModelHub(refresh: boolean, query?: string): Promise<LocalModelHub>
  /** Downloads a LoRA adapter (a `kind: 'lora'` hub entry `lora`) in the background and adds it to the added model `model`; poll the status like a model download. */
  localModelLoraDownload(model: string, lora: string): Promise<LocalModelStatus>
  /** Opens the native file dialog for a LoRA GGUF and adds it to `model`; unchanged when cancelled. */
  localModelLoraPick(model: string): Promise<LocalModelStatus>
  /** Takes the adapter `lora` (its id) off `model`: a downloaded file is deleted unless another model or app uses it; a picked file is only forgotten. */
  localModelLoraRemove(model: string, lora: string): Promise<LocalModelStatus>
  openLink(url: string): Promise<void>
  openWindow(window: AppWindow, options?: OpenWindowOptions): Promise<void>
  /**
   * Opens the chat window — the small chat, in a window of its own — on the conversation `chat.id`,
   * or turns the open one to it. The base's: any screen with a subject of its own calls it.
   * `retarget`: the subject's conversation moved (its id or work folder changed). No window is
   * opened, shown or focused; an open chat window takes the call only while it shows the same
   * subject (`context` kind and id), and keeps the quote it shows.
   */
  openChat(chat: MiniChatTopic, retarget?: boolean): Promise<void>
  subjectChat(subject: { kind: string; id: string }, update?: { expectedChatId?: string; chatId: string; workspaceKey: string }): Promise<SubjectChat>
  /**
   * A document a conversation's agent wrote, as it is on this computer now — what the panel beside
   * a conversation shows (`AgentChatWindow`'s `onReadArtifact`). `path` as the tool call named it,
   * relative to the conversation's folder or absolute inside it. Markdown and text files only, in
   * that folder only; `partial` when the file is longer than the app gives (1 MiB). Refused with a
   * code: `document_not_found`, `document_outside_folder`, `not_a_document`, `document_not_text`,
   * `document_no_folder`, `document_no_conversation`.
   */
  readConversationDocument(conversationId: string, path: string): Promise<{ text: string; partial: boolean }>
  /**
   * The chat window's page: its message box takes `extra` CSS px more than at rest (0 to 44, two
   * lines), and the window is to be that much taller than the page has made it so far. The app
   * bounds it to the screen and the window's minimum height.
   */
  growChatWindow(extra: number): Promise<void>
  closeRunnerGuide(): Promise<void>
  /** The guide window: whether some runner is usable, what was found here, and Claude Code. */
  setupStatus(): Promise<SetupStatusView>
  /** The guide window: registers what was found under `key`, picks its model and makes it the default. */
  useFound(key: string): Promise<void>
  /** The guide window: makes the built-in model's runner the default; rejects `NOT_FOUND` when none is selected. */
  useBuiltInModel(): Promise<void>
  /** The guide window: a vendor's install page, in the browser (Rust holds the address). */
  openInstallPage(page: 'claude-code'): Promise<void>
  /**
   * The runner guide's: runs Claude Code's own installer (fixed in Rust) and answers what the guide
   * shows of it after. Rejects with a code: `busy`, `unsupported`, `failed`, `timed_out`.
   */
  installClaudeCode(): Promise<ClaudeCodeView>
  /** The runner guide's: opens a terminal window with Claude Code's own sign-in. Rejects `not_found`… */
  signInClaudeCode(): Promise<void>
  /** The settings window's: the setting for agents on this computer, and each agent's status. */
  externalAgentsStatus(): Promise<ExternalAgentsView>
  /** Turns it on or off; registrations stay as they are. */
  externalAgentsSetEnabled(on: boolean): Promise<ExternalAgentsView>
  /** Puts this app into the agent's settings (or updates an entry pointing elsewhere). Only while on. */
  externalAgentsRegister(agent: ExternalAgentKey): Promise<ExternalAgentsView>
  /** Takes this app out of the agent's settings. */
  externalAgentsUnregister(agent: ExternalAgentKey): Promise<ExternalAgentsView>
}
