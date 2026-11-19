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
import type { StandaloneView } from './dto'
export type { AgentSide, ConfirmView, DeploymentView, SettingsView, UpdateStatusView, LogLine, StandaloneView, WorkspaceFolderView }
export const BUNDLED_ORIGIN = 'app://bundled' as const
export type Dispose = () => void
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
/** One note of the notes sample (`src-tauri/src/notes`). The body is Markdown, as written. Times are ms since the epoch. */
export interface Note {
  id: string
  title: string
  body: string
  pinned: boolean
  /**
   * The id of the note's conversation with the agent, once the small chat was opened for it
   * (`setNoteChat`): the note keeps it, so its editing goes on in one conversation.
   */
  chatId?: string
  createdAt: number
  updatedAt: number
}
/** A row of the notes list: the note without its body, and the body's start as plain text. */
export interface NoteSummary {
  id: string
  title: string
  excerpt: string
  pinned: boolean
  createdAt: number
  updatedAt: number
}
export interface NotePatch {
  title?: string
  body?: string
  pinned?: boolean
}
/** The app's own windows a page may open (`open_app_window`). */
export type AppWindow = 'notes' | 'agent' | 'settings' | 'guide'
/** Whether some runner can hold a conversation (`runner_guide_status`, the guide window's alone). */
export interface RunnerStatusView {
  usable: boolean
  /** What probing found, when all it found is a server that wants a key. */
  needsKey: string | null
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
  setAccountDefaults(id: string, defaults: { effort: string; mode: string }): Promise<void>
  /** The names of a CLI agent's environment variables. Their values are never read back. */
  accountEnv(id: string): Promise<string[]>
  /** Replaces a CLI agent's environment. An entry without a value keeps the stored one. */
  setAccountEnv(id: string, env: { name: string; value?: string }[]): Promise<void>
  accountUsage(range: { from: number; to: number }): Promise<Usage[]>
  /** Registers a runner found on this computer; answers the new account's id. */
  adoptRunner(key: string): Promise<string>
  pickDefaultFolder(): Promise<void>
  clearDefaultFolder(): Promise<void>
  detectRunners(): Promise<DetectedRunnerView[]>
  testAccount(id: string): Promise<NonNullable<Account['test']>>
  setRole(role: AgentRole, value: RoleDefault): Promise<void>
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
  openLink(url: string): Promise<void>
  openWindow(window: AppWindow, options?: OpenWindowOptions): Promise<void>
  /** Pinned first, then the last edited; those matching every word of `query` in title or body. */
  listNotes(query?: string): Promise<NoteSummary[]>
  getNote(id: string): Promise<Note>
  addNote(input: { title: string; body?: string }): Promise<Note>
  updateNote(id: string, patch: NotePatch): Promise<Note>
  deleteNote(id: string): Promise<boolean>
  /**
   * Keeps the id of the note's conversation with the note. Not an edit: `updatedAt` stays. The first
   * id stays, unless `replace`: the screen starts the note's conversation over.
   */
  setNoteChat(id: string, chatId: string, replace?: boolean): Promise<Note>
  /**
   * Opens the chat window — the small chat, in a window of its own — on the conversation `chat.id`,
   * or turns the open one to it. The base's: any screen with a subject of its own calls it.
   * `retarget`: the subject's conversation moved (its id or work folder changed). No window is
   * opened, shown or focused; an open chat window takes the call only while it shows the same
   * subject (`context` kind and id), and keeps the quote it shows.
   */
  openChat(chat: MiniChatTopic, retarget?: boolean): Promise<void>
  /**
   * The chat window's page: its message box takes `extra` CSS px more than at rest (0 to 44, two
   * lines), and the window is to be that much taller than the page has made it so far. The app
   * bounds it to the screen and the window's minimum height.
   */
  growChatWindow(extra: number): Promise<void>
  runnerStatus(): Promise<RunnerStatusView>
  closeRunnerGuide(): Promise<void>
}
