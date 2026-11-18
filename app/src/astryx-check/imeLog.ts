// Korean IME diagnostics. Native listeners record what the browser fired around the composer's
// contentEditable, in order, next to what the app did (submit). The bug class: Enter while a
// Hangul syllable is still composing submits early, or the last syllable reappears after submit.
export type ImeEntry = { t: number; src: string; text: string; level?: 'warn' | 'ok' }

const entries: ImeEntry[] = []
const listeners = new Set<() => void>()
let snapshot: readonly ImeEntry[] = []
let composing = false
let lastCommitted = ''
let lastSubmitAt = -1e9
let t0 = performance.now()

export function logIme(src: string, text: string, level?: ImeEntry['level']) {
  entries.push({ t: Math.round(performance.now() - t0), src, text, level })
  if (entries.length > 400) entries.splice(0, entries.length - 400)
  snapshot = entries.slice()
  listeners.forEach((l) => l())
}
export const subscribeIme = (l: () => void) => (listeners.add(l), () => listeners.delete(l))
export const getIme = () => snapshot
export function clearIme() {
  entries.length = 0
  snapshot = []
  t0 = performance.now()
  listeners.forEach((l) => l())
}
;(window as unknown as { __benchIme: () => readonly ImeEntry[] }).__benchIme = getIme

const show = (s: string | null | undefined) => JSON.stringify(s ?? '')

/** Attach to an ancestor of the editor. `src` names the surface ("astryx" or "textarea"). */
export function instrument(root: HTMLElement, src: string, isTarget: (el: EventTarget | null) => boolean) {
  const on = <K extends keyof HTMLElementEventMap>(type: K, fn: (e: HTMLElementEventMap[K]) => void, capture = true) => {
    const h = (e: Event) => isTarget(e.target) && fn(e as HTMLElementEventMap[K])
    root.addEventListener(type, h, capture)
    return () => root.removeEventListener(type, h, capture)
  }
  const offs = [
    on('compositionstart', (e) => {
      composing = true
      logIme(src, `compositionstart data=${show(e.data)}`)
    }),
    on('compositionupdate', (e) => logIme(src, `compositionupdate data=${show(e.data)}`)),
    on('compositionend', (e) => {
      composing = false
      lastCommitted = e.data ?? ''
      logIme(src, `compositionend data=${show(e.data)}`)
    }),
    on('keydown', (e) => {
      if (e.key === 'Shift' || e.key === 'Meta' || e.key === 'Control' || e.key === 'Alt') return
      const ime = e.isComposing || e.keyCode === 229
      logIme(src, `keydown key=${show(e.key)} code=${e.code} keyCode=${e.keyCode} isComposing=${e.isComposing}${ime ? '  ← IME' : ''}`)
    }),
    on('beforeinput', (e) => logIme(src, `beforeinput ${e.inputType} data=${show(e.data)} isComposing=${e.isComposing}`)),
    on('input', (e) => {
      const ie = e as InputEvent
      logIme(src, `input ${ie.inputType} data=${show(ie.data)} isComposing=${ie.isComposing}`)
    }),
    on('keyup', (e) => {
      if (e.key === 'Enter') logIme(src, `keyup Enter keyCode=${e.keyCode} isComposing=${e.isComposing}`)
    }),
  ]
  // Bubble phase at window: runs after React's root handler, so it tells whether the component
  // treated this Enter as a command (preventDefault) or left it to the IME/browser.
  const after = (e: KeyboardEvent) => {
    if (e.key === 'Enter' && isTarget(e.target)) logIme(src, `  ↳ after handlers: defaultPrevented=${e.defaultPrevented}`)
  }
  window.addEventListener('keydown', after)
  return () => {
    offs.forEach((o) => o())
    window.removeEventListener('keydown', after)
  }
}

/** Call from the submit handler. `readEditor` returns the editor's text after the submit. */
export function recordSubmit(src: string, text: string, readEditor: () => string) {
  const now = performance.now()
  logIme(src, `SUBMIT ${show(text)} (composing=${composing})`, composing ? 'warn' : 'ok')
  if (composing) logIme(src, 'WARN submit fired while a composition was active', 'warn')
  if (now - lastSubmitAt < 300) logIme(src, `WARN second submit ${Math.round(now - lastSubmitAt)} ms after the previous one`, 'warn')
  if (lastCommitted && !text.endsWith(lastCommitted) && !text.includes(lastCommitted))
    logIme(src, `WARN last committed syllable ${show(lastCommitted)} is not in the submitted text`, 'warn')
  lastSubmitAt = now
  for (const ms of [0, 120, 500]) {
    setTimeout(() => {
      const rest = readEditor()
      if (rest) logIme(src, `WARN editor not empty ${ms} ms after submit: ${show(rest)} (duplicated syllable?)`, 'warn')
      else if (ms === 500) logIme(src, 'editor empty after submit', 'ok')
    }, ms)
  }
}
