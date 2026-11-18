// The only screen/app boundary. AgentSide is imported, never duplicated or widened here.
import type {
  AccountView,
  AgentRole,
  DetectedRunnerView,
  RoleDefault,
  SessionDefaultsView,
  WorkspaceFolderView,
} from '@ari/agent-ui'
import type { AgentSide } from '../../../../web/src/agent/agent'
import type { ConfirmView, DeploymentView, SettingsView, UpdateStatusView, LogLine } from '../../../src/api'
import type { StandaloneView } from '../../../src/standaloneApi'
export type { AgentSide, ConfirmView, DeploymentView, SettingsView, UpdateStatusView, LogLine, StandaloneView }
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
  managed?: boolean
  signedIn?: boolean
  limited?: boolean
  tools?: 'always' | 'per-model' | 'opt-in' | 'none'
  ask?: boolean
}
export interface AddAccount {
  provider: 'claude' | 'codex' | 'gemini' | 'anthropic' | 'openai-compat' | 'ollama' | 'lmstudio'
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
export type FolderPatch = Partial<
  Pick<WorkspaceFolderView, 'defaultAccountId' | 'defaultModel' | 'defaultEffort' | 'extraPrompt'>
>
export interface AppApi {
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
  accountUsage(range: { from: number; to: number }): Promise<Usage[]>
  adoptRunner(key: string): Promise<void>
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
  onCloseRequested(handler: () => void): Promise<Dispose>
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
}
