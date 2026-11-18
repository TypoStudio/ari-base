<script setup lang="ts">
// The settings window (RLY-1-6). Design §1: 기기 이름, 연결할 서버(여러 개), 지원 기능.
//
// Plain Vue and plain CSS on purpose — this is the only window the app ever opens, it is a form,
// and a UI library would be the largest dependency in the project for it. Runners and project
// folders (the other two things §1 lists for onboarding) arrive with RLY-3-1.

import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import {
  asIpcError,
  deploymentsAdd,
  deploymentsLogout,
  deploymentsPause,
  deploymentsRemove,
  deploymentsSetLabel,
  deploymentsSetRemote,
  deploymentsSetAutoConnect,
  settingsCapabilities,
  settingsCheckUpdates,
  settingsGet,
  settingsInstallAppUpdate,
  settingsMetrics,
  settingsRestartForUiUpdate,
  settingsSetAutostart,
  settingsSetKeepWindowLogins,
  settingsSetStartInTray,
  settingsSetUpdateAddress,
  settingsSetDeviceName,
  settingsSetTriggerMaxConcurrent,
  settingsUpdateStatus,
  browsersList,
  browsersRevoke,
  FEATURE_LABEL,
  SUPPORT_LABEL,
  type BrowserApproval,
  type Capabilities,
  type AccountView,
  type DeploymentView,
  type Feature,
  type IpcError,
  type MetricsView,
  type SettingsView,
  type UpdateStatusView,
} from './api'
import Standalone from './Standalone.vue'
import { SECTION_ICONS } from './icons'
import { standaloneStatus, type StandaloneView } from './standaloneApi'

// ---------- the side menu ----------
//
// Each card is one entry. The selected one is the page's hash, so Rust can open the window on a
// section and move an open window to one (`open_update_settings`). Cards are hidden rather than
// removed so a half-typed field survives looking at another card. `confirm` and `logs` are other
// windows' hashes (`main.ts`) and cannot be used here.
const SECTIONS = [
  { id: 'device', label: '기기' },
  { id: 'servers', label: '서버 목록' },
  { id: 'triggers', label: '개인 트리거' },
  { id: 'browsers', label: '연결된 브라우저' },
  { id: 'features', label: '지원 기능' },
  { id: 'diagnostics', label: '진단' },
  { id: 'update', label: '업데이트' },
]

// ---------- 단독버전 (IST-86-5) ----------
//
// The 단독버전 page as a card, once the package is installed. Installing stays on the picker's 내
// 컴퓨터 card, so the entry comes with the package and goes with it: it stays through a reinstall or
// a deletion under way, and leaves once neither is running and nothing is installed. An app whose
// settings window may not ask (older than this card) refuses the call, and the entry never appears.
const standaloneEntry = ref(false)

function noteStandalone(view: StandaloneView) {
  standaloneEntry.value = view.installed || (standaloneEntry.value && (view.installing || view.deleting))
}

async function loadStandalone() {
  try {
    noteStandalone(await standaloneStatus())
  } catch {
    // An app that refuses this window the call has no such card; a failed tick changes nothing.
  }
}

const sections = computed(() =>
  standaloneEntry.value ? [...SECTIONS.slice(0, 2), { id: 'standalone', label: '단독버전' }, ...SECTIONS.slice(2)] : SECTIONS,
)

function sectionFromHash(): string {
  const id = window.location.hash.slice(1)
  return sections.value.some((s) => s.id === id) ? id : SECTIONS[0].id
}

// The entry arriving after the first read, or leaving while it is on screen: the card that was
// asked for, or the first one instead of an empty pane.
watch(standaloneEntry, (shown) => {
  if (!shown && window.location.hash === '#standalone') {
    history.replaceState(null, '', `#${SECTIONS[0].id}`)
  }
  section.value = sectionFromHash()
})

const section = ref(sectionFromHash())

function openSection(id: string) {
  window.location.hash = id
}

function onHashChange() {
  section.value = sectionFromHash()
  if (section.value === 'update') void refreshUpdate()
}

// ---------- confirmations ----------
//
// In this window's own dialog, because `window.confirm` does not work in this app: the dialog plugin
// replaces it with an async function, so it returns a Promise (truthy) and nothing is ever asked.
interface Confirmation {
  title: string
  message: string
  confirmLabel: string
  answer: (yes: boolean) => void
}

const confirmation = ref<Confirmation | null>(null)
const confirmCancel = ref<HTMLButtonElement | null>(null)

// On Cancel, so that Enter or Space on a dialog that just appeared does not restart the app.
watch(confirmation, async (open) => {
  if (open) {
    await nextTick()
    confirmCancel.value?.focus()
  }
})

function askConfirm(title: string, message: string, confirmLabel: string): Promise<boolean> {
  return new Promise((resolve) => {
    confirmation.value = { title, message, confirmLabel, answer: resolve }
  })
}

function answerConfirm(yes: boolean) {
  confirmation.value?.answer(yes)
  confirmation.value = null
}

const settings = ref<SettingsView | null>(null)
const caps = ref<Capabilities | null>(null)
const loadError = ref<IpcError | null>(null)

const deviceName = ref('')
const deviceSaved = ref(false)

const newUrl = ref('')
const newLabel = ref('')
const addError = ref<IpcError | null>(null)
const adding = ref(false)

const rowError = ref<IpcError | null>(null)

// ---------- approved browsers, per server (RLY-4-4) ----------
//
// The list the design asks the app to be able to show ("이미 승인된 브라우저"): which browsers may
// drive this computer, and which of them can read the conversation records the server holds. The two
// are not the same permission, which is why `canReadRecords` is its own column rather than implied
// by the row existing.

const browsers = ref<Record<string, BrowserApproval[]>>({})
const revoking = ref('')
const browserError = ref<IpcError | null>(null)
/** What the last revocation did, so the screen can say it rather than just going quiet. */
const revokeResult = ref('')

async function loadBrowsers() {
  const next: Record<string, BrowserApproval[]> = {}
  for (const row of deployments.value) {
    try {
      next[row.deploymentId] = await browsersList(row.deploymentId)
    } catch {
      // A server whose list cannot be read shows as empty rather than hiding every other server.
    }
  }
  browsers.value = next
}

function browsersOf(row: DeploymentView): BrowserApproval[] {
  return browsers.value[row.deploymentId] ?? []
}

/// The browser a revocation is being confirmed for (RLY-5-84), or `null`.
///
/// Revoking cannot be undone for what that browser already downloaded, so it is confirmed — in a
/// dialog **inside this window**, which is where the button is. It used to open a second app window
/// carrying 허용/거부: the same window a pairing request uses, so pressing 회수 and being asked to
/// “허용” something read as a different question altogether. A button that changed into 정말 회수
/// was the first attempt at fixing that, and it said too little for something this final.
const revokeTarget = ref<BrowserApproval | null>(null)

function askRevokeBrowser(item: BrowserApproval) {
  browserError.value = null
  revokeResult.value = ''
  revokeTarget.value = item
}

async function revokeBrowser(item: BrowserApproval) {
  browserError.value = null
  revokeResult.value = ''
  revokeTarget.value = null
  revoking.value = item.browserKeyId
  try {
    const done = await browsersRevoke(item.deploymentId, item.browserKeyId)
    revokeResult.value =
      `세션 ${done.sessionsClosed}개를 닫고, 대화 ${done.rotatedConversations.length}개의 기록 키 세대를 ` +
      `교체했습니다. 남은 브라우저에 키 봉투 ${done.envelopesPublished}건을 전달했습니다.`
    await loadBrowsers()
  } catch (e) {
    browserError.value = asIpcError(e)
  } finally {
    revoking.value = ''
  }
}

// ---------- disconnecting from a server (RLY-4-10) ----------
//
// There is no sign-in here any more. Connecting is done from the browser — "이 컴퓨터 연결" opens a
// `sitk://pair` link, this app asks for the confirmation in a native window, and the approval
// hands back the credential. What was here before was a second, separate device-code login the app
// needed *in order to be allowed to pair*, which was circular; see `auth::disconnect` in the Rust
// side for the argument.
//
// So the only thing this screen does with a connection is end it.

/** Set after a disconnection the server would not confirm — the user has to finish it there. */
const revokeNotice = ref('')
const rowNotice = ref<IpcError | null>(null)

async function disconnect(row: DeploymentView, account: AccountView) {
  rowNotice.value = null
  revokeNotice.value = ''
  // RLY-5-4 / RLY-4-10: this ends the whole registration, not just a stored password — the running
  // work stops, the browser connections close, and the browser approvals go with the device
  // (design §8). Said in full, because re-connecting means answering the native window again.
  const confirmed = await askConfirm(
    '계정 연결을 해제할까요?',
    `${row.label} 에서 ${account.label} 계정의 연결을 해제합니다.\n` +
      '이 계정의 실행 중 작업·작업 대기열이 중단되고 이 계정으로 승인한 브라우저 연결이 끊어집니다.\n' +
      '이 계정의 기기 등록과 브라우저 연결 승인도 함께 해제되므로, 다시 쓰려면 브라우저에서 ' +
      '“이 컴퓨터 연결”을 한 번 더 해야 합니다.\n' +
      '같은 서버의 다른 계정 연결과 프로젝트 폴더 설정·러너 설정은 그대로 남습니다.',
    '연결 해제',
  )
  if (!confirmed) return
  try {
    const out = await deploymentsLogout(row.deploymentId, account.userId)
    if (!out.revoked) {
      revokeNotice.value =
        // Names the screen (RLY-5-93). “해당 서버의 연결 화면” was true and unusable: there is no
        // screen by that name, and the user is left looking for one.
        '이 컴퓨터의 자격 증명과 등록은 지웠습니다. 서버에 남은 기기 등록은 브라우저에서 지우세요 — ' +
        '에이전트 설정 → 연결된 컴퓨터 에서 그 컴퓨터의 “연결 해제”입니다.'
    }
    await load()
  } catch (e) {
    rowNotice.value = asIpcError(e)
  }
}

// Refresh is a 5 s poll. The poll skips ticks while the window is hidden, so a backgrounded
// settings window is not asking every five seconds.

const POLL_MS = 5000

let pollTimer: number | undefined

/**
 * The rows that change from outside this window (RLY-5-94).
 *
 * The server list, each server's connection state and the browsers approved on it move without this
 * window doing anything — a pairing, a revocation from the browser, a lease going stale — and they
 * used to be read **once, on mount**. The rows then said whatever had been true when the window
 * opened, which is how a server that had just been disconnected went on reading 연결됨.
 *
 * Not `load()`: that also refills the device-name box and the autostart checkbox, and refilling a
 * field every five seconds takes the keystrokes out from under the user. For the same reason the
 * tick is skipped entirely while any input has focus — `settings` feeds the label boxes.
 */
async function refreshLive() {
  if (document.activeElement instanceof HTMLInputElement) return
  try {
    settings.value = await settingsGet()
    loadError.value = null
  } catch {
    // Leave what is on screen. A failed refresh is not news; the next tick is five seconds away.
    return
  }
  await loadBrowsers()
}

/**
 * Refresh now (RLY-5-96).
 *
 * The five-second poll is invisible, and it is skipped while the window is hidden and while a field
 * has focus — so "is what I am looking at current?" had no answer the user could get themselves.
 * This is that answer: the same rows the poll reads, plus the time it finished so the button proves
 * it ran even when nothing changed.
 *
 * `load()` is deliberately not reused — it refills the device-name box and the autostart checkbox,
 * and a refresh that swallows a name typed but not saved would be its own bug report.
 */
const refreshing = ref(false)
const refreshedAt = ref('')

async function refreshNow() {
  if (refreshing.value) return
  refreshing.value = true
  try {
    settings.value = await settingsGet()
    loadError.value = null
  } catch (e) {
    // Said out loud, unlike the polled refresh: this one was asked for, so its failure is news.
    loadError.value = asIpcError(e)
  }
  try {
    await loadBrowsers()
    await loadMetrics()
    await loadStandalone()
  } finally {
    refreshedAt.value = new Date().toLocaleTimeString()
    refreshing.value = false
  }
}

function startPolling() {
  stopPolling()
  pollTimer = window.setInterval(() => {
    if (document.visibilityState === 'visible') {
      void refreshLive()
      void loadMetrics()
      void refreshUpdate()
      void loadStandalone()
    }
  }, POLL_MS)
}

function stopPolling() {
  if (pollTimer !== undefined) window.clearInterval(pollTimer)
  pollTimer = undefined
}

// ---------- 진단 (RLY-5-6) ----------
//
// The four numbers design §9 gates the rollout on, per server, read from the same registry the app
// logs every ten minutes. Refreshed on the trigger poll's tick so there is no second timer: the
// numbers move slowly and a diagnostics table that updates once every five seconds is a diagnostics
// table nobody watches waiting for.
//
// The 복사 button exists because the realistic path for these numbers is a bug report. Everything in
// the payload is a count (`metrics.rs`), so copying the whole thing cannot carry work data out.

const metrics = ref<MetricsView | null>(null)
const metricsCopied = ref(false)

async function loadMetrics() {
  try {
    metrics.value = await settingsMetrics()
  } catch {
    // Diagnostics must not be able to empty the window they are diagnosing.
  }
}

function metricsOf(row: DeploymentView) {
  return metrics.value?.deployments.find((m) => m.deploymentId === row.deploymentId) ?? null
}

/** `null` reads as `—`: not measured is not zero. */
function ms(value: number | null | undefined): string {
  return value === null || value === undefined ? '—' : `${value} ms`
}

function reconnectLabel(row: DeploymentView): string {
  const m = metricsOf(row)
  if (!m || m.reconnectAttempts === 0) return '—'
  const rate = Math.round((m.reconnectSuccesses / m.reconnectAttempts) * 100)
  return `${m.reconnectSuccesses}/${m.reconnectAttempts} (${rate}%)`
}

async function copyMetrics() {
  metricsCopied.value = false
  await loadMetrics()
  try {
    await navigator.clipboard.writeText(JSON.stringify(metrics.value, null, 2))
    metricsCopied.value = true
  } catch {
    // A webview without clipboard permission. The table is still on screen to read.
  }
}

const deployments = computed(() => settings.value?.deployments ?? [])
const featureRows = computed(() =>
  caps.value
    ? (Object.keys(caps.value.features) as Feature[]).map((key) => ({
        key,
        label: FEATURE_LABEL[key] ?? key,
        support: caps.value!.features[key],
      }))
    : [],
)

async function load() {
  try {
    settings.value = await settingsGet()
    deviceName.value = settings.value.deviceName
    autostart.value = settings.value.autostart
    keepWindowLogins.value = settings.value.keepWindowLogins
    startInTray.value = settings.value.startInTray
    updateAddress.value = settings.value.updateAddress
    maxConcurrent.value = settings.value.triggerMaxConcurrent
    loadError.value = null
  } catch (e) {
    loadError.value = asIpcError(e)
  }
  try {
    caps.value = await settingsCapabilities()
  } catch {
    // The 지원 기능 table is informational; failing to read it must not hide the server list.
  }
  await loadBrowsers()
  await loadMetrics()
}

onMounted(async () => {
  window.addEventListener('hashchange', onHashChange)
  document.addEventListener('pointerdown', onHintPointerDown)
  document.addEventListener('keydown', onHintKey)
  window.addEventListener('scroll', closeHint, true)
  window.addEventListener('resize', closeHint)
  await loadStandalone()
  await load()
  await refreshUpdate()
  startPolling()
})
onUnmounted(() => {
  window.removeEventListener('hashchange', onHashChange)
  document.removeEventListener('pointerdown', onHintPointerDown)
  document.removeEventListener('keydown', onHintKey)
  window.removeEventListener('scroll', closeHint, true)
  window.removeEventListener('resize', closeHint)
  window.clearTimeout(updateTimer)
  stopPolling()
})

// ---------- launch at login (RLY-5-5) ----------
//
// Opt-in and default off. The relay does nothing while it is not running — a browser that opens a
// conversation finds no target — so being in the login items is what makes it useful; putting itself
// there without being asked is what makes it unwelcome. So: a checkbox, unchecked, here.
//
// The answer is read back from the command rather than assumed, because the platform can refuse
// (an unbundled binary, a managed Mac) and the box must not show a state that is not in effect.

const autostart = ref(false)
const autostartBusy = ref(false)

async function toggleAutostart(event: Event) {
  const wanted = (event.target as HTMLInputElement).checked
  autostartBusy.value = true
  loadError.value = null
  try {
    autostart.value = await settingsSetAutostart(wanted)
  } catch (e) {
    loadError.value = asIpcError(e)
    autostart.value = settings.value?.autostart ?? false
  } finally {
    autostartBusy.value = false
  }
}

// ---------- window logins kept across a restart (IST-86-4) ----------

const keepWindowLogins = ref(true)

// ---------- start in the tray, with no window ----------

const startInTray = ref(false)

async function toggleStartInTray(event: Event) {
  const wanted = (event.target as HTMLInputElement).checked
  loadError.value = null
  try {
    startInTray.value = await settingsSetStartInTray(wanted)
  } catch (e) {
    loadError.value = asIpcError(e)
  }
  // The box shows what is saved, also when the ref did not change and Vue would not touch it.
  ;(event.target as HTMLInputElement).checked = startInTray.value
}

// ---------- where the app's own updates come from ----------

const updateAddress = ref('')
const updateAddressError = ref<IpcError | null>(null)
const updateAddressSaved = ref(false)

async function saveUpdateAddress() {
  updateAddressError.value = null
  updateAddressSaved.value = false
  try {
    updateAddress.value = await settingsSetUpdateAddress(updateAddress.value)
    updateAddressSaved.value = true
  } catch (e) {
    updateAddressError.value = asIpcError(e)
  }
}

// ---------- 업데이트 ----------
//
// The checks run in Rust (`updater.rs`), started by a timer and the native menu as well as by the
// button here; this card only reads what they found. Polled quickly while something is moving, and
// on the window's ordinary five-second tick otherwise, so a check started from the menu shows up.

const updateStatus = ref<UpdateStatusView | null>(null)
const updateError = ref<IpcError | null>(null)
let updateTimer: number | undefined

const updateBusy = computed(() => {
  const s = updateStatus.value
  return !!s && (s.checking || s.ui.state === 'downloading' || s.app.state === 'installing')
})

async function refreshUpdate() {
  window.clearTimeout(updateTimer)
  try {
    updateStatus.value = await settingsUpdateStatus()
  } catch {
    // Leave what is on screen; the next tick is five seconds away.
    return
  }
  if (updateBusy.value) updateTimer = window.setTimeout(refreshUpdate, 800)
}

const appUpdateLabel = computed(() => {
  const app = updateStatus.value?.app
  switch (app?.state) {
    case 'latest':
      return '최신입니다.'
    case 'notPublished':
      return '아직 배포된 업데이트가 없습니다.'
    case 'available':
      return `${app.version} 로 업데이트할 수 있습니다.`
    case 'installing':
      return '내려받아 설치하는 중…'
    case 'failed':
      return `실패했습니다: ${app.error}`
    default:
      return '아직 확인하지 않았습니다.'
  }
})

const uiUpdateLabel = computed(() => {
  const ui = updateStatus.value?.ui
  switch (ui?.state) {
    case 'notPublished':
      return '아직 배포된 화면 업데이트가 없습니다.'
    case 'latest':
      return '최신입니다.'
    case 'downloading':
      return '내려받는 중…'
    case 'ready':
      return `화면 빌드 ${ui.build} 준비됨 — 앱을 다시 시작하면 적용됩니다.`
    case 'skipped':
      return `화면 빌드 ${ui.build} 이 제대로 시작되지 않아 앱에 내장된 화면을 씁니다. 더 새 빌드가 나오면 받습니다.`
    case 'failed':
      return `실패했습니다: ${ui.error}`
    default:
      return '아직 확인하지 않았습니다.'
  }
})

async function runUpdateAction(action: () => Promise<void>) {
  updateError.value = null
  try {
    await action()
  } catch (e) {
    updateError.value = asIpcError(e)
  }
  await refreshUpdate()
}

const RESTART_WARNING = '앱이 다시 시작되고 실행 중인 에이전트 세션이 모두 종료됩니다.'

function checkUpdates() {
  void runUpdateAction(settingsCheckUpdates)
}

async function installAppUpdate() {
  if (await askConfirm('앱 업데이트를 설치할까요?', RESTART_WARNING, '설치하고 다시 시작')) {
    await runUpdateAction(settingsInstallAppUpdate)
  }
}

async function restartForUiUpdate() {
  if (await askConfirm('앱을 다시 시작할까요?', RESTART_WARNING, '다시 시작')) {
    await runUpdateAction(settingsRestartForUiUpdate)
  }
}

async function toggleKeepWindowLogins(event: Event) {
  const wanted = (event.target as HTMLInputElement).checked
  loadError.value = null
  try {
    keepWindowLogins.value = await settingsSetKeepWindowLogins(wanted)
  } catch (e) {
    loadError.value = asIpcError(e)
    keepWindowLogins.value = settings.value?.keepWindowLogins ?? true
  }
}

// ---------- concurrent trigger jobs (IST-29) ----------
//
// How many personal-trigger jobs this computer runs at once, every server together. Jobs in one
// checkout still run one after another; this caps how many checkouts are worked on at the same time.

const maxConcurrent = ref(10)
const maxConcurrentSaved = ref(false)
const maxConcurrentError = ref('')

async function saveMaxConcurrent() {
  maxConcurrentSaved.value = false
  maxConcurrentError.value = ''
  const limit = settings.value?.triggerMaxConcurrentLimit ?? 20
  const value = Number(maxConcurrent.value)
  if (!Number.isInteger(value) || value < 1 || value > limit) {
    maxConcurrentError.value = `1 이상 ${limit} 이하의 정수를 입력하십시오.`
    return
  }
  try {
    maxConcurrent.value = await settingsSetTriggerMaxConcurrent(value)
    maxConcurrentSaved.value = true
  } catch (e) {
    maxConcurrentError.value = asIpcError(e).message
  }
}

async function saveDeviceName() {
  deviceSaved.value = false
  try {
    deviceName.value = await settingsSetDeviceName(deviceName.value)
    deviceSaved.value = true
  } catch (e) {
    loadError.value = asIpcError(e)
  }
}

async function addDeployment() {
  addError.value = null
  adding.value = true
  try {
    await deploymentsAdd(newUrl.value, newLabel.value)
    newUrl.value = ''
    newLabel.value = ''
    await load()
  } catch (e) {
    addError.value = asIpcError(e)
  } finally {
    adding.value = false
  }
}

async function removeDeployment(row: DeploymentView) {
  // The one destructive action on this screen, and it takes that server's conversations, job logs
  // and credentials with it (D8), so it asks first.
  const confirmed = await askConfirm(
    '서버를 삭제할까요?',
    `${row.label} (${row.deploymentId}) 을(를) 삭제합니다.\n이 서버의 대화·작업 기록과 로그인이 함께 지워집니다.`,
    '삭제',
  )
  if (!confirmed) return
  rowError.value = null
  try {
    await deploymentsRemove(row.deploymentId)
    await load()
  } catch (e) {
    rowError.value = asIpcError(e)
  }
}

async function renameDeployment(row: DeploymentView, event: Event) {
  const label = (event.target as HTMLInputElement).value
  if (label.trim() === row.label) return
  rowError.value = null
  try {
    await deploymentsSetLabel(row.deploymentId, label)
    await load()
  } catch (e) {
    rowError.value = asIpcError(e)
  }
}

async function togglePause(row: DeploymentView, event: Event) {
  const paused = (event.target as HTMLInputElement).checked
  rowError.value = null
  try {
    await deploymentsPause(row.deploymentId, paused)
    await load()
  } catch (e) {
    rowError.value = asIpcError(e)
    // Back to whatever the app actually thinks, so the box cannot sit on a state the app refused.
    await load()
  }
}

// ---------- the three per-server switches and their hints ----------
//
// Each switch shows only its name; what it does is behind a "?" beside it, shown on hover, on
// keyboard focus, and pinned by a click. The handlers are the same three as before.

type ServerOption = 'pause' | 'remote' | 'auto'

const SERVER_OPTIONS: readonly { key: ServerOption; name: string; hint: string }[] = [
  {
    key: 'pause',
    name: '일시 중지',
    hint: '새 요청만 막고 실행 중인 작업은 계속합니다. 모두 멈추려면 메뉴바의 ‘전체 작업 중단’을 쓰십시오.',
  },
  {
    key: 'remote',
    name: '원격 접근',
    hint: '다른 컴퓨터의 브라우저가 이 서버를 거쳐 이 컴퓨터를 쓰게 합니다. 연결된 계정이 하나일 때만 켤 수 있습니다.',
  },
  {
    key: 'auto',
    name: '앱 창 자동 연결',
    hint:
      '이 앱의 서버 창에 로그인한 계정으로 이 컴퓨터를 페어링 없이 연결합니다. 연결을 해제하거나 ' +
      '서버가 이 컴퓨터를 회수하면 저절로 꺼지므로, 다시 쓰려면 여기서 켜십시오.',
  },
]

function optionChecked(row: DeploymentView, key: ServerOption): boolean {
  if (key === 'pause') return row.status === 'paused'
  if (key === 'remote') return row.remoteEnabled
  return row.autoConnect
}

function toggleOption(row: DeploymentView, key: ServerOption, event: Event) {
  if (key === 'pause') void togglePause(row, event)
  else if (key === 'remote') void toggleRemote(row, event)
  else void toggleAutoConnect(row, event)
}

function hintId(row: DeploymentView, key: ServerOption): string {
  return `hint-${key}-${row.deploymentId}`
}

interface OpenHint {
  id: string
  text: string
  anchor: HTMLElement
  /** Opened by a click: stays until clicked again, Esc, focus leaving, or a click elsewhere. */
  pinned: boolean
}

const hint = ref<OpenHint | null>(null)
const hintBox = ref<HTMLElement | null>(null)
const hintPos = ref({ left: 0, top: 0, arrow: 0, above: false, placed: false })

const HINT_GAP = 6
const HINT_MARGIN = 8

/** Below the "?" if it fits, above it if not; slid sideways to stay inside the window. */
function placeHint() {
  const open = hint.value
  const box = hintBox.value
  if (!open || !box) return
  const r = open.anchor.getBoundingClientRect()
  const width = box.offsetWidth
  const height = box.offsetHeight
  const centre = r.left + r.width / 2
  const left = Math.max(HINT_MARGIN, Math.min(centre - width / 2, window.innerWidth - width - HINT_MARGIN))
  let top = r.bottom + HINT_GAP
  let above = false
  if (top + height > window.innerHeight - HINT_MARGIN && r.top - HINT_GAP - height >= HINT_MARGIN) {
    top = r.top - HINT_GAP - height
    above = true
  }
  hintPos.value = { left, top, arrow: centre - left, above, placed: true }
}

async function showHint(row: DeploymentView, opt: (typeof SERVER_OPTIONS)[number], event: Event, pinned = false) {
  const id = hintId(row, opt.key)
  if (hint.value?.id === id) {
    hint.value.pinned ||= pinned
    return
  }
  hint.value = { id, text: opt.hint, anchor: event.currentTarget as HTMLElement, pinned }
  hintPos.value = { ...hintPos.value, placed: false }
  await nextTick()
  placeHint()
}

function toggleHint(row: DeploymentView, opt: (typeof SERVER_OPTIONS)[number], event: Event) {
  if (hint.value?.id === hintId(row, opt.key) && hint.value.pinned) closeHint()
  else void showHint(row, opt, event, true)
}

function leaveHint() {
  if (hint.value && !hint.value.pinned) closeHint()
}

function closeHint() {
  hint.value = null
}

// A pinned hint closes on a press anywhere else (WebKit does not focus a clicked button, so blur
// cannot be relied on), on Esc, and when the page moves under it.
function onHintPointerDown(event: PointerEvent) {
  if (hint.value?.pinned && !hint.value.anchor.contains(event.target as Node)) closeHint()
}

function onHintKey(event: KeyboardEvent) {
  if (event.key === 'Escape' && hint.value) closeHint()
}

// ---------- renaming a server in place ----------
//
// The label reads as text with a pencil beside it; the pencil swaps in a field. The field commits
// through the same `change` → `renameDeployment` as before (Enter or leaving the field), and Esc puts
// the old value back first so leaving does not count as a change.

const renaming = ref('')
const renameInput = ref<HTMLInputElement[]>([])

async function startRename(row: DeploymentView) {
  renaming.value = row.deploymentId
  await nextTick()
  const field = renameInput.value[0]
  field?.focus()
  field?.select()
}

function cancelRename(row: DeploymentView, event: KeyboardEvent) {
  const field = event.target as HTMLInputElement
  field.value = row.label
  field.blur()
}

/** The colour of a server's status chip. The words are the app's own (`statusLabel`). */
function statusTone(row: DeploymentView): 'ok' | 'warn' | 'bad' | 'idle' {
  switch (row.status) {
    case 'connected':
    case 'remoteConnected':
      return 'ok'
    case 'paused':
    case 'disconnected':
      return 'warn'
    case 'reauthRequired':
      return 'bad'
    default:
      return 'idle'
  }
}

async function toggleAutoConnect(row: DeploymentView, event: Event) {
  const enabled = (event.target as HTMLInputElement).checked
  rowError.value = null
  try {
    await deploymentsSetAutoConnect(row.deploymentId, enabled)
    await load()
  } catch (e) {
    rowError.value = asIpcError(e)
    await load()
  }
}

async function toggleRemote(row: DeploymentView, event: Event) {
  const enabled = (event.target as HTMLInputElement).checked
  rowError.value = null
  try {
    await deploymentsSetRemote(row.deploymentId, enabled)
    await load()
  } catch (e) {
    rowError.value = asIpcError(e)
    await load()
  }
}
</script>

<template>
  <div class="settings-layout">
  <nav class="side" aria-label="설정 메뉴">
    <button
      v-for="item in sections"
      :key="item.id"
      type="button"
      class="side-item"
      :class="{ active: section === item.id }"
      :aria-current="section === item.id ? 'page' : undefined"
      @click="openSection(item.id)"
    ><svg class="ico" viewBox="0 0 24 24" aria-hidden="true" v-html="SECTION_ICONS[item.id]"></svg>{{ item.label }}</button>
  </nav>
  <main class="wrap">
    <header>
      <div>
        <h1>Simple Issue Tracker</h1>
        <!-- The build stamp next to the version (RLY-5-82): "is this the app I just built" is a
             daily question while the app is under development, and the menu bar's short form points
             here for the rest of it. -->
        <p class="ver">
          버전 {{ settings?.appVersion ?? '—' }}
          <span v-if="settings?.buildId" class="build">· 빌드 {{ settings.buildId }}</span>
        </p>
      </div>
      <!-- Reads every row this window shows, not just the one section a user happens to be looking
           at (RLY-5-96). -->
      <p class="head-actions">
        <button type="button" :disabled="refreshing" @click="refreshNow">
          {{ refreshing ? '새로고침 중…' : '새로고침' }}
        </button>
        <em v-if="refreshedAt" class="refreshed">{{ refreshedAt }} 갱신</em>
      </p>
    </header>

    <p v-if="settings?.protectedStoreUnavailable" class="banner danger">
      보호 저장소 사용 불가 — 명령 거부 중. 키체인(자격 증명 관리자)을 열 수 없어 아무것도 저장하거나
      실행하지 않습니다. 잠금을 풀고 앱을 다시 시작하세요.
    </p>
    <p v-if="loadError" class="banner danger">{{ loadError.message }}</p>

    <section v-show="section === 'device'">
      <h2 class="card-title"><svg class="ico" viewBox="0 0 24 24" aria-hidden="true" v-html="SECTION_ICONS.device"></svg>기기</h2>
      <label class="field">
        <span>기기 이름</span>
        <span class="inline">
          <input
            v-model="deviceName"
            type="text"
            placeholder="예: 작업용 맥북"
            @keyup.enter="saveDeviceName"
          />
          <button type="button" @click="saveDeviceName">저장</button>
          <em v-if="deviceSaved" class="ok">저장됨</em>
        </span>
      </label>
      <label class="field">
        <span>시작 프로그램</span>
        <span class="inline">
          <input
            type="checkbox"
            :checked="autostart"
            :disabled="autostartBusy"
            @change="toggleAutostart"
          />
          <span>로그인할 때 자동으로 실행</span>
        </span>
      </label>
      <label class="field">
        <span>시작할 때 창 없이</span>
        <span class="inline">
          <input type="checkbox" :checked="startInTray" @change="toggleStartInTray" />
          <span>트레이 아이콘만 띄우고 백그라운드로 실행 (에이전트만 사용, 창은 트레이의 “창 열기”로)</span>
        </span>
      </label>
      <label class="field">
        <span>창 로그인 유지</span>
        <span class="inline">
          <input type="checkbox" :checked="keepWindowLogins" @change="toggleKeepWindowLogins" />
          <span>앱을 다시 열어도 서버 창의 로그인을 유지 (키체인에 보관, 끄면 모두 지움)</span>
        </span>
      </label>
      <label class="field">
        <span>최대 동시 실행 세션 수</span>
        <span class="inline">
          <input
            v-model.number="maxConcurrent"
            type="number"
            min="1"
            :max="settings?.triggerMaxConcurrentLimit ?? 20"
            step="1"
            @keyup.enter="saveMaxConcurrent"
          />
          <button type="button" @click="saveMaxConcurrent">저장</button>
          <em v-if="maxConcurrentSaved" class="ok">저장됨</em>
          <em v-if="maxConcurrentError" class="error">{{ maxConcurrentError }}</em>
        </span>
      </label>
      <p class="note">
        개인 트리거 작업을 이 컴퓨터에서 동시에 몇 개까지 실행할지 정합니다(모든 서버 합계, 기본 10).
        같은 이슈의 작업은 이 값과 관계없이 한 번에 하나씩 실행하고, 나머지는 대기열에 남습니다.
      </p>
      <dl class="facts">
        <dt>설치 ID</dt>
        <dd>{{ settings?.installId ?? '—' }}</dd>
        <dt>앱 버전</dt>
        <dd>{{ settings?.appVersion ?? '—' }}</dd>
        <dt>빌드</dt>
        <dd class="mono">{{ settings?.buildId ?? '—' }}</dd>
        <dt>루프백 포트</dt>
        <dd>{{ settings?.loopbackPort ?? '사용할 수 없음' }}</dd>
      </dl>
      <p class="note">
        꺼져 있으면 앱을 직접 실행할 때까지 브라우저에서 이 컴퓨터가 대상 목록에 보이지 않습니다.
      </p>
      <p class="note">
        기기 신원 키는 하나이고 연결한 서버마다 따로 등록됩니다. 같은 공개 키가 여러 서버에 등록되므로
        서버 운영자끼리 같은 컴퓨터임을 알 수 있습니다.
      </p>
    </section>

    <section v-show="section === 'servers'">
      <h2 class="card-title"><svg class="ico" viewBox="0 0 24 24" aria-hidden="true" v-html="SECTION_ICONS.servers"></svg>서버 목록</h2>
      <p class="note srv-lead">
        연결은 <strong>브라우저에서</strong> 시작합니다. 서버 화면의 “이 컴퓨터 연결”을 누르고, 이 앱에
        뜨는 확인 창에서 두 화면의 코드가 같은지 확인하면 됩니다. 계정을 여럿 연결할 수 있고, 계정마다
        따로 해제합니다.
      </p>

      <p v-if="deployments.length === 0" class="srv-empty">
        등록된 서버가 없습니다. 아래 <strong>서버 추가</strong>에 주소를 입력하십시오.
      </p>
      <ul v-else class="srv-list">
        <li v-for="row in deployments" :key="row.deploymentId" class="srv">
          <div class="srv-head">
            <div class="srv-ident">
              <div class="srv-title">
                <input
                  v-if="renaming === row.deploymentId"
                  ref="renameInput"
                  class="srv-label-input"
                  type="text"
                  :value="row.label"
                  :aria-label="`${row.deploymentId} 라벨`"
                  @change="renameDeployment(row, $event)"
                  @keydown.enter="($event.target as HTMLInputElement).blur()"
                  @keydown.esc="cancelRename(row, $event)"
                  @blur="renaming = ''"
                />
                <template v-else>
                  <span class="srv-label">{{ row.label || row.deploymentId }}</span>
                  <button
                    type="button"
                    class="srv-icon-btn"
                    title="라벨 바꾸기"
                    :aria-label="`${row.label || row.deploymentId} 라벨 바꾸기`"
                    @click="startRename(row)"
                  >
                    <svg viewBox="0 0 16 16" aria-hidden="true">
                      <path d="M11.5 2.5l2 2L6 12l-2.75.75L4 10z" />
                    </svg>
                  </button>
                </template>
                <span class="srv-status" :class="`is-${statusTone(row)}`">{{ row.statusLabel }}</span>
              </div>
              <span class="srv-address mono" :title="row.deploymentId">{{ row.deploymentId }}</span>
            </div>
            <button
              type="button"
              class="srv-delete"
              :aria-label="`${row.label || row.deploymentId} 삭제`"
              @click="removeDeployment(row)"
            >
              <svg viewBox="0 0 16 16" aria-hidden="true">
                <path d="M3 4.5h10M6.5 4.5V3h3v1.5M4.5 4.5l.6 8.5h5.8l.6-8.5" />
              </svg>
              삭제
            </button>
          </div>

          <div class="srv-block">
            <span class="srv-block-title">연결된 계정</span>
            <p v-if="row.accounts.length === 0" class="srv-none">
              없음 — 서버 화면의 “이 컴퓨터 연결”로 연결합니다.
            </p>
            <ul v-else class="srv-accounts">
              <li v-for="account in row.accounts" :key="account.userId">
                <span class="srv-account">
                  <span class="srv-account-name">{{ account.label || account.userId }}</span>
                  <span v-if="account.email && account.email !== account.label" class="srv-account-mail">{{ account.email }}</span>
                </span>
                <button type="button" class="srv-small" @click="disconnect(row, account)">연결 해제</button>
              </li>
            </ul>
          </div>

          <div class="srv-block srv-options">
            <span class="srv-block-title">설정</span>
            <div class="srv-opts">
              <div v-for="opt in SERVER_OPTIONS" :key="opt.key" class="srv-opt">
                <label class="srv-opt-label">
                  <input
                    type="checkbox"
                    role="switch"
                    class="switch"
                    :checked="optionChecked(row, opt.key)"
                    :aria-describedby="hintId(row, opt.key)"
                    @change="toggleOption(row, opt.key, $event)"
                  />
                  <span class="srv-opt-name">{{ opt.name }}</span>
                </label>
                <button
                  type="button"
                  class="srv-help"
                  :aria-label="`${opt.name} 설명`"
                  :aria-describedby="hintId(row, opt.key)"
                  @mouseenter="showHint(row, opt, $event)"
                  @mouseleave="leaveHint"
                  @focus="showHint(row, opt, $event)"
                  @blur="closeHint"
                  @click="toggleHint(row, opt, $event)"
                  @keydown.esc="closeHint"
                >?</button>
                <span :id="hintId(row, opt.key)" class="sr-only">{{ opt.hint }}</span>
              </div>
            </div>
          </div>
        </li>
      </ul>

      <p v-if="rowError" class="banner danger srv-banner">{{ rowError.message }}</p>
      <p v-if="rowNotice" class="banner danger srv-banner">{{ rowNotice.message }}</p>
      <p v-if="revokeNotice" class="banner danger srv-banner">{{ revokeNotice }}</p>

      <form class="srv-add" @submit.prevent="addDeployment">
        <h3>서버 추가</h3>
        <div class="srv-add-row">
          <label class="srv-add-field srv-add-url">
            <span>서버 주소</span>
            <input v-model="newUrl" type="text" inputmode="url" spellcheck="false" placeholder="https://issue.example.com" />
          </label>
          <label class="srv-add-field srv-add-label">
            <span>라벨 <em class="dim">(선택)</em></span>
            <input v-model="newLabel" type="text" placeholder="예: 회사 서버" />
          </label>
          <button type="submit" :disabled="adding">{{ adding ? '확인 중…' : '서버 추가' }}</button>
        </div>
        <p v-if="addError" class="banner danger srv-banner">
          <template v-if="addError.code === 'ORIGIN_MISMATCH'">
            입력한 주소 {{ addError.typed }} 와 서버가 선언한 주소 {{ addError.declared }} 가 다릅니다.
            서버가 알려준 주소로 다시 시도하세요.
          </template>
          <template v-else>{{ addError.message }}</template>
        </p>
        <p class="srv-hint">서버가 알려 주는 정식 주소로 저장됩니다.</p>
      </form>

      <details class="srv-more">
        <summary>자세히</summary>
        <p class="note">
          앱은 비밀번호를 보지 않고, 승인할 때 서버가 발급한 <strong>이슈 읽기·쓰기·댓글 쓰기</strong> 권한만
          가진 자격 증명을 받아 둡니다. 에이전트에게 주는 MCP 자격 증명도 이것이며, 그보다 넓은 권한은 어느
          경로로도 넘기지 않습니다. 연결을 해제하면 그 자격 증명은 서버에서도 폐기됩니다.
        </p>
        <p class="note">
          일시 중지 중에도 권한 임대는 계속 갱신되므로, 일시 중지를 풀면 재인증 없이 바로 이어집니다.
        </p>
        <p class="note">
          서버 주소는 서버가 알려 주는 주소(<code>relay.deploymentOrigin</code>)로 확정됩니다. 삭제한 서버를
          다시 추가하면 앱 창 자동 연결도 다시 켜집니다.
        </p>
        <p class="note">
          여기의 계정은 서버 계정입니다. 러너(에이전트) 자체의 로그인은 러너가 요구할 때 해당 대화 화면에서
          이 컴퓨터의 앱이 처리합니다.
        </p>
      </details>
    </section>

    <!-- The 단독버전 page itself, without its back link and title (IST-86-5). Mounted while the entry
         is there rather than while it is selected, so a half-filled first-run form survives too. -->
    <Standalone v-if="standaloneEntry" v-show="section === 'standalone'" embedded @view="noteStandalone" />

    <section v-show="section === 'triggers'">
      <h2 class="card-title"><svg class="ico" viewBox="0 0 24 24" aria-hidden="true" v-html="SECTION_ICONS.triggers"></svg>개인 트리거</h2>
      <p class="note">
        개인 트리거가 만든 작업은 별도 승인 없이 이 컴퓨터에서 바로 실행됩니다(최대 1분 안에 가져옵니다).
        트리거와 이 컴퓨터의 연결 모두 본인 계정으로 만든 것이기 때문입니다. 실행 권한은 트리거에 설정한
        권한 모드를 넘지 않고, 폴더 매핑이 있는 프로젝트의 작업만, 위의 최대 동시 실행 세션 수까지 실행합니다.
        24시간이 지난 작업은 자동으로 시작하지 않습니다. 가져가지 못한 작업의 이유(폴더 매핑 없음 등)는
        웹의 개인 트리거 화면에 표시됩니다.
      </p>
    </section>

    <!-- RLY-4-4. Which browsers may drive this computer, and which of them can read the records the
         server holds. Two permissions, two columns: approving a browser lets it send commands, and
         it reads records only once it has published a key the app verified. -->
    <section v-show="section === 'browsers'">
      <h2 class="card-title"><svg class="ico" viewBox="0 0 24 24" aria-hidden="true" v-html="SECTION_ICONS.browsers"></svg>연결된 브라우저</h2>
      <p class="note">
        새 브라우저 승인은 브라우저에서 시작하고 이 컴퓨터의 확인 창에서 코드를 대조합니다. 여기서는
        이미 승인된 목록을 보고 회수할 수 있습니다.
      </p>

      <p v-if="browserError" class="error">{{ browserError.message }}</p>
      <p v-if="revokeResult" class="note">{{ revokeResult }}</p>

      <div v-for="row in deployments" :key="row.deploymentId" class="trigger-server">
        <h3>{{ row.label || row.deploymentId }} <span class="mono dim">{{ row.deploymentId }}</span></h3>

        <p v-if="browsersOf(row).length === 0" class="empty">승인된 브라우저 없음</p>
        <table v-else class="triggers">
          <thead>
            <tr>
              <th>브라우저 키</th>
              <th>승인 시각</th>
              <th>기록 열람</th>
              <th>상태</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="item in browsersOf(row)" :key="item.browserKeyId">
              <td class="mono">{{ item.browserKeyId }}</td>
              <td>{{ item.approvedAt }}</td>
              <td>{{ item.canReadRecords ? '가능' : '키 없음' }}</td>
              <td>{{ item.revokedAt ? '회수됨' : '승인됨' }}</td>
              <td>
                <button
                  v-if="!item.revokedAt"
                  type="button"
                  :disabled="revoking !== ''"
                  @click="askRevokeBrowser(item)"
                >{{ revoking === item.browserKeyId ? '회수 중…' : '회수' }}</button>
              </td>
            </tr>
          </tbody>
        </table>
      </div>

      <p class="note">
        회수하면 그 브라우저의 세션이 즉시 끊기고, 공유 중인 대화의 기록 키 세대가 교체되어 이후 내용은
        열리지 않습니다. <strong>이미 내려받은 내용과 이전 키는 회수할 수 없습니다.</strong>
        회수 전에 이 컴퓨터의 확인 창이 한 번 더 묻습니다.
      </p>
      <p class="note">
        기록 열람이 <strong>키 없음</strong>인 브라우저는 이 컴퓨터에 명령을 보낼 수는 있지만 서버에 보관된
        대화 기록은 읽지 못합니다. 앱이 검증하지 않은 키로는 기록 키를 감싸지 않기 때문입니다.
      </p>
    </section>

    <section v-show="section === 'features'">
      <h2 class="card-title"><svg class="ico" viewBox="0 0 24 24" aria-hidden="true" v-html="SECTION_ICONS.features"></svg>지원 기능</h2>
      <p class="note">
        연결 규격 {{ caps?.protocolVersions.join(', ') ?? '—' }}. 브라우저는 이 표를 보고 어떤 기능을
        열지 정합니다.
      </p>
      <table class="features">
        <tbody>
          <tr v-for="row in featureRows" :key="row.key">
            <td>{{ row.label }}</td>
            <td :class="row.support">{{ SUPPORT_LABEL[row.support] }}</td>
          </tr>
        </tbody>
      </table>
    </section>

    <section v-show="section === 'diagnostics'">
      <h2 class="card-title"><svg class="ico" viewBox="0 0 24 24" aria-hidden="true" v-html="SECTION_ICONS.diagnostics"></svg>진단</h2>
      <p class="note">
        느리거나 끊긴다고 느낄 때 여기 숫자를 먼저 보세요. <strong>첫 응답</strong>은 명령을 받아
        <code>command.accepted</code> 를 기록하기까지 걸린 시간이고(에이전트가 생각하는 시간은 빠져
        있습니다), <strong>폴링</strong>은 최근 1분 동안 이 앱이 서버에 명령을 물어본 횟수,
        <strong>전송 대기</strong>는 아직 서버가 받아 주지 않은 이벤트, <strong>재연결</strong>은
        끊겼다가 다시 붙은 비율입니다. 같은 수치를 10분마다 앱 로그에도 한 줄씩 남깁니다.
      </p>
      <p v-if="deployments.length === 0" class="empty">등록된 서버 없음</p>
      <table v-else class="servers">
        <thead>
          <tr>
            <th>서버</th>
            <th>첫 응답 p50 / p95</th>
            <th>폴링(/분)</th>
            <th>전송 대기</th>
            <th>결과 대기</th>
            <th>재연결</th>
            <th>임대 갱신</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="row in deployments" :key="row.deploymentId">
            <td>{{ row.label || row.deploymentId }}</td>
            <td>{{ ms(metricsOf(row)?.commandToFirstEventP50Ms) }} / {{ ms(metricsOf(row)?.commandToFirstEventP95Ms) }}</td>
            <td>{{ metricsOf(row)?.pollRequestsPerMinute ?? 0 }}</td>
            <td>{{ metricsOf(row)?.outboxPendingItems ?? 0 }}건 · {{ metricsOf(row)?.outboxPendingBytes ?? 0 }}B</td>
            <td>{{ metricsOf(row)?.acksPending ?? 0 }}건</td>
            <td>{{ reconnectLabel(row) }}</td>
            <td>{{ metricsOf(row)?.leaseRenewOk ?? 0 }} / 실패 {{ metricsOf(row)?.leaseRenewFail ?? 0 }}</td>
          </tr>
        </tbody>
      </table>
      <p class="inline">
        <button type="button" @click="copyMetrics">복사</button>
        <em v-if="metricsCopied" class="ok">복사됨</em>
      </p>
      <p class="note">
        복사는 위 표 전체를 JSON 으로 클립보드에 넣습니다. 오류를 신고할 때 그대로 붙여 넣으세요 —
        담기는 값은 <strong>서버 주소와 숫자뿐</strong>이고 대화·명령·파일 내용은 들어가지 않습니다.
      </p>
    </section>

    <section v-show="section === 'update'">
      <h2 class="card-title"><svg class="ico" viewBox="0 0 24 24" aria-hidden="true" v-html="SECTION_ICONS.update"></svg>업데이트</h2>
      <dl class="facts">
        <dt>앱 버전</dt>
        <dd>{{ updateStatus?.appVersion ?? settings?.appVersion ?? '—' }}</dd>
        <dt>빌드</dt>
        <dd class="mono">{{ settings?.buildId ?? '—' }}</dd>
        <dt>화면 빌드</dt>
        <dd>
          {{ updateStatus?.uiBuild ?? '—' }}
          · {{ updateStatus?.uiDownloaded ? '내려받은 화면' : '앱에 내장된 화면' }}
        </dd>
      </dl>
      <p class="inline update-check">
        <button type="button" :disabled="updateBusy" @click="checkUpdates">
          {{ updateStatus?.checking ? '확인 중…' : '업데이트 확인' }}
        </button>
        <em v-if="updateStatus?.checkedAt" class="refreshed">
          {{ new Date(updateStatus.checkedAt).toLocaleString() }} 확인
        </em>
      </p>
      <div class="update-row">
        <div>
          <h3>앱 업데이트</h3>
          <p class="note">{{ appUpdateLabel }}</p>
          <p v-if="updateStatus?.app.state === 'available' && updateStatus.app.notes" class="release-note-text">
            {{ updateStatus.app.notes }}
          </p>
        </div>
        <button
          v-if="updateStatus?.app.state === 'available'"
          type="submit"
          :disabled="updateBusy"
          @click="installAppUpdate"
        >설치하고 다시 시작</button>
      </div>
      <div class="update-row">
        <div>
          <h3>화면 업데이트</h3>
          <p class="note">{{ uiUpdateLabel }}</p>
        </div>
        <button
          v-if="updateStatus?.ui.state === 'ready'"
          type="submit"
          :disabled="updateBusy"
          @click="restartForUiUpdate"
        >다시 시작해 적용</button>
      </div>
      <p v-if="updateError" class="banner danger">{{ updateError.message }}</p>
      <div class="field">
        <span>업데이트 주소</span>
        <span class="inline">
          <input
            v-model="updateAddress"
            class="update-address"
            type="text"
            placeholder="https://issue.example.com/upload/downloads"
            @input="updateAddressSaved = false"
          />
          <button type="button" @click="saveUpdateAddress">저장</button>
          <em v-if="updateAddressSaved" class="ok">저장됨</em>
        </span>
        <small class="dim">앱을 직접 배포하는 조직만 입력합니다. 비워 두면 기본 위치(GitHub)에서 받습니다.</small>
        <small v-if="updateAddressError" class="error">{{ updateAddressError.message }}</small>
      </div>
      <p class="note">
        시작할 때와 6시간마다 자동으로 확인하고, 메뉴의 “업데이트 확인”으로 바로 확인할 수도 있습니다.
        화면 업데이트는 앱을 다시 설치하지 않고 받으며 다음에 앱을 시작할 때 적용됩니다.
      </p>
    </section>

    <div v-if="confirmation" class="dlg-overlay" @click.self="answerConfirm(false)" @keydown.esc="answerConfirm(false)">
      <!-- tabindex: a click on the text must keep focus in here, or Esc would stop reaching the overlay. -->
      <div class="dlg" role="dialog" aria-modal="true" aria-labelledby="confirm-title" tabindex="-1">
        <h2 id="confirm-title">{{ confirmation.title }}</h2>
        <p class="note dlg-message">{{ confirmation.message }}</p>
        <div class="actions">
          <button ref="confirmCancel" type="button" @click="answerConfirm(false)">취소</button>
          <button type="submit" @click="answerConfirm(true)">{{ confirmation.confirmLabel }}</button>
        </div>
      </div>
    </div>

    <!-- The revocation dialog (RLY-5-84). In this window rather than in a second one: the button
         that opens it is here, and a separate app window is what made a revocation look like a
         pairing approval. -->
    <div v-if="revokeTarget" class="dlg-overlay" @click.self="revokeTarget = null">
      <div class="dlg" role="dialog" aria-modal="true" aria-labelledby="revoke-title">
        <h2 id="revoke-title">이 브라우저의 연결을 회수할까요?</h2>
        <dl class="facts">
          <dt>서버</dt>
          <dd class="mono">{{ revokeTarget.deploymentId }}</dd>
          <dt>브라우저 키</dt>
          <dd class="mono">{{ revokeTarget.browserKeyId }}</dd>
        </dl>
        <p class="note">
          회수하면 이 브라우저의 세션이 즉시 끊기고 새 연결·명령이 거부됩니다. 공유 중인 대화의
          기록 키 세대를 교체하므로, 이후 올라가는 내용은 이 브라우저에서 열리지 않습니다.
        </p>
        <p class="banner danger">이미 내려받은 내용과 이전 키는 회수할 수 없습니다.</p>
        <div class="actions">
          <button type="button" @click="revokeTarget = null">취소</button>
          <button type="submit" @click="revokeBrowser(revokeTarget)">회수</button>
        </div>
      </div>
    </div>

    <!-- The one open switch hint. Out here rather than beside its "?" so no card clips it, and
         fixed to the window so it can be kept inside the window's edges. Screen readers get the same
         text from the hidden span the switch and the button point at, so this copy is hidden. -->
    <div
      v-if="hint"
      ref="hintBox"
      class="hint-pop"
      :class="{ above: hintPos.above, placed: hintPos.placed }"
      aria-hidden="true"
      :style="{ left: `${hintPos.left}px`, top: `${hintPos.top}px`, '--hint-arrow': `${hintPos.arrow}px` }"
    >{{ hint.text }}</div>
  </main>
  </div>
</template>
