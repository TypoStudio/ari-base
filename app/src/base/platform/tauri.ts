// Real IPC adapter. Every method is tagged below; no fallback to the fake in a production build.
// Account DTOs match the native settings commands. Storage reset remains unavailable.
import { invoke } from '@tauri-apps/api/core'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { accountView } from './accounts'
import type { AppApi, AgentSide, SignInEvent } from './api'
import { BUNDLED_ORIGIN } from './api'

export const ARRIVES_LATER = {
  settings_reset_storage: 'P6 proposal for P3 Q4; must work when storage cannot open; native confirmation required',
} as const
// A registered plugin command, verified separately against the opener capability in the test.
export const PLUGIN_COMMANDS = ['plugin:opener|open_url'] as const
export const ACCOUNT_SIGN_IN_EVENT = 'accounts-sign-in'

// These operations use encrypted protocol v2 through agent-client's target store, NOT new Tauri
// commands. The settings window binds them with `createAgentSettings` (agentSettings.ts).
export type AgentSettingsPort = Pick<
  AppApi,
  | 'getAgentSettings'
  | 'detectRunners'
  | 'testAccount'
  | 'setRole'
  | 'setDefaultAccount'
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
  // Listen only on this window; the native command emits text to its calling window.
  signIn: async (handler) => getCurrentWindow().listen<SignInEvent>(ACCOUNT_SIGN_IN_EVENT, ({ payload }) => handler(payload)),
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
    clearOriginHistory: (deploymentId) => ipc('deployments_clear_history', { deploymentId }),
    setOriginLabel: (deploymentId, label) => ipc('deployments_set_label', { deploymentId, label }), // Changes in P3: origin-backed.
    getUpdates: () => ipc('settings_update_status'), // Exists today.
    checkUpdates: () => ipc('settings_check_updates'), // Exists today.
    installAppUpdate: () => ipc('settings_install_app_update'), // Exists today.
    restartUi: () => ipc('settings_restart_for_ui_update'), // Exists today.
    resetStorage: () => unavailableCommand('settings_reset_storage'), // Arrives later: P6 proposal for P3 Q4, NOT yet specified by Rust.
    addAccount: async (input) => accountView(await ipc('accounts_add', { input })),
    signIn: async (id) => { await ipc('accounts_sign_in', { id }) },
    cancelSignIn: async (id) => { await ipc('accounts_cancel_sign_in', { id }) },
    onSignIn: events.signIn,
    accountStatus: async (id) => accountView(await ipc('accounts_status', { id })),
    removeAccount: (id) => ipc('accounts_remove', { id }),
    setAccountTools: async (id, tools) => { await ipc('accounts_set_tools', { id, tools }) },
    setAccountPrices: async (id, prices) => { await ipc('accounts_set_prices', { id, prices }) },
    accountModels: (id) => ipc('accounts_models', { id }),
    setAccountModels: async (id, models) => { await ipc('accounts_set_models', { id, models }) },
    setAccountDefaults: async (id, { effort, mode, model }) => { await ipc('accounts_set_defaults', { id, effort, mode, model }) },
    accountEnv: (id) => ipc('accounts_env', { id }),
    setAccountEnv: async (id, env) => { await ipc('accounts_set_env', { id, env }) },
    setAccountCredential: async (id, credential) => { await ipc('accounts_set_credential', { id, credential }) },
    setAccountName: async (id, name) => { await ipc('accounts_set_name', { id, name }) },
    // The app's own check, with what the agent's program said — `runners.test` gives a page only a
    // fixed sentence, and this window is on the computer the program runs on.
    testAccount: async (id) => {
      const result: { ok: boolean; detail: string } = await ipc('accounts_test', { id })
      return { state: 'done', ok: result.ok, detail: result.detail }
    },
    accountUsage: (range) => ipc('accounts_usage', { range }),
    // Protocol v2 over the sealed target, bound in the settings window (agentSettings.ts).
    getAgentSettings: protocol.getAgentSettings, // runners.list + settings.get + workspace.list.
    // runners.add for an unmanaged detected runner. A CLI is registered with no models of its own,
    // so it is given the ones it can be asked for (its aliases, its own list) — as an HTTP server
    // added by hand gets its server's. Not having them is no failure of the add.
    adoptRunner: async (key, name) => {
      const id = await protocol.adoptRunner(key, name)
      void (async () => {
        try {
          if (!accountView(await ipc('accounts_status', { id })).models.length) {
            const models: string[] = await ipc('accounts_models', { id })
            if (models.length && !accountView(await ipc('accounts_status', { id })).models.length)
              await ipc('accounts_set_models', { id, models })
          }
        } catch {
          // The model chooser on its row is the way to set them.
        }
      })()
      return id
    },
    pickDefaultFolder: protocol.pickDefaultFolder, // settings.pick-default-cwd; native folder dialog.
    clearDefaultFolder: protocol.clearDefaultFolder, // settings.pick-default-cwd{clear}; settings.put carries no path.
    detectRunners: protocol.detectRunners, // runners.probe.
    setRole: protocol.setRole, // settings.put roles, read-modify-write.
    setDefaultAccount: protocol.setDefaultAccount,
    setSession: protocol.setSession, // settings.put session, read-modify-write.
    registerFolder: protocol.registerFolder, // workspace.register-root{key}; native picker.
    updateFolder: protocol.updateFolder, // workspace.set-defaults, scoped by origin.
    removeFolder: protocol.removeFolder, // workspace.remove, scoped by origin.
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
    localModelStatus: () => ipc('localmodel_status'), // New: the localmodel module's; the settings window's.
    localModelDownload: (id) => ipc('localmodel_download', { id }), // New: a click is the consent to the download.
    localModelCancel: () => ipc('localmodel_cancel'), // New: pauses; what came is kept.
    localModelDiscard: () => ipc('localmodel_discard'), // New: deletes what a paused download kept.
    localModelRemove: (id) => ipc('localmodel_remove', { id }), // New: takes one model off the list; its file goes unless another app uses it.
    localModelStop: (id) => ipc('localmodel_stop', id ? { id } : {}), // New: one model's server, or every one.
    localModelFound: (rescan) => ipc('localmodel_found', { rescan }), // New: only a click scans.
    localModelPickFile: () => ipc('localmodel_pick_file'), // New: the file dialog is the app's; no path comes back.
    localModelUse: (id) => ipc('localmodel_use', { id }), // New.
    localModelHub: (refresh, query) => ipc('localmodel_hub', { refresh, query: query ?? null }), // New: only `refresh` uses the network.
    localModelLoraDownload: (model, lora) => ipc('localmodel_lora_download', { model, lora }), // New: a click is the consent to the download.
    localModelLoraPick: (model) => ipc('localmodel_lora_pick', { model }), // New: the file dialog is the app's; no path comes back.
    localModelLoraRemove: (model, lora) => ipc('localmodel_lora_remove', { model, lora }), // New.
    openLink: async (url) => {
      // Exists today: opener plugin; requires http(s)-scoped capability on agent page.
      const parsed = new URL(url)
      if (!['http:', 'https:'].includes(parsed.protocol) || parsed.username || parsed.password)
        throw new Error('invalid_link')
      await ipc('plugin:opener|open_url', { url: parsed.href, with: null })
    },
    openWindow: async (window, options = {}) => {
      await ipc('open_app_window', {
        window,
        section: options.section ?? null,
        conversationId: options.conversationId ?? null,
      })
    }, // New: app windows (agent, settings, guide, and the app's own); Rust checks the section and the id format.
    openChat: async (chat, retarget = false) => {
      await ipc('open_chat_window', { chat, retarget })
    }, // New: the chat window; Rust checks every field and hands them to that window's page.
    subjectChat: (subject, update) => ipc('subject_chat', { subject, update: update ?? null }),
    readConversationDocument: (conversationId, path) => ipc('conversation_document', { conversationId, path }),
    growChatWindow: (extra) => ipc('chat_window_grow', { extra }), // New: the chat window's own height; Rust bounds it.
    closeRunnerGuide: () => ipc('runner_guide_close'), // New: the runner guide window's; closes that window.
    // The guide window's (`agent_setup`): Rust probes again for `useFound`, never trusting the key's target.
    setupStatus: () => ipc('setup_status'),
    useFound: async (key) => { await ipc('setup_use_found', { key }) },
    useBuiltInModel: async () => { await ipc('setup_use_built_in') },
    openInstallPage: async (page) => { await ipc('setup_open_install_page', { page }) }, // Rust holds the address.
    installClaudeCode: () => ipc('runner_guide_install_claude_code'), // New: the runner guide window's; what runs is fixed in Rust.
    signInClaudeCode: () => ipc('runner_guide_sign_in_claude_code'), // New: the runner guide window's; a terminal with the CLI's own sign-in.
    // The settings window's, last in this object (`acl_tests` reads this slice). Rust finds each
    // agent and its settings; the page names the agent only.
    externalAgentsStatus: () => ipc('external_agents_status'),
    externalAgentsSetEnabled: (on) => ipc('external_agents_set_enabled', { on }),
    externalAgentsRegister: (agent) => ipc('external_agents_register', { agent }),
    externalAgentsUnregister: (agent) => ipc('external_agents_unregister', { agent }),
  }
}

// The windows that show no account settings. Never send plaintext command bodies through
// agent_loopback_frame or invent settings_* commands for protocol operations.
export const pendingAgentSettings: AgentSettingsPort = {
  adoptRunner: unavailable,
  pickDefaultFolder: unavailable,
  clearDefaultFolder: unavailable,
  getAgentSettings: unavailable,
  detectRunners: unavailable,
  testAccount: unavailable,
  setRole: unavailable,
  setDefaultAccount: unavailable,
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
