<template>
  <main class="wrap confirm">
    <p v-if="!view" class="empty">이 확인은 이미 처리되었습니다. 이 창은 닫아도 됩니다.</p>

    <template v-else>
      <header>
        <h1>{{ view.isPairing ? '이 브라우저를 연결할까요?' : view.isWindowEnrollment || view.isElevation ? view.summary : '확인 필요' }}</h1>
        <p class="ver">{{ view.deploymentId }}</p>
      </header>

      <!-- The comparison is the question. In the OS alert this number sat inside a paragraph at
           body size, which is what made it unreadable; here it is the largest thing on screen. -->
      <section v-if="view.code" class="code-card">
        <span class="code-label">확인 코드</span>
        <strong class="code">{{ spaced(view.code) }}</strong>
        <p class="code-help">
          브라우저 화면에 같은 번호가 떠 있습니다. <strong>두 번호가 같을 때만</strong> 허용하세요.
          다르면 거부하세요 — 서버가 다른 브라우저의 키를 넣으려 한 것입니다.
        </p>
      </section>

      <!-- Only when there is a table to draw. A question like "새 주소를 허용할까요?" is prose with
           no label/value rows, and an empty card read as a blank input box. -->
      <section v-if="rows.length" class="facts-card">
        <dl class="facts">
          <template v-for="row in rows" :key="row.label">
            <dt>{{ row.label }}</dt>
            <dd :class="{ mono: row.mono }">{{ row.value }}</dd>
          </template>
        </dl>
      </section>

      <p v-if="tail" class="note">{{ tail }}</p>

      <p v-if="error" class="banner danger">{{ error }}</p>
    </template>

    <footer class="actions">
      <button type="button" @click="answer(false)">{{ view?.isWindowEnrollment ? '취소' : '거부' }}</button>
      <button type="submit" :disabled="!view" @click="answer(true)">{{ view?.isWindowEnrollment ? '연결' : '허용' }}</button>
    </footer>
  </main>
</template>

<script setup lang="ts">
// The confirmation window (RLY-5-18). Opened by `runtime/confirm_window.rs`, which is waiting on
// the answer this screen sends back.
//
// Deliberately its own component rather than a section of the settings screen: this window is
// modal in spirit — it is the only thing the user should be doing — and it is opened by the app,
// not navigated to.

import { computed, nextTick, onMounted, ref } from 'vue'
import { LogicalSize, getCurrentWindow } from '@tauri-apps/api/window'

import { confirmAnswer, confirmPending, type ConfirmView } from './api'

/** Matches the window `runtime/confirm_window.rs` opens. */
const WIDTH = 480

/**
 * Room below the measured content (RLY-5-50).
 *
 * `scrollHeight` is the content's own height to the pixel, and a window sized to exactly that puts
 * the last thing on screen — the button row — hard against the bottom edge. It also leaves nothing
 * for the half-pixel the text metrics round away, which is how a button ends up looking clipped
 * rather than merely tight.
 */
const SLACK = 12

const view = ref<ConfirmView | null>(null)
const error = ref('')

/** `544854` → `544 854`. Six digits read back reliably only when they are grouped. */
function spaced(code: string): string {
  return code.length === 6 ? `${code.slice(0, 3)} ${code.slice(3)}` : code
}

/**
 * The `label\tvalue` lines Rust puts in `detail`, minus the code — which has its own card above, and
 * showing it twice invites comparing the wrong one.
 */
const rows = computed(() => {
  if (!view.value) return []
  return view.value.detail
    .split('\n')
    .map((line) => line.trim())
    .filter(Boolean)
    .map((line) => line.split(/\s{2,}|\t/).map((part) => part.trim()))
    .filter((parts): parts is [string, string] => parts.length === 2 && parts[0] !== '확인 코드')
    .map(([label, value]) => ({
      label,
      value,
      // Keys, fingerprints and addresses are compared character by character when they are compared
      // at all, so they get the monospace column.
      mono: /키|지문|서버|주소|조직/.test(label),
    }))
})

/** Whatever `detail` says in prose after the table — the sentence about what allowing this means. */
const tail = computed(() => {
  if (!view.value) return ''
  return view.value.detail
    .split('\n')
    .map((line) => line.trim())
    .filter((line) => line && !/\s{2,}|\t/.test(line))
    .join(' ')
})

async function answer(approved: boolean) {
  // Nothing on screen: there is no question this click could be about (S-30).
  if (!view.value) return
  try {
    await confirmAnswer(view.value.id, approved)
    // Rust closes the window once it has the answer; clearing this first means a slow close does
    // not leave a live-looking question on screen.
    view.value = null
  } catch (e) {
    error.value = `답을 전달하지 못했습니다: ${String(e)}`
  }
}

/**
 * Shrinks the window to what is actually on screen.
 *
 * These questions differ a lot in length — the pairing one has a code card and six rows, "새 주소를
 * 허용할까요?" is two sentences — and a size fixed in Rust has to guess the tallest. It guessed, and
 * the short question came up with two thirds of the window empty below the buttons.
 */
async function fitToContent() {
  await nextTick()
  try {
    // `win`, not `window`: naming it `window` shadowed the global one, so `window.screen` read a
    // property the Tauri handle does not have and the cap silently fell back to 720 — which is what
    // was cutting the buttons off a long question (RLY-5-35).
    const win = getCurrentWindow()
    // Web fonts change the height of every paragraph; measuring before they land measures the
    // fallback face.
    await document.fonts?.ready
    // Height from the content, width fixed: the rows hold key ids and fingerprints, so a width that
    // followed the text would jump between questions. Keep in step with `inner_size` in
    // `runtime/confirm_window.rs`.
    const content = Math.ceil(document.documentElement.scrollHeight)
    // `setSize` sets the *outer* size, so the title bar has to be added or the content is short by
    // exactly its height — the last thing on screen is the button row, so that is what gets cut.
    const [outer, inner, scale] = await Promise.all([win.outerSize(), win.innerSize(), win.scaleFactor()])
    const chrome = Math.max(0, (outer.height - inner.height) / (scale || 1))
    // Clamped to the real screen: the "새 브라우저 승인" question is several paragraphs, and a window
    // sized to all of it would run past the bottom. Past the cap the body scrolls and the actions
    // stay put — see the sticky footer below.
    // 0.9 rather than 0.85 (RLY-5-50): the cap only bites on the longest question — the 새 브라우저
    // 승인 one, which is a code card, three rows and a paragraph — and that is exactly the question
    // worth showing whole instead of making the reader scroll to reach the buttons.
    const room = Math.floor((window.screen?.availHeight ?? 900) * 0.9)
    await win.setSize(new LogicalSize(WIDTH, Math.min(content + chrome + SLACK, room)))
    await win.center()
  } catch {
    // Not in a Tauri window, or the resize was refused: the content is still all there, with
    // whatever size Rust opened at.
  }
}

onMounted(async () => {
  try {
    view.value = await confirmPending()
  } catch (e) {
    error.value = `확인 내용을 읽지 못했습니다: ${String(e)}`
  }
  await fitToContent()
})
</script>

<style scoped>
/* No `height: 100vh`: the window is sized to this content, so the content must not be sized to the
   window. `width: 100%` keeps the padding from `.wrap` while letting the measurement be honest. */
.confirm { gap: var(--space-4); box-sizing: border-box; width: 100%; min-height: 100vh; }
/* The two buttons are the whole point of the window, so they never scroll out of it. */
.actions {
  position: sticky;
  bottom: 0;
  display: flex;
  justify-content: flex-end;
  gap: var(--space-2);
  margin-top: auto;
  /* Padded on both sides, not just the top: pinned to `bottom: 0` the row would otherwise sit on
     the window's edge, which is what made the two buttons look wedged in (RLY-5-50). The bottom
     padding is part of the measured content, so the window grows to hold it. */
  padding-top: var(--space-4);
  padding-bottom: var(--space-4);
  background: var(--neutral-25);
  border-top: 1px solid var(--neutral-100);
}

.code-card {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: var(--space-2);
  padding: var(--space-5);
  background: var(--primary-50);
  border: 1px solid var(--primary-200);
  border-radius: var(--radius-lg);
  box-shadow: none;
}
.code-label { font-size: var(--text-xs); font-weight: 600; color: var(--primary-700); }
.code {
  font-family: var(--font-mono);
  font-size: var(--text-4xl);
  font-weight: 700;
  letter-spacing: 0.08em;
  color: var(--neutral-950);
}
.code-help { margin: 0; font-size: var(--text-sm); line-height: 1.6; color: var(--neutral-700); text-align: center; }
.facts-card { padding: var(--space-4); }
.facts { margin: 0; }
</style>
