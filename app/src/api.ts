// The settings window's side of the IPC (RLY-1-6).
//
// One wrapper per `#[tauri::command]` in `src-tauri/src/commands_settings.rs`, and nothing else:
// there is deliberately no generic `invoke(name, args)` here, so a component cannot reach a
// command this file has not named and typed.
//
// Types mirror the Rust structs field for field (`serde(rename_all = "camelCase")` on that side).

import { invoke } from '@tauri-apps/api/core'

/** `IpcError` from the Rust side: a stable `code` and a Korean `message` to show. */
export interface IpcError {
  code: string
  message: string
  /** `ORIGIN_MISMATCH` only — the address the user typed and the one the server declared. */
  typed?: string
  declared?: string
}

export type ConnectionStatus =
  | 'connected'
  /** RLY-4-3: a browser on another computer is driving this machine through that server. */
  | 'remoteConnected'
  | 'disconnected'
  /** RLY-5-49: nothing has been connected to that server from this computer. */
  | 'unpaired'
  | 'paused'
  | 'reauthRequired'

export interface DeploymentView {
  deploymentId: string
  label: string
  addedAt: string
  remoteEnabled: boolean
  /** IST-86-4: whether this app's windows may connect this computer to the server by themselves. */
  autoConnect: boolean
  status: ConnectionStatus
  statusLabel: string
  /** IST-75: every account connected to this server from this computer. */
  accounts: AccountView[]
}

/** One account connected to a server (IST-75). Each one is its own device registration there. */
export interface AccountView {
  userId: string
  label: string
  email: string
  deviceId: string
}

export interface SettingsView {
  appVersion: string
  /** Which build of that version (RLY-5-82). The menu bar shows a short form of it. */
  buildId: string | null
  deviceName: string
  installId: string | null
  loopbackPort: number | null
  protectedStoreUnavailable: boolean
  /**
   * Whether this app is in the OS login items (RLY-5-5). Opt-in, default off. `false` also means
   * "the platform would not say", so the checkbox shows unchecked and ticking it reports the real
   * error rather than appearing to work.
   */
  autostart: boolean
  /** How many personal-trigger jobs this computer runs at once (IST-29), and the largest accepted. */
  triggerMaxConcurrent: number
  triggerMaxConcurrentLimit: number
  /** IST-86-4: whether the app's windows keep their logins across a restart. */
  keepWindowLogins: boolean
  /** Whether a launch starts in the tray with no window, running only the agent. */
  startInTray: boolean
  /** Where the app's own updates come from. Empty is the public GitHub release. */
  updateAddress: string
  deployments: DeploymentView[]
}

/** `AgentFeature` / `AgentFeatureSupport` in `web/src/agent/transport/AgentTransport.ts`. */
export type Feature =
  | 'session'
  | 'runners'
  | 'runnerSecrets'
  | 'projects'
  | 'folderPick'
  | 'git'
  | 'jobs'
  | 'attachments'
  | 'filePick'
  | 'templates'
  | 'triggers'
  | 'widget'

export type Support = 'direct' | 'native' | 'unsupported'

export interface Capabilities {
  protocolVersions: number[]
  appVersion: string
  features: Record<Feature, Support>
}

/**
 * Anything thrown by `invoke` as an `IpcError`.
 *
 * A command can also fail before it runs — the window is not in a Tauri shell, or the ACL refused
 * — and Tauri throws a plain string there. Both are turned into the same shape so a caller has one
 * thing to render; the synthetic code is distinguishable from every code the commands return.
 */
export function asIpcError(e: unknown): IpcError {
  if (e && typeof e === 'object' && 'code' in e && 'message' in e) {
    return e as IpcError
  }
  return { code: 'IPC_FAILED', message: String(e) }
}

export const settingsGet = (): Promise<SettingsView> => invoke('settings_get')

export const settingsCapabilities = (): Promise<Capabilities> => invoke('settings_capabilities')

/**
 * One server's diagnostics (RLY-5-6). Mirrors `metrics::Snapshot` — **every field is a number**,
 * which is what makes the 복사 button safe to offer.
 *
 * The three `commandToFirstEvent*` values are `null` until a command has run: "not measured" and
 * "zero milliseconds" are different answers, and an idle machine must not report the second.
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

/** `deploymentId` is the only string in the whole payload — see `src-tauri/src/metrics.rs`. */
export type DeploymentMetrics = MetricsSnapshot & { deploymentId: string }

export interface MetricsView {
  takenAtMs: number
  deployments: DeploymentMetrics[]
}

export const settingsMetrics = (): Promise<MetricsView> => invoke('settings_metrics')

/** One captured `[relay] …` line. `at` is epoch milliseconds; this screen does the formatting. */
export interface LogLine {
  at: number
  text: string
}

/**
 * What the app has been doing (RLY-5-16). Polled rather than pushed: the log is read while
 * something is stuck, which is when an event round trip is the least trustworthy part of the app.
 */
export const logsRecent = (limit = 0): Promise<LogLine[]> => invoke('logs_recent', { limit })

export const logsClear = (): Promise<void> => invoke('logs_clear')

/** The question the confirmation window draws (RLY-5-18). */
export interface ConfirmView {
  deploymentId: string
  summary: string
  detail: string
  code: string | null
  isPairing: boolean
  /** IST-86-4: an app window's first registration; the summary is the question. */
  isWindowEnrollment: boolean
}

/** What is being asked right now, or `null` once it has been answered. */
export const confirmPending = (): Promise<ConfirmView | null> => invoke('confirm_pending')

/** Sends the answer back to the thread that opened the window. */
export const confirmAnswer = (approved: boolean): Promise<void> =>
  invoke('confirm_answer', { approved })

/** Whether the tray's 활동 로그 item was chosen. Clears the request, so it acts once. */
export const logsFocusRequested = (): Promise<boolean> => invoke('logs_focus_requested')

export const settingsSetDeviceName = (name: string): Promise<string> =>
  invoke('settings_set_device_name', { name })

/** Launch at login. Answers with the state actually in effect, which may differ from what was asked. */
export const settingsSetAutostart = (enabled: boolean): Promise<boolean> =>
  invoke('settings_set_autostart', { enabled })

/** Answers the address saved. A bad one is refused with `INVALID_UPDATE_ADDRESS`. */
export const settingsSetUpdateAddress = (address: string): Promise<string> =>
  invoke('settings_set_update_address', { address })

export type AppUpdateState =
  | { state: 'notChecked' | 'latest' | 'notPublished' | 'installing' }
  | { state: 'available'; version: string; notes: string | null; source: string }
  | { state: 'failed'; error: string }

export type UiUpdateState =
  | { state: 'notChecked' | 'notPublished' | 'latest' | 'downloading' }
  /** Verified and stored; it applies at the next launch. */
  | { state: 'ready'; build: number }
  /** Downloaded but it did not start, so the embedded screens are in use until a newer one. */
  | { state: 'skipped'; build: number }
  | { state: 'failed'; error: string }

export interface UpdateStatusView {
  appVersion: string
  uiBuild: number
  /** Whether the screens on show came from a downloaded bundle rather than the executable. */
  uiDownloaded: boolean
  checking: boolean
  checkedAt: string | null
  app: AppUpdateState
  ui: UiUpdateState
}

export const settingsUpdateStatus = (): Promise<UpdateStatusView> => invoke('settings_update_status')
export const settingsCheckUpdates = (): Promise<void> => invoke('settings_check_updates')
export const settingsInstallAppUpdate = (): Promise<void> => invoke('settings_install_app_update')
export const settingsRestartForUiUpdate = (): Promise<void> => invoke('settings_restart_for_ui_update')

export const settingsSetKeepWindowLogins = (enabled: boolean): Promise<boolean> =>
  invoke('settings_set_keep_window_logins', { enabled })

export const settingsSetStartInTray = (enabled: boolean): Promise<boolean> =>
  invoke('settings_set_start_in_tray', { enabled })

/** Answers the value saved. Out of range is refused with `MAX_CONCURRENT_OUT_OF_RANGE`. */
export const settingsSetTriggerMaxConcurrent = (value: number): Promise<number> =>
  invoke('settings_set_trigger_max_concurrent', { value })

export const deploymentsAdd = (url: string, label: string): Promise<DeploymentView> =>
  invoke('deployments_add', { url, label })

export const deploymentsRemove = (deploymentId: string): Promise<void> =>
  invoke('deployments_remove', { deploymentId })

export const deploymentsSetLabel = (deploymentId: string, label: string): Promise<DeploymentView> =>
  invoke('deployments_set_label', { deploymentId, label })

/**
 * Pauses or resumes one server's connection (RLY-5-4).
 *
 * Design §8: this blocks *new* requests — the loopback API answers 503 and a new turn is rejected
 * with `paused` — and deliberately does not touch work that is already running. Stopping that is the
 * tray's separate 전체 작업 중단 item.
 */
export const deploymentsPause = (
  deploymentId: string,
  paused: boolean,
): Promise<DeploymentView> => invoke('deployments_pause', { deploymentId, paused })

export const deploymentsSetRemote = (
  deploymentId: string,
  enabled: boolean,
): Promise<DeploymentView> => invoke('deployments_set_remote', { deploymentId, enabled })

export const deploymentsSetAutoConnect = (
  deploymentId: string,
  enabled: boolean,
): Promise<DeploymentView> => invoke('deployments_set_auto_connect', { deploymentId, enabled })

// ---------- disconnecting from a server (RLY-4-10) ----------

/**
 * What ending a connection managed to do.
 *
 * There is no counterpart for *starting* one, and that is the ticket: connecting is done from the
 * browser (`sitk://pair` → a native confirmation window here), and the approval is what hands
 * this app its credential. The three commands that used to live here —
 * `deployments_login_state`, `deployments_login_begin`, `deployments_login_wait` — were a second,
 * separate device-code sign-in the app needed *in order to be allowed to pair*, which was circular.
 */
export interface LogoutOutcome {
  cleared: boolean
  /**
   * The server confirmed it, which also destroyed the agent token pairing minted. `false` means the
   * device is still listed on the deployment and the screen points the user at it.
   */
  revoked: boolean
}

/**
 * Ends this computer's registration on one server — the window's 연결 해제.
 *
 * With `userId`, only that account's registration ends and the server's other accounts stay
 * connected (IST-75). Without it, every account on the server is disconnected.
 */
export const deploymentsLogout = (deploymentId: string, userId?: string): Promise<LogoutOutcome> =>
  invoke('deployments_logout', { deploymentId, userId: userId ?? null })

/**
 * Finishes the sign-in an ACP runner asked for, here on this computer (RLY-3-8).
 *
 * There is no relay protocol command for this — `LocalRelayTransport.authenticateSession` answers
 * `agent.target.needsTargetComputer` and sends nothing — because a runner's own login belongs to
 * the machine the runner runs on (design §3).
 */
export const runnersAuthenticate = (
  deploymentId: string,
  sessionId: string,
  methodId: string,
): Promise<void> => invoke('runners_authenticate', { deploymentId, sessionId, methodId })

// ---------- approved browsers (RLY-4-4) ----------

/** One row of `approved_browsers`. Mirrors `auth::browser_approval::BrowserApproval`. */
export interface BrowserApproval {
  deploymentId: string
  browserKeyId: string
  pairingId: string
  approvedAt: string
  /** Set means revoked. The row stays in the list — see `browsersList`. */
  revokedAt: string | null
  /**
   * Whether this browser has published a record agreement key the app verified. `false` means it
   * receives no key envelopes, so it can drive this computer but cannot read the conversation
   * records the server holds.
   */
  canReadRecords: boolean
}

/** What one revocation did. Mirrors `auth::browser_approval::Revoked`. */
export interface RevokedBrowser {
  deploymentId: string
  browserKeyId: string
  revokedAt: string
  sessionsClosed: number
  rotatedConversations: string[]
  envelopesPublished: number
}

/**
 * Every browser this server has approved, revoked ones included.
 *
 * The revoked rows are deliberate: a user who revoked one by mistake has to be able to see that it
 * happened, and a row that vanishes reads exactly like a browser that was never there.
 */
export const browsersList = (deploymentId: string): Promise<BrowserApproval[]> =>
  invoke('browsers_list', { deploymentId })

/**
 * Revokes one browser key. **Asks natively first**.
 *
 * The two are not the same shape of decision. Withdrawing a trigger's permission fails towards
 * "less runs"; revoking a browser rotates every shared conversation's record key generation, and
 * design §7.2 is explicit that the part the user most needs to understand cannot be undone — what
 * the browser already downloaded stays downloaded. So the app puts that sentence on screen before
 * doing it, and a refusal comes back as `BROWSER_REVOKE_DENIED`.
 */
export const browsersRevoke = (
  deploymentId: string,
  browserKeyId: string,
): Promise<RevokedBrowser> => invoke('browsers_revoke', { deploymentId, browserKeyId })

/** The Korean labels for the 지원 기능 table. `처리` column of `docs/relay-command-map.md`. */
export const SUPPORT_LABEL: Record<Support, string> = {
  direct: '직접',
  native: '이 컴퓨터에서 확인',
  unsupported: '미지원',
}

export const FEATURE_LABEL: Record<Feature, string> = {
  session: '대화 세션',
  runners: '러너',
  runnerSecrets: '러너 비밀 값',
  projects: '프로젝트 폴더',
  folderPick: '폴더 선택',
  git: 'Git 조회',
  jobs: '작업',
  attachments: '첨부',
  filePick: '파일 선택',
  templates: '템플릿',
  triggers: '개인 트리거',
  widget: '위젯',
}
