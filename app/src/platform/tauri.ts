// Real IPC adapter. Every method is tagged below; no fallback to the fake in a production build.
// P4 lists account command names, not their DTOs/event name. Those provisional shapes must be
// reconciled with the landed Rust before activation. Reset is a P6 proposal, not a P3 command.
import { invoke } from '@tauri-apps/api/core'
import type { AppApi, AgentSide, SignInEvent } from './api'
import { BUNDLED_ORIGIN } from './api'

export const ARRIVES_LATER = {
  accounts_add: 'P4 §5.3; input DTO provisional',
  accounts_sign_in: 'P4 §5.3; id argument provisional',
  accounts_cancel_sign_in: 'P4 §5.3; id argument provisional',
  accounts_status: 'P4 §5.3; id argument and projection provisional',
  accounts_remove: 'P4 §5.3; id argument provisional',
  accounts_set_tools: 'P4 §11; id/tools arguments provisional',
  accounts_set_prices: 'P4 §11; id/prices arguments provisional',
  accounts_usage: 'P4 §5.6; range/result DTO provisional',
  settings_reset_storage: 'P6 proposal for P3 Q4; must work when storage cannot open; native confirmation required',
} as const
// A registered plugin command, verified separately against the opener capability in the test.
export const PLUGIN_COMMANDS = ['plugin:opener|open_url'] as const
export const ACCOUNT_SIGN_IN_EVENT = 'accounts-sign-in' // P4 event spelling is provisional.

// These operations use encrypted protocol v2 through agent-client's future stores, NOT new Tauri
// commands. The binding is supplied once at integration, alongside the SAME AgentSide web uses.
export type AgentSettingsPort = Pick<
  AppApi,
  | 'getAgentSettings'
  | 'detectRunners'
  | 'testAccount'
  | 'setRole'
  | 'setSession'
  | 'registerFolder'
  | 'updateFolder'
  | 'removeFolder'
  | 'adoptRunner'
  | 'pickDefaultFolder'
  | 'clearDefaultFolder'
>
export type Invoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>
export interface NativeEvents {
  signIn(handler: (event: SignInEvent) => void): Promise<() => void>
}
// No page listens for the window's close request. Any JS listener on it makes Tauri prevent the
// native close and leaves closing to the page, which needs core:window:allow-destroy; the confirm
// window does not hold it, so it could never close. Rust's deny_if_current answers a close.

const nativeEvents: NativeEvents = {
  // Arrives in P4: window-targeted, text-only login progress. Never listen application-wide.
  signIn: async () => { throw new Error('Sign-in is not available in this build.') },
}

export function createTauriApi(
  agent: AgentSide,
  protocol: AgentSettingsPort,
  ipc: Invoke = invoke,
  events: NativeEvents = nativeEvents,
): AppApi {
  return {
    storageResetAvailable: false,
    origin: BUNDLED_ORIGIN,
    agent,
    boot: () => ipc('ui_booted'), // Exists today.
    listServers: () => ipc('list_servers'), // Exists today.
    probeServer: (url) => ipc('probe_server', { url }), // Changes in P3: v2 branded manifest.
    openServer: async (url, tabbed) => {
      await ipc('open_server_window', { url, tabbed })
    }, // Exists today; keep home open.
    removeServer: (url) => ipc('remove_server', { url }), // Exists today.
    pickerError: () => ipc('content_filter_error'), // Exists today.
    openStandalone: () => ipc('open_standalone_page'), // Exists today.
    getCapabilities: () => ipc('settings_capabilities'), // Changes in P3/P4: v2 features; tools/accounts added.
    getMetrics: () => ipc('settings_metrics'), // Changes in P3: removed outbox/upload fields become absent.
    getSettings: () => ipc('settings_get'), // Changes in P3: origin storage; deploymentId DTO retained.
    setDeviceName: (name) => ipc('settings_set_device_name', { name }), // Exists today.
    setAutostart: (enabled) => ipc('settings_set_autostart', { enabled }), // Exists today.
    setKeepLogins: (enabled) => ipc('settings_set_keep_window_logins', { enabled }), // Exists today.
    setStartInTray: (enabled) => ipc('settings_set_start_in_tray', { enabled }), // Exists today.
    setUpdateAddress: (address) => ipc('settings_set_update_address', { address }), // Exists today.
    pauseOrigin: (deploymentId, paused) => ipc('deployments_pause', { deploymentId, paused }), // Changes in P3: origin-backed, wire name retained.
    removeOrigin: (deploymentId) => ipc('deployments_remove', { deploymentId }), // Changes in P3: origin-backed, wire name retained.
    setOriginLabel: (deploymentId, label) => ipc('deployments_set_label', { deploymentId, label }), // Changes in P3: origin-backed.
    getUpdates: () => ipc('settings_update_status'), // Exists today.
    checkUpdates: () => ipc('settings_check_updates'), // Exists today.
    installAppUpdate: () => ipc('settings_install_app_update'), // Exists today.
    restartUi: () => ipc('settings_restart_for_ui_update'), // Exists today.
    resetStorage: () => unavailableCommand('settings_reset_storage'), // Arrives later: P6 proposal for P3 Q4, NOT yet specified by Rust.
    addAccount: (_input) => unavailableCommand('accounts_add'), // Arrives in P4; billing derived by Rust.
    signIn: (_id) => unavailableCommand('accounts_sign_in'), // Arrives in P4.
    cancelSignIn: (_id) => unavailableCommand('accounts_cancel_sign_in'), // Arrives in P4.
    onSignIn: events.signIn, // Arrives in P4: provisional event above.
    accountStatus: (_id) => unavailableCommand('accounts_status'), // Arrives in P4.
    removeAccount: (_id) => unavailableCommand('accounts_remove'), // Arrives in P4; never runners.remove for managed accounts.
    setAccountTools: (_id, _tools) => unavailableCommand('accounts_set_tools'), // Arrives in P4.
    setAccountPrices: (_id, _prices) => unavailableCommand('accounts_set_prices'), // Arrives in P4.
    accountUsage: (_range) => unavailableCommand('accounts_usage'), // Arrives in P4.
    getAgentSettings: protocol.getAgentSettings, // Changes in P3/P4: runner projection, roles, workspace keys.
    adoptRunner: protocol.adoptRunner, // Exists today: runners.add for an unmanaged detected runner.
    pickDefaultFolder: protocol.pickDefaultFolder, // Exists today: settings.pick-default-cwd; native folder dialog.
    clearDefaultFolder: protocol.clearDefaultFolder, // Exists today: settings.put defaultCwd null.
    detectRunners: protocol.detectRunners, // Exists today over runners.probe; P5 store binding pending.
    testAccount: protocol.testAccount, // Changes in P4: provider-aware authentication/probe.
    setRole: protocol.setRole, // Arrives in P4: settings.put roles.
    setSession: protocol.setSession, // Exists today over settings.put.
    registerFolder: protocol.registerFolder, // Changes in P3: workspace.register-root{key}; native picker.
    updateFolder: protocol.updateFolder, // Changes in P3: workspace.set-defaults, scoped by origin.
    removeFolder: protocol.removeFolder, // Changes in P3: workspace.remove, scoped by origin.
    logsRecent: () => ipc('logs_recent', { limit: 1000 }), // Exists today.
    logsClear: () => ipc('logs_clear'), // Exists today.
    copyText: (text) => navigator.clipboard.writeText(text), // Exists today: webview clipboard, explicit user action.
    confirmPending: () => ipc('confirm_pending'), // Exists today; deploymentId retained by P3.
    confirmAnswer: (id, approved) => ipc('confirm_answer', { id, approved }), // Exists today; exact displayed id only.
    standaloneStatus: () => ipc('standalone_status'), // Exists today after P7b; no setup/runtime fields.
    standaloneInstallLatest: () => ipc('standalone_install_latest'), // Exists today.
    standaloneInstallLocal: (archivePath) => ipc('standalone_install', { archivePath, manifestPath: null }), // Exists today; debug only.
    standaloneCheckUpdate: () => ipc('standalone_check_update', { force: true }), // Exists today.
    standaloneCancelInstall: () => ipc('standalone_cancel_install'), // Exists today.
    standaloneStart: () => ipc('standalone_start'), // Exists today; no first-run arguments.
    standaloneStop: () => ipc('standalone_stop'), // Exists today.
    standaloneOpen: () => ipc('standalone_open_server'), // Exists today.
    standaloneReveal: () => ipc('standalone_reveal_data'), // Exists today.
    standaloneDeleteData: () => ipc('standalone_delete_data'), // Exists today.
    standaloneDeletePackage: () => ipc('standalone_delete_package'), // Exists today.
    openLink: async (url) => {
      // Exists today: opener plugin; requires http(s)-scoped capability on agent page.
      const parsed = new URL(url)
      if (!['http:', 'https:'].includes(parsed.protocol) || parsed.username || parsed.password)
        throw new Error('invalid_link')
      await ipc('plugin:opener|open_url', { url: parsed.href, with: null })
    },
  }
}

// Account/settings seam pending the P4 account DTOs. P5 now supplies the conversation stores.
// Never send plaintext command bodies through
// agent_loopback_frame or invent settings_* commands for protocol operations.
export const pendingAgentSettings: AgentSettingsPort = {
  adoptRunner: unavailable,
  pickDefaultFolder: unavailable,
  clearDefaultFolder: unavailable,
  getAgentSettings: unavailable,
  detectRunners: unavailable,
  testAccount: unavailable,
  setRole: unavailable,
  setSession: unavailable,
  registerFolder: unavailable,
  updateFolder: unavailable,
  removeFolder: unavailable,
}
async function unavailable(): Promise<never> {
  throw new Error('Account and folder settings are not available in this build.')
}

async function unavailableCommand(_command: keyof typeof ARRIVES_LATER): Promise<never> {
  throw new Error('This feature is not available in this build.')
}
