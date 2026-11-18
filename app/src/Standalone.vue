<script setup lang="ts">
// The 단독버전 page (IST-86-5): install and update, the server's state, and what changed.
//
// Polled while it is open, like the logs: the install's progress and a server crashing are both
// things this screen follows rather than asks for.
//
// Also the settings window's 단독버전 card once the package is installed (`embedded`), where the
// window already has a header and there is no picker to go back to. Both copies can be open at once;
// what they show is the app's, read from it on every tick.

import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { asIpcError } from './api'
import {
  standaloneCancelInstall,
  standaloneCheckUpdate,
  standaloneInstall,
  standaloneInstallLatest,
  standaloneOpenServer,
  standaloneRevealData,
  standaloneStart,
  standaloneStatus,
  standaloneStop,
  standaloneDeleteData,
  standaloneDeletePackage,
  type StandaloneNote,
  type StandaloneView,
} from './standaloneApi'

defineProps<{ embedded?: boolean }>()
/** Every view read from the app, so the settings window can drop its entry once the package is gone. */
const emit = defineEmits<{ view: [StandaloneView] }>()

const KO = (navigator.language || '').toLowerCase().startsWith('ko')
const tr = (ko: string, en: string) => (KO ? ko : en)

const standalone = ref<StandaloneView | null>(null)
const checking = ref(false)
const packagePath = ref('')
const standaloneError = ref('')
const standaloneBusy = ref(false)
/** Which deletion is being confirmed. Separate actions, because one of them cannot be undone. */
const deleting = ref<'data' | 'package' | null>(null)
let standaloneTimer: number | undefined

watch(standalone, (view) => {
  if (view) emit('view', view)
})

const INSTALL_ERROR: Record<string, [string, string]> = {
  MANIFEST_UNREADABLE: ['패키지 정보(.json)를 읽을 수 없습니다.', 'The package information (.json) cannot be read.'],
  NOT_A_PACKAGE: ['단독버전 패키지가 아닙니다.', 'This is not a Standalone package.'],
  WRONG_PLATFORM: ['이 컴퓨터용 패키지가 아닙니다.', 'This package is for a different computer.'],
  CONTRACT_UNSUPPORTED: ['이 앱에서 실행할 수 없는 패키지입니다. 앱을 업데이트하세요.', 'This app cannot run this package. Update the app.'],
  APP_VERSION_UNSUPPORTED: ['이 앱 버전에서 쓸 수 없는 패키지입니다. 앱을 업데이트하세요.', 'This package needs a different app version. Update the app.'],
  CHECKSUM_MISMATCH: ['패키지가 손상되었거나 변조되었습니다.', 'The package is damaged or has been altered.'],
  SIZE_MISMATCH: ['패키지 크기가 맞지 않습니다.', 'The package size does not match.'],
  NO_SPACE: ['디스크 공간이 부족합니다.', 'Not enough disk space.'],
  NO_RELEASE: ['아직 배포된 패키지가 없습니다.', 'No package has been published yet.'],
  OFFLINE: ['인터넷에 연결할 수 없습니다. 연결을 확인하고 다시 시도하세요.', 'Cannot reach the internet. Check your connection and try again.'],
  SIGNATURE_MISSING: ['패키지에 서명이 없어 설치하지 않았습니다.', 'The package is not signed, so it was not installed.'],
  SIGNATURE_INVALID: ['패키지 서명을 확인할 수 없어 설치하지 않았습니다.', 'The package signature could not be verified, so it was not installed.'],
  TOO_LARGE: ['패키지가 허용된 크기보다 커서 내려받기를 멈췄습니다.', 'The package is larger than allowed, so the download was stopped.'],
  REDIRECT_REFUSED: ['허용되지 않은 주소로 연결되어 내려받기를 멈췄습니다.', 'The download was redirected to a host that is not allowed, so it was stopped.'],
  DOWNGRADE: ['설치된 버전보다 오래된 패키지는 설치하지 않습니다.', 'A package older than the installed version is not installed.'],
  CANCELLED: ['내려받기를 취소했습니다.', 'The download was cancelled.'],
}

const standaloneFailure = computed(() => {
  const status = standalone.value?.status
  return status?.state === 'failed' || status?.state === 'crashed' ? status.message : ''
})

// One state at a time decides the page: the main card's state line and what it offers.
type Phase = 'notInstalled' | 'installing' | 'deleting' | 'starting' | 'stopping' | 'running' | 'stopped' | 'error'

const phase = computed<Phase | null>(() => {
  const view = standalone.value
  if (!view) return null
  if (view.deleting) return 'deleting'
  if (view.installing) return 'installing'
  if (!view.installed) return 'notInstalled'
  if (view.status.state === 'starting') return 'starting'
  if (view.status.state === 'stopping') return 'stopping'
  if (view.status.state === 'running') return 'running'
  if (view.status.state === 'failed' || view.status.state === 'crashed') return 'error'
  return 'stopped'
})

// What the server says it is doing, in the order `standalone/server/start.js` runs them.
const START_STAGE: Record<string, [string, string]> = {
  'data-init': ['데이터 준비 중…', 'Preparing data…'],
  'data-check': ['데이터 확인 중…', 'Checking the data…'],
  listen: ['서버 시작 중…', 'Starting the server…'],
}

// Package 0.1.0 reports no stage, and a newer one may report one this page has no words for.
const startingText = computed(() => {
  const status = standalone.value?.status
  const known = status?.state === 'starting' && status.stage ? START_STAGE[status.stage] : undefined
  return known ? tr(known[0], known[1]) : tr('처음 시작할 때는 조금 더 걸립니다.', 'The first start takes a little longer.')
})

type Tone = 'neutral' | 'info' | 'warning' | 'success' | 'danger'
interface Head {
  title: string
  detail?: string
  tone: Tone
  /** Something is under way, so the indicator moves. */
  busy?: boolean
  /** The detail is an address. */
  mono?: boolean
}

// The state line at the top of the main card.
const head = computed<Head | null>(() => {
  const view = standalone.value
  switch (phase.value) {
    case 'notInstalled':
      return { title: tr('이 컴퓨터에 설치되어 있지 않습니다', 'Not installed on this computer'), detail: installOffer.value, tone: 'neutral' }
    case 'installing':
      return { title: installingText.value, tone: 'info', busy: true }
    case 'deleting':
      return { title: tr('삭제하는 중…', 'Deleting…'), tone: 'info', busy: true }
    case 'starting':
      return { title: tr('시작하는 중…', 'Starting…'), detail: startingText.value, tone: 'info', busy: true }
    case 'stopping':
      return { title: tr('정지하는 중…', 'Stopping…'), tone: 'info', busy: true }
    case 'running':
      return {
        title: tr('내 컴퓨터에서 실행 중입니다', 'Running on this computer'),
        detail: view?.status.state === 'running' ? view.status.origin : undefined,
        tone: 'success',
        mono: true,
      }
    case 'error':
      return {
        title: view?.status.state === 'crashed' ? tr('서버가 예기치 않게 종료되었습니다', 'The server stopped unexpectedly') : tr('서버를 시작하지 못했습니다', 'The server could not start'),
        tone: 'danger',
      }
    case 'stopped':
      return { title: tr('정지되어 있습니다', 'Stopped'), tone: 'neutral' }
    default:
      return null
  }
})

const backToPicker = () => {
  // An install or a start carries on in the app, and this page shows it again when opened.
  window.location.href = 'picker.html'
}

async function pollStandalone() {
  try {
    standalone.value = await standaloneStatus()
  } catch (e) {
    standaloneError.value = asIpcError(e).message
  }
}

// An install or deletion started before the page was left answers here rather than to the press.
const lastFailureText = computed(() => {
  const failure = standalone.value?.lastFailure
  if (!failure) return ''
  const known = INSTALL_ERROR[failure.code]
  return known ? tr(known[0], known[1]) : failure.detail
})

// What the app is doing outranks what this page remembers: it may have been left and reopened.
const actionsBlocked = computed(() => standaloneBusy.value || !!standalone.value?.installing || !!standalone.value?.deleting)

function showStandaloneError(e: unknown) {
  const error = asIpcError(e)
  const known = INSTALL_ERROR[error.code]
  standaloneError.value = known ? tr(known[0], known[1]) : error.message
}

async function runStandalone(action: () => Promise<StandaloneView>) {
  standaloneError.value = ''
  standaloneBusy.value = true
  try {
    standalone.value = await action()
  } catch (e) {
    showStandaloneError(e)
  } finally {
    standaloneBusy.value = false
    await pollStandalone()
  }
}

const installStandalone = () => runStandalone(() => standaloneInstall(packagePath.value))
const installLatestStandalone = () => runStandalone(standaloneInstallLatest)
const cancelStandaloneInstall = () => {
  void standaloneCancelInstall()
}
const startStandalone = () => runStandalone(standaloneStart)
const stopStandalone = () => runStandalone(standaloneStop)

function confirmDelete() {
  const action = deleting.value === 'data' ? standaloneDeleteData : standaloneDeletePackage
  deleting.value = null
  runStandalone(action)
}

const installPercent = computed(() => {
  const progress = standalone.value?.progress
  return progress && progress.total > 0 ? Math.min(100, Math.round((progress.done / progress.total) * 100)) : 0
})

// ---------- 버전과 변경 사항 ----------

async function checkRelease(force: boolean) {
  checking.value = true
  try {
    const view = await standaloneCheckUpdate(force)
    if (!standaloneBusy.value) standalone.value = view
  } catch {
    /* the state line already says it could not find out */
  } finally {
    checking.value = false
  }
}

const release = computed(() => standalone.value?.release ?? null)

const releaseStateText = computed(() => {
  const r = release.value
  if (!r) return ''
  switch (r.state) {
    case 'latest':
      return tr('최신 버전입니다', 'You have the latest version')
    case 'update':
      return tr(`새 버전 ${r.latestVersion}`, `New version ${r.latestVersion}`)
    case 'available':
      return tr(`설치할 수 있는 버전 ${r.latestVersion}`, `Version ${r.latestVersion} is available`)
    case 'noRelease':
      return tr('아직 배포된 패키지가 없습니다', 'No package has been published yet')
    case 'unknown':
      return tr('확인할 수 없습니다', 'Could not check')
    default:
      return tr('확인하는 중…', 'Checking…')
  }
})

const noteText = (note: StandaloneNote) => (KO ? note.ko || note.en : note.en || note.ko)

// The latest entry leads; older ones wait behind a button so the page stays short.
const showAllNotes = ref(false)
const notesShown = computed(() => (showAllNotes.value ? release.value?.notes ?? [] : release.value?.notes.slice(0, 1) ?? []))
const notesHidden = computed(() => (release.value?.notes.length ?? 0) - notesShown.value.length)

const downloadSizeText = computed(() => {
  const bytes = release.value?.downloadSize
  return bytes ? `${(bytes / 1_048_576).toFixed(1)} MB` : ''
})

const installOffer = computed(() => {
  const r = release.value
  if (r?.state === 'available' && !r.compatible) {
    return tr('이 앱 버전에서는 설치할 수 없습니다. 앱을 업데이트하세요.', 'This version of the app cannot install it. Update the app.')
  }
  if (r?.state !== 'available') return releaseStateText.value
  const version = tr(`버전 ${r.latestVersion}`, `Version ${r.latestVersion}`)
  return downloadSizeText.value ? `${version} · ${downloadSizeText.value}` : version
})

const installingText = computed(() => {
  switch (standalone.value?.progress?.phase) {
    case 'unpacking':
      return tr('압축을 푸는 중…', 'Unpacking…')
    case 'downloading':
      return tr('내려받는 중…', 'Downloading…')
    default:
      return tr('패키지를 확인하는 중…', 'Verifying the package…')
  }
})

async function openServer() {
  if (standaloneBusy.value) return
  standaloneError.value = ''
  standaloneBusy.value = true
  try {
    await standaloneOpenServer()
  } catch (e) {
    showStandaloneError(e)
  } finally {
    standaloneBusy.value = false
  }
}

async function revealData() {
  standaloneError.value = ''
  try {
    await standaloneRevealData()
  } catch (e) {
    showStandaloneError(e)
  }
}

onMounted(async () => {
  await pollStandalone()
  void checkRelease(false)
  standaloneTimer = window.setInterval(() => {
    if (document.visibilityState === 'visible') void pollStandalone()
  }, 1000)
  // The window coming back to the front: the release may have moved on while it was elsewhere.
  window.addEventListener('focus', onFocus)
})

const onFocus = () => void checkRelease(false)

onUnmounted(() => {
  window.clearInterval(standaloneTimer)
  window.removeEventListener('focus', onFocus)
})
</script>

<template>
  <component :is="embedded ? 'div' : 'main'" :class="embedded ? 'sa-embedded' : 'wrap'">
    <button v-if="!embedded" type="button" class="sa-back" @click="backToPicker">← {{ tr('돌아가기', 'Back') }}</button>
    <header v-if="!embedded">
      <div>
        <h1>{{ tr('단독버전', 'Standalone') }}</h1>
        <p class="ver">{{ tr('데이터는 이 컴퓨터에만 저장됩니다.', 'Your data is stored only on this computer.') }}</p>
      </div>
    </header>

    <template v-if="standalone && release">
      <div v-if="release.state === 'update' && phase !== 'installing' && phase !== 'deleting'" class="sa-update">
        <span>
          <strong>{{ tr(`새 버전 ${release.latestVersion}`, `New version ${release.latestVersion}`) }}</strong>
          <span v-if="!release.compatible" class="sa-update-note">
            {{ tr('앱을 업데이트해야 쓸 수 있습니다.', 'Needs a newer app. Update the app first.') }}
          </span>
        </span>
        <button
          v-if="release.compatible"
          type="submit"
          :disabled="standaloneBusy"
          @click="installLatestStandalone"
        >
          {{ tr('업데이트', 'Update') }}
        </button>
      </div>

      <section class="sa-main sa-stack">
        <div v-if="head" class="sa-head">
          <span class="sa-indicator" :class="[`sa-tone-${head.tone}`, { 'sa-indicator-busy': head.busy }]" aria-hidden="true"></span>
          <div class="sa-head-text">
            <h2>{{ head.title }}</h2>
            <p v-if="head.detail" class="sa-head-detail" :class="{ 'sa-mono': head.mono }" :aria-live="phase === 'starting' ? 'polite' : undefined">{{ head.detail }}</p>
          </div>

          <p v-if="phase === 'notInstalled' && release.state === 'available' && release.compatible" class="sa-actions">
            <button type="submit" :disabled="standaloneBusy" @click="installLatestStandalone">
              {{ tr('최신 버전 받기', 'Get the latest version') }}
            </button>
          </p>
          <p v-else-if="phase === 'notInstalled' && release.state !== 'available' && release.state !== 'notChecked'" class="sa-actions">
            <button type="button" :disabled="checking" @click="checkRelease(true)">
              {{ checking ? tr('확인하는 중…', 'Checking…') : tr('다시 확인', 'Check again') }}
            </button>
          </p>
          <p v-else-if="phase === 'installing' && standalone.progress?.phase === 'downloading'" class="sa-actions">
            <button type="button" @click="cancelStandaloneInstall">{{ tr('취소', 'Cancel') }}</button>
          </p>
          <p v-else-if="phase === 'running'" class="sa-actions">
            <button type="submit" :disabled="standaloneBusy" @click="openServer">{{ tr('내 컴퓨터 열기', 'Open My Computer') }}</button>
            <button type="button" :disabled="standaloneBusy" @click="stopStandalone">{{ tr('정지', 'Stop') }}</button>
          </p>
          <p v-else-if="phase === 'error'" class="sa-actions">
            <button type="submit" :disabled="standaloneBusy" @click="startStandalone">{{ tr('다시 시작', 'Restart') }}</button>
          </p>
          <p v-else-if="phase === 'stopped'" class="sa-actions">
            <button type="submit" :disabled="standaloneBusy" @click="startStandalone">{{ tr('시작', 'Start') }}</button>
          </p>
        </div>

        <p v-if="phase === 'notInstalled' && standalone.dataExists" class="sa-text">
          {{ tr('이전 데이터가 남아 있습니다. 설치하면 그대로 이어서 씁니다.', 'Your previous data is still here. Install to pick up where you left off.') }}
        </p>

        <div v-if="phase === 'installing'" class="sa-progress">
          <progress :value="installPercent" max="100"></progress>
          <span class="sa-meta">{{ installPercent }}%</span>
        </div>

        <p v-if="phase === 'error' && standaloneFailure" class="banner danger sa-address">{{ standaloneFailure }}</p>

        <p v-if="standaloneError || lastFailureText" class="banner danger">{{ standaloneError || lastFailureText }}</p>
      </section>

      <!-- With nothing installed and no release known, the main card has already said all of this. -->
      <section v-if="standalone.installed || release.latestVersion">
        <h2>{{ tr('버전', 'Version') }}</h2>
        <div class="sa-versions">
          <dl class="facts">
            <dt>{{ tr('설치된 버전', 'Installed') }}</dt>
            <dd>{{ standalone.version ?? '—' }}</dd>
            <dt>{{ tr('최신 버전', 'Latest') }}</dt>
            <dd>{{ release.latestVersion ?? '—' }}</dd>
          </dl>
          <p class="sa-check">
            <span class="sa-meta">{{ releaseStateText }}</span>
            <button type="button" :disabled="checking" @click="checkRelease(true)">
              {{ checking ? tr('확인하는 중…', 'Checking…') : tr('다시 확인', 'Check again') }}
            </button>
          </p>
        </div>
        <template v-if="release.notes.length">
          <h3 class="sa-notes-title">{{ tr('변경 사항', 'What changed') }}</h3>
          <div v-for="note in notesShown" :key="note.version" class="release-note">
            <h4>{{ note.version }}</h4>
            <!-- Plain text on purpose: the manifest is unsigned. -->
            <p class="release-note-text">{{ noteText(note) }}</p>
          </div>
          <button v-if="notesHidden > 0" type="button" @click="showAllNotes = true">
            {{ tr(`이전 변경 사항 ${notesHidden}개 더 보기`, `Show ${notesHidden} earlier`) }}
          </button>
        </template>
      </section>

      <details v-if="standalone.installed || standalone.dataExists || standalone.localInstall" class="sa-manage">
        <summary>{{ tr('관리', 'Manage') }}</summary>

        <div class="sa-row">
          <div class="sa-row-text">
            <strong>{{ tr('데이터 폴더', 'Data folder') }}</strong>
            <span class="sa-meta sa-mono sa-address">{{ standalone.dataDir }}</span>
          </div>
          <button type="button" :disabled="!standalone.dataExists" @click="revealData">
            {{ tr('폴더 열기', 'Show folder') }}
          </button>
        </div>

        <div v-if="standalone.installed" class="sa-row">
          <div class="sa-row-text">
            <strong>{{ tr('다시 설치', 'Reinstall') }}</strong>
            <span class="sa-meta">{{ tr('데이터는 그대로 두고 패키지를 새로 받습니다.', 'Downloads the package again and keeps your data.') }}</span>
          </div>
          <button type="button" :disabled="actionsBlocked" @click="installLatestStandalone">
            {{ tr('다시 설치', 'Reinstall') }}
          </button>
        </div>

        <!-- Debug builds only: a local file has no signature to check. -->
        <div v-if="standalone.localInstall" class="sa-row sa-row-stack">
          <div class="sa-row-text">
            <strong>{{ tr('패키지 파일로 설치', 'Install from a package file') }}</strong>
            <span class="sa-meta">{{ tr('개발 빌드에서만 보입니다.', 'Only in development builds.') }}</span>
          </div>
          <div class="add">
            <input
              v-model="packagePath"
              type="text"
              :placeholder="tr('패키지 파일 경로 (.tar.xz)', 'Package file path (.tar.xz)')"
              :disabled="actionsBlocked"
            />
            <button type="button" :disabled="actionsBlocked || !packagePath.trim()" @click="installStandalone">
              {{ tr('설치', 'Install') }}
            </button>
          </div>
        </div>

        <div class="sa-row">
          <div class="sa-row-text">
            <strong>{{ tr('데이터 삭제(초기화)', 'Delete data (reset)') }}</strong>
            <span class="sa-meta">{{ tr('저장된 데이터와 첨부파일을 모두 지웁니다. 되돌릴 수 없습니다.', 'Erases all stored data and attachments. This cannot be undone.') }}</span>
          </div>
          <button
            type="button"
            class="sa-danger"
            :disabled="actionsBlocked || !standalone.dataExists"
            @click="deleting = 'data'"
          >
            {{ tr('데이터 삭제', 'Delete data') }}
          </button>
        </div>

        <div class="sa-row">
          <div class="sa-row-text">
            <strong>{{ tr('패키지 삭제', 'Delete package') }}</strong>
            <span class="sa-meta">{{ tr('서버 프로그램만 지웁니다. 데이터는 남습니다.', 'Removes only the server program. Your data stays.') }}</span>
          </div>
          <button
            type="button"
            class="sa-danger"
            :disabled="actionsBlocked || !standalone.installed"
            @click="deleting = 'package'"
          >
            {{ tr('패키지 삭제', 'Delete package') }}
          </button>
        </div>
      </details>
    </template>

    <div v-if="deleting === 'data'" class="dlg-overlay" @click.self="deleting = null">
      <div class="dlg" role="dialog" aria-modal="true" aria-labelledby="delete-data-title">
        <h2 id="delete-data-title">{{ tr('데이터를 삭제하고 초기화할까요?', 'Delete the data and reset?') }}</h2>
        <p class="note">
          {{
            tr(
              '삭제되는 것: 데이터·첨부파일·로그가 든 데이터 폴더 전체, 서버 목록의 “내 컴퓨터”, 저장된 탭, 이 컴퓨터의 에이전트 연결.',
              'Deleted: the whole data folder with your data, attachments and logs, “My Computer” in the server list, its saved tabs, and this computer’s agent connection.',
            )
          }}
        </p>
        <p class="note">
          {{
            tr(
              '남는 것: 설치한 패키지. 삭제한 뒤 다음 시작은 빈 데이터로 시작합니다.',
              'Kept: the installed package. The next start begins with empty data.',
            )
          }}
        </p>
        <p class="note address">{{ standalone?.dataDir }}</p>
        <p class="banner danger">{{ tr('되돌릴 수 없습니다.', 'This cannot be undone.') }}</p>
        <div class="actions">
          <button type="button" @click="deleting = null">{{ tr('취소', 'Cancel') }}</button>
          <button type="submit" @click="confirmDelete">{{ tr('데이터 삭제', 'Delete data') }}</button>
        </div>
      </div>
    </div>

    <div v-if="deleting === 'package'" class="dlg-overlay" @click.self="deleting = null">
      <div class="dlg" role="dialog" aria-modal="true" aria-labelledby="delete-package-title">
        <h2 id="delete-package-title">{{ tr('패키지를 삭제할까요?', 'Delete the package?') }}</h2>
        <p class="note">
          {{
            tr(
              '삭제되는 것: 서버 프로그램, 서버 목록의 “내 컴퓨터”, 이 컴퓨터의 에이전트 연결. 서버는 멈춥니다.',
              'Deleted: the server program, “My Computer” in the server list, and this computer’s agent connection. The server stops.',
            )
          }}
        </p>
        <p class="note">
          {{
            tr(
              '남는 것: 데이터·첨부파일이 든 데이터 폴더. 다시 설치하면 그대로 이어서 씁니다.',
              'Kept: the data folder with your data and attachments. Reinstall to pick up where you left off.',
            )
          }}
        </p>
        <div class="actions">
          <button type="button" @click="deleting = null">{{ tr('취소', 'Cancel') }}</button>
          <button type="submit" @click="confirmDelete">{{ tr('패키지 삭제', 'Delete package') }}</button>
        </div>
      </div>
    </div>
  </component>
</template>

<style scoped>
/* Theme tokens only, like the rest of this app (`base.css`). */
/* Inside the settings pane, which is already the page column: its cards keep the page's spacing. */
.sa-embedded { display: flex; flex-direction: column; gap: var(--space-5); }
button.sa-back { align-self: flex-start; height: auto; padding: 0; border: 0; background: none; color: var(--neutral-500); font-size: var(--text-sm); }
button.sa-back:hover:not(:disabled) { background: none; color: var(--neutral-900); }

section h2 { margin: 0 0 var(--space-3); padding: 0; border: 0; font-size: var(--text-md); }

/* A card whose parts are spaced by the card, so no state has its own margins to get wrong. */
.sa-stack { display: flex; flex-direction: column; gap: var(--space-4); }
.sa-stack > h2 { margin: 0; }
.sa-stack > p, .sa-stack > .banner { margin: 0; }

/* The state, what it means, and what can be done about it, on one line. At least a button tall, so
   the line does not grow when a button (취소 while downloading) comes and shrink when it goes. */
.sa-head { display: flex; align-items: center; gap: var(--space-3); min-height: var(--control-height); }
.sa-head h2 { margin: 0; line-height: 1.4; }
.sa-head-text { flex: 1 1 auto; min-width: 0; }
.sa-head-detail { margin: var(--space-1) 0 0; color: var(--neutral-500); font-size: var(--text-sm); overflow-wrap: anywhere; }
.sa-head .sa-actions { flex: 0 0 auto; }

.sa-indicator { flex: 0 0 auto; box-sizing: border-box; width: 10px; height: 10px; border-radius: var(--radius-full); background: var(--sa-tone); box-shadow: 0 0 0 3px var(--sa-ring); }
.sa-tone-neutral { --sa-tone: var(--neutral-400); --sa-ring: var(--neutral-100); }
.sa-tone-info { --sa-tone: var(--info-base); --sa-ring: var(--info-light); }
.sa-tone-warning { --sa-tone: var(--warning-base); --sa-ring: var(--warning-light); }
.sa-tone-success { --sa-tone: var(--success-base); --sa-ring: var(--success-light); }
.sa-tone-danger { --sa-tone: var(--danger-base); --sa-ring: var(--danger-light); }
.sa-indicator-busy { width: 14px; height: 14px; background: none; box-shadow: none; border: 2px solid var(--sa-ring); border-top-color: var(--sa-tone); animation: sa-spin 0.9s linear infinite; }
@keyframes sa-spin { to { transform: rotate(360deg); } }
@media (prefers-reduced-motion: reduce) { .sa-indicator-busy { animation: none; } }

.sa-update {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-4);
  padding: var(--space-3) var(--space-5);
  background: var(--info-light);
  color: var(--info-dark);
  border-radius: var(--radius-lg);
  font-size: var(--text-sm);
}

.sa-update-note { margin-inline-start: var(--space-2); }

.sa-text { color: var(--neutral-700); font-size: var(--text-sm); line-height: 1.6; }
.sa-meta { color: var(--neutral-500); font-size: var(--text-sm); }
.sa-mono { font-family: var(--font-mono); font-size: var(--text-xs); }
.sa-address { overflow-wrap: anywhere; }
.sa-actions { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); margin: 0; }
.sa-progress { display: flex; align-items: center; gap: var(--space-3); }
.sa-progress progress { flex: 1 1 auto; min-width: 0; height: 6px; appearance: none; border: 0; border-radius: var(--radius-full); overflow: hidden; background: var(--neutral-100); }
/* Chromium draws a dark track behind a light accent colour, so WebView2 is styled by hand too. */
.sa-progress progress::-webkit-progress-bar { background: var(--neutral-100); }
.sa-progress progress::-webkit-progress-value { background: var(--primary-500); }

.sa-versions { display: flex; flex-wrap: wrap; align-items: flex-end; justify-content: space-between; gap: var(--space-3) var(--space-6); }
.sa-versions .facts { margin: 0; }
.sa-check { display: flex; align-items: center; gap: var(--space-3); margin: 0; }
.sa-notes-title { margin: var(--space-5) 0 var(--space-3); font-size: var(--text-sm); }

.sa-manage {
  padding: var(--space-4) var(--space-5);
  background: var(--neutral-0);
  border: 1px solid var(--neutral-200);
  border-radius: var(--radius-lg);
}
.sa-manage summary { cursor: pointer; font-size: var(--text-sm); font-weight: 600; color: var(--neutral-700); }
.sa-manage[open] summary { margin-bottom: var(--space-1); }
.sa-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-4);
  padding: var(--space-3) 0;
  border-top: 1px solid var(--neutral-100);
}
.sa-row:first-of-type { border-top: 0; }
.sa-row-stack { flex-direction: column; align-items: stretch; gap: var(--space-2); }
.sa-row-stack .add { margin-top: 0; }
.sa-row-text { display: flex; flex-direction: column; gap: 2px; min-width: 0; font-size: var(--text-sm); }
.sa-row-text strong { font-weight: 600; color: var(--neutral-800); }
.sa-row > button { flex: 0 0 auto; }
button.sa-danger { color: var(--danger-dark); border-color: var(--danger-base); }
button.sa-danger:hover:not(:disabled) { background: var(--danger-light); border-color: var(--danger-base); }

@media (max-width: 560px) {
  .sa-head { flex-wrap: wrap; }
  .sa-head .sa-actions { flex: 1 0 100%; }
  .sa-row { flex-direction: column; align-items: flex-start; gap: var(--space-2); }
  .sa-update { flex-direction: column; align-items: flex-start; }
}
</style>
