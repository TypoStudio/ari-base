<template>
  <main class="wrap logs-window">
    <header class="logs-head">
      <div>
        <h1>활동 로그</h1>
        <p class="ver">앱이 방금 무엇을 했는지 그대로 보여 줍니다 · 최근 {{ CAPACITY }}줄</p>
      </div>
      <span class="inline">
        <label class="inline">
          <input type="checkbox" v-model="follow" />
          <span>새 줄 따라가기</span>
        </label>
        <button type="button" @click="refresh">새로 고침</button>
        <button type="button" @click="copy">복사</button>
        <button type="button" @click="clear">지우기</button>
        <em v-if="copied" class="ok">복사됨</em>
      </span>
    </header>

    <label class="inline logs-filter">
      <span>찾기</span>
      <input v-model="filter" type="text" placeholder="예: pairing, 거부, deep link" />
      <span v-if="filter" class="dim">{{ shown.length }} / {{ lines.length }}줄</span>
    </label>

    <p v-if="lines.length === 0" class="empty">아직 기록된 줄이 없습니다.</p>
    <p v-else-if="shown.length === 0" class="empty">‘{{ filter }}’ 와 맞는 줄이 없습니다.</p>
    <div v-else ref="box" class="logbox logbox-window">
      <div v-for="(line, i) in shown" :key="i" class="logline">
        <span class="logtime">{{ time(line.at) }}</span>
        <span class="logtext">{{ line.text }}</span>
      </div>
    </div>

    <p class="note">
      연결이 <strong>“앱에서 확인을 기다리는 중…”</strong> 에서 멈추는 것처럼 브라우저 쪽만 보고는 알 수
      없을 때, 멈춘 이유가 거의 항상 여기 마지막 줄에 있습니다. 복사는 <strong>보이는 줄만</strong>
      클립보드에 넣습니다 — 서버 주소·기기 이름·작업 폴더 경로가 들어갈 수 있으니 밖으로 보낼 때는 한 번
      읽어 보세요. 메모리에만 두며 앱을 끄면 사라집니다.
    </p>
  </main>
</template>

<script setup lang="ts">
// The 활동 로그 window (RLY-5-19). Its own window, not a section of 설정: it is read while
// something is wrong, usually beside the browser that is stuck, and a log buried in a settings page
// cannot be kept in view next to it.
//
// Polled rather than pushed, for the same reason as everything else here: this is what gets read
// when the app is misbehaving, which is the worst moment to depend on an event round trip.

import { computed, onMounted, onUnmounted, nextTick, ref } from 'vue'

import { logsClear, logsRecent, type LogLine } from './api'

/** Matches `logbuf::CAPACITY`; shown so the window does not imply it keeps everything. */
const CAPACITY = 1000
const POLL_MS = 1000

const lines = ref<LogLine[]>([])
const follow = ref(true)
const copied = ref(false)
const filter = ref('')
const box = ref<HTMLElement | null>(null)
let timer: number | undefined

const shown = computed(() => {
  const needle = filter.value.trim().toLowerCase()
  if (!needle) return lines.value
  return lines.value.filter((line) => line.text.toLowerCase().includes(needle))
})

function time(at: number): string {
  const d = new Date(at)
  const pad = (n: number, width = 2) => String(n).padStart(width, '0')
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}.${pad(d.getMilliseconds(), 3)}`
}

async function refresh() {
  try {
    const next = await logsRecent()
    const grew = next.length !== lines.value.length
    lines.value = next
    // Only on growth, so a user who has scrolled up to read is not dragged back every second.
    if (follow.value && grew) {
      await nextTick()
      if (box.value) box.value.scrollTop = box.value.scrollHeight
    }
  } catch {
    // The window is a convenience; a failed read must not blank what is already on screen.
  }
}

async function copy() {
  copied.value = false
  try {
    await navigator.clipboard.writeText(
      shown.value.map((line) => `${time(line.at)} ${line.text}`).join('\n'),
    )
    copied.value = true
  } catch {
    // A webview without clipboard permission. The lines are still on screen.
  }
}

async function clear() {
  await logsClear()
  lines.value = []
}

onMounted(async () => {
  await refresh()
  timer = window.setInterval(() => {
    if (document.visibilityState === 'visible') void refresh()
  }, POLL_MS)
})

onUnmounted(() => {
  if (timer !== undefined) window.clearInterval(timer)
})
</script>

<style scoped>
/* The window is the log: it fills the height instead of sitting in a column of sections. */
.logs-window { height: 100vh; box-sizing: border-box; gap: var(--space-3); }
.logs-head { display: flex; align-items: flex-start; justify-content: space-between; gap: var(--space-4); }
.logs-head h1 { margin: 0; }
.logs-filter input { flex: 1 1 auto; }
.logbox-window { flex: 1 1 auto; max-height: none; min-height: 0; }
</style>
