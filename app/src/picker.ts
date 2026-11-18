// Ported from desktop/shim/index.html @ 2e25a5d9
//
// The entry screen of a window. No web app is bundled: the user picks a server, and connect_server
// points this webview at it. The address list lives on disk (servers.json) via IPC, so it survives
// logout — which wipes the server origin's storage. Text follows the OS/webview language, matching
// the native menu bar.
//
// Unlike the original there is no account list: that came from the old desktop's saved logins, which
// this app does not read. A server always leads to its login screen from here.

import { invoke } from '@tauri-apps/api/core'
import './theme.css'
import './base.css'
import './picker.css'

interface ServerEntry {
  url: string
  lastUsedAt: number
  /** Connected to in this app. False for an address inherited from the previous app's list. */
  confirmed: boolean
  /** The name to show instead of the address (IST-86-5: the Standalone server). */
  label?: string
  /** The app's own Standalone server. Shown on its own card, not in the list. */
  standalone?: boolean
}

/** `standalone::commands::card_state`: what the 내 컴퓨터 card says and offers. */
type CardState = 'notInstalled' | 'installing' | 'deleting' | 'setup' | 'starting' | 'stopping' | 'running' | 'stopped' | 'error'

// Same reasoning as the settings window (`main.ts`): this app is connected to several servers at
// once, so there is no organisation whose theme it should follow, and it tracks the OS instead.
const dark = window.matchMedia('(prefers-color-scheme: dark)')
const applyTheme = () => {
  document.documentElement.dataset.theme = dark.matches ? 'dark' : 'light'
}
applyTheme()
dark.addEventListener('change', applyTheme)

const KO = (navigator.language || '').toLowerCase().startsWith('ko')
const tr = (ko: string, en: string) => (KO ? ko : en)
const element = <T extends HTMLElement>(id: string) => document.getElementById(id) as T

const $url = element<HTMLInputElement>('url')
const $submit = element<HTMLButtonElement>('submit')
const $error = element('error')
const $recent = element('recent')
const $list = element('list')
const $status = element('status')
const $statusText = element('status-text')
const $newBtn = element<HTMLButtonElement>('submit-new')

document.documentElement.lang = KO ? 'ko' : 'en'
element('page-title').textContent = tr('어디로 접속할까요?', 'Where would you like to connect?')
element('sub').textContent = tr(
  '이전에 사용한 서버를 고르거나 새 주소로 시작하세요.',
  'Choose a server you’ve used before, or start with a new address.',
)
element('url-label').textContent = tr('서버 주소', 'Server address')
element('recent-h').textContent = tr('이어서 접속', 'Continue where you left off')
element('recent-note').textContent = tr('최근 사용 순', 'Most recent first')
element('connect-h').textContent = tr('다른 서버 연결', 'Connect another server')
element('standalone-guide-sub').textContent = tr(
  '이 컴퓨터에만 이슈트래커 데이터가 저장됩니다.',
  'Your issue tracker data is stored only on this computer.',
)
const $guideOpen = element<HTMLButtonElement>('standalone-guide-open')
const $guideWindow = element<HTMLButtonElement>('standalone-guide-window')
const $guideManage = element<HTMLButtonElement>('standalone-guide-manage')
$guideWindow.textContent = tr('새 창', 'Window')
$guideWindow.title = tr('새 창으로 열기', 'Open in a new window')
$guideManage.textContent = tr('관리', 'Manage')
$guideManage.title = tr('단독버전 관리', 'Manage Standalone')
$guideManage.addEventListener('click', openStandalonePage)
element('helper-text').textContent = tr(
  '성공한 서버 주소는 이 기기에만 저장됩니다.',
  'Successful server addresses are saved only on this device.',
)
$newBtn.textContent = tr('새 창', 'New window')
$newBtn.title = tr('새 창으로 열기 (Cmd+Shift+N)', 'Open in a new window (Cmd+Shift+N)')
$submit.textContent = tr('접속', 'Connect')

let busy = false
// Set while a probe is in flight and cleared by the cancel button. The probe itself keeps running in
// the background — its result is simply ignored, so nothing navigates afterwards.
let cancelled = false
// macOS labels a tab with the window title, so a window that is merely one tab among several shows
// no in-page progress at all. Animating the title is what makes the wait visible from the tab bar.
// Bounces . → .. → ... → .. and repeats, so the count never jumps back to one.
const SPIN = ['.', '..', '...', '..']
const BASE_TITLE = document.title
let titleTimer: number | null = null
let spinFrame = 0

const setWindowTitle = (title: string) => {
  document.title = title
  // Tauri does not mirror document.title onto the native window, and the tab bar reads the native
  // title.
  invoke('set_window_title', { title }).catch(() => {})
}

const startTitleSpinner = () => {
  if (titleTimer) return
  const tick = () => {
    spinFrame = (spinFrame + 1) % SPIN.length
    setWindowTitle(`${tr('접속 중', 'Connecting')} ${SPIN[spinFrame]}`)
  }
  tick()
  titleTimer = window.setInterval(tick, 350)
}

const stopTitleSpinner = () => {
  if (!titleTimer) return
  clearInterval(titleTimer)
  titleTimer = null
  setWindowTitle(BASE_TITLE)
}

// `target` names the server being reached; omitted for quick local work such as removing an entry,
// where a progress line would only flicker.
const setBusy = (value: boolean, target?: string | null) => {
  busy = value
  document.body.toggleAttribute('data-busy', value)
  $url.setAttribute('aria-busy', String(value))
  for (const button of document.querySelectorAll('button')) button.disabled = value
  $submit.disabled = false
  $submit.textContent = value ? tr('취소', 'Cancel') : tr('접속', 'Connect')
  $status.classList.toggle('on', value && !!target)
  $statusText.textContent =
    value && target ? tr(`${target} 에 접속하는 중…`, `Connecting to ${target}…`) : ''
  if (value && target) startTitleSpinner()
  else stopTitleSpinner()
}

// Resolve the address before going anywhere: an unreachable server would otherwise leave a blank
// window with no way back. Returns the URL that answered, or null if cancelled.
async function probe(url: string): Promise<string | null> {
  cancelled = false
  setBusy(true, url)
  try {
    const resolved = await invoke<string>('probe_server', { url })
    $url.removeAttribute('aria-invalid')
    return cancelled ? null : resolved
  } catch (e) {
    if (!cancelled) {
      $error.textContent = String(e)
      $url.setAttribute('aria-invalid', 'true')
    }
    return null
  } finally {
    if (!cancelled) setBusy(false)
  }
}

function render(servers: ServerEntry[]) {
  $list.replaceChildren()
  // 내 컴퓨터 has its own card; this list is the remote servers.
  const remote = servers.filter((server) => !server.standalone)
  $recent.hidden = remote.length === 0
  for (const server of remote) {
    const li = document.createElement('li')
    li.className = 'entry'
    const head = document.createElement('div')
    head.className = 'head'

    const pick = document.createElement('button')
    pick.type = 'button'
    pick.className = 'pick'
    pick.title = server.url
    const mark = document.createElement('span')
    mark.className = 'server-mark'
    mark.setAttribute('aria-hidden', 'true')
    mark.textContent = 'S'
    const text = document.createElement('span')
    text.className = 'server-text'
    const address = document.createElement('span')
    address.className = 'server-address'
    address.textContent = server.label || server.url
    text.append(address)
    if (server.label) {
      const note = document.createElement('span')
      note.className = 'server-note'
      note.textContent = server.url
      text.append(note)
    } else if (!server.confirmed) {
      const note = document.createElement('span')
      note.className = 'server-note'
      note.textContent = tr('이전 앱에서 가져온 주소', 'Imported from the previous app')
      text.append(note)
    }
    const arrow = document.createElement('span')
    arrow.className = 'server-arrow'
    arrow.setAttribute('aria-hidden', 'true')
    arrow.textContent = '›'
    pick.append(mark, text, arrow)
    pick.addEventListener('click', () => connect(server.url))

    const newwin = document.createElement('button')
    newwin.type = 'button'
    newwin.className = 'newwin'
    newwin.textContent = tr('새 창', 'Window')
    newwin.title = tr('새 창으로 열기', 'Open in a new window')
    newwin.setAttribute('aria-label', `${server.url} ${newwin.title}`)
    newwin.addEventListener('click', () => openInNewWindow(server.url))

    const del = document.createElement('button')
    del.type = 'button'
    del.className = 'del'
    del.textContent = '×'
    del.title = tr('목록에서 삭제', 'Remove from list')
    del.setAttribute('aria-label', `${server.url} ${del.title}`)
    del.addEventListener('click', async () => {
      setBusy(true)
      try {
        render(await invoke<ServerEntry[]>('remove_server', { url: server.url }))
      } catch (e) {
        $error.textContent = String(e)
      } finally {
        setBusy(false)
      }
    })

    head.append(pick, newwin, del)
    li.append(head)
    $list.append(li)
  }
}

async function connect(url: string) {
  if (busy) {
    cancel()
    return
  }
  $error.textContent = ''
  $url.removeAttribute('aria-invalid')
  const resolved = await probe(url)
  if (!resolved) return
  // probe clears the state on its way out; restore it so the window does not look idle during the
  // navigation that follows.
  setBusy(true, resolved)
  try {
    // On success the webview navigates away, so nothing after this runs.
    await invoke('connect_server', { url: resolved })
  } catch (e) {
    $error.textContent = String(e)
    setBusy(false)
  }
}

function cancel() {
  cancelled = true
  setBusy(false)
  $error.textContent = tr('접속을 취소했습니다.', 'Connection cancelled.')
}

// Opening in a new window leaves this one where it is, which is how two servers stay open at the
// same time. The new window shows the picker until connect_server resolves.
async function openInNewWindow(url: string) {
  if (busy) {
    cancel()
    return
  }
  $error.textContent = ''
  const resolved = url ? await probe(url) : null
  if (url && !resolved) return
  setBusy(true, resolved)
  try {
    // tabbed:false — this button is explicitly "new window"; Cmd+T in the File menu is what opens a
    // tab.
    await invoke('open_server_window', { url: resolved, tabbed: false })
  } catch (e) {
    $error.textContent = String(e)
  } finally {
    setBusy(false)
  }
}

element('form').addEventListener('submit', (event) => {
  event.preventDefault()
  connect($url.value)
})
$newBtn.addEventListener('click', () => openInNewWindow($url.value))

async function boot() {
  try {
    // Connecting would be refused anyway. This says why before anyone tries.
    const filterError = await invoke<string | null>('content_filter_error')
    if (filterError) $error.textContent = filterError
    // Shown here because Windows has no application menu to hold an About box.
    invoke<string>('app_version')
      .then((version) => {
        element('version').textContent = `v${version}`
      })
      .catch(() => {
        /* cosmetic */
      })
    await refresh()
    // Prefill the most recent address so signing back in is just Enter. Only one the user has
    // connected to here: an address imported from the previous app takes a deliberate pick from the
    // list, or Enter out of habit would confirm whatever that list had on top.
    const prefill = await invoke<string | null>('server_to_prefill')
    if (prefill) {
      $url.value = prefill
      $url.select()
    }
  } catch (e) {
    $error.textContent = String(e)
  }
}

function openStandalonePage() {
  invoke('open_standalone_page').catch((e) => {
    $error.textContent = String(e)
  })
}

// The card follows the server, whose state changes with nobody touching this page.
const SETTLING: CardState[] = ['installing', 'starting', 'stopping']
let cardTimer: number | undefined

function renderCard(state: CardState, entry: ServerEntry | undefined) {
  const installed = state !== 'notInstalled'
  element('standalone-guide-h').textContent = installed
    ? entry?.label || tr('내 컴퓨터', 'My Computer')
    : tr('서버 없이 이 컴퓨터에서 바로 쓰기', 'Use it right on this computer, with no server')

  const status: Partial<Record<CardState, string>> = {
    installing: tr('설치하는 중…', 'Installing…'),
    deleting: tr('삭제하는 중…', 'Deleting…'),
    setup: tr('설정이 필요합니다', 'Setup needed'),
    starting: tr('시작하는 중…', 'Starting…'),
    stopping: tr('정지하는 중…', 'Stopping…'),
    stopped: tr('정지됨', 'Stopped'),
    error: tr('시작하지 못했습니다', 'Could not start'),
  }
  element('standalone-guide-status').textContent = status[state] ?? ''

  // What the main button does. Starting goes through `connect` like the entry always has: its
  // probe brings the server up, and then the window goes there.
  const action: [string, () => void] | null =
    state === 'notInstalled'
      ? [tr('단독버전 설치', 'Install Standalone'), openStandalonePage]
      : state === 'setup'
        ? [tr('설정하기', 'Set up'), openStandalonePage]
        : entry && state === 'running'
          ? [tr('열기', 'Open'), () => void connect(entry.url)]
          : entry && state === 'stopped'
            ? [tr('시작', 'Start'), () => void connect(entry.url)]
            : entry && state === 'error'
              ? [tr('다시 시작', 'Restart'), () => void connect(entry.url)]
              : null
  $guideOpen.hidden = !action
  if (action) {
    $guideOpen.textContent = action[0]
    $guideOpen.onclick = action[1]
  }

  const canOpen = !!entry && ['running', 'stopped', 'error'].includes(state)
  $guideWindow.hidden = !canOpen
  $guideWindow.onclick = entry ? () => void openInNewWindow(entry.url) : null
  $guideManage.hidden = !installed
  element('standalone-guide').hidden = false
}

async function refresh() {
  window.clearTimeout(cardTimer)
  const [servers, state] = await Promise.all([
    invoke<ServerEntry[]>('list_servers'),
    invoke<CardState>('standalone_card_state'),
  ])
  render(servers)
  const entry = servers.find((server) => server.standalone)
  renderCard(state, entry)
  // `running` with no entry is the moment between the server coming up and its entry being filed.
  if (SETTLING.includes(state) || (state === 'running' && !entry)) {
    cardTimer = window.setTimeout(refreshWhenIdle, 1500)
  }
}

function refreshWhenIdle() {
  if (busy) {
    cardTimer = window.setTimeout(refreshWhenIdle, 1500)
    return
  }
  refresh().catch(() => {
    /* the page on screen stays */
  })
}

// Installing happens on the 단독버전 page, so the card has to notice when this window is back.
window.addEventListener('focus', () => {
  if (!busy) refreshWhenIdle()
})

// Before `boot`, which can navigate this window away to a server. Everything above has run, so a
// bundle whose page does not start never gets here (`ui_update`).
void invoke('ui_booted').catch(() => {})
void boot()
