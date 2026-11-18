// Collects page errors, console errors/warnings and CSP violations so they show on the page
// (the tester in the Tauri window may not have devtools open) and are readable by automation.
export type BenchError = { t: number; kind: string; text: string }

const entries: BenchError[] = []
const listeners = new Set<() => void>()
let snapshot: readonly BenchError[] = []

function push(kind: string, text: string) {
  entries.push({ t: Math.round(performance.now()), kind, text: text.slice(0, 600) })
  snapshot = entries.slice()
  listeners.forEach((l) => l())
}

export function subscribeErrors(l: () => void) {
  listeners.add(l)
  return () => listeners.delete(l)
}
export const getErrors = () => snapshot

function fmt(args: unknown[]) {
  return args
    .map((a) => (a instanceof Error ? `${a.name}: ${a.message}` : typeof a === 'string' ? a : safeJson(a)))
    .join(' ')
}
function safeJson(v: unknown) {
  try {
    return JSON.stringify(v)
  } catch {
    return String(v)
  }
}

export function installErrorCapture() {
  window.addEventListener('error', (e) => push('error', `${e.message} @ ${e.filename}:${e.lineno}`))
  window.addEventListener('unhandledrejection', (e) => push('rejection', fmt([e.reason])))
  document.addEventListener('securitypolicyviolation', (e) =>
    push('csp', `${e.violatedDirective} blocked ${e.blockedURI || '(inline)'} sample=${e.sample}`),
  )
  for (const level of ['error', 'warn'] as const) {
    const orig = console[level].bind(console)
    console[level] = (...args: unknown[]) => {
      push(`console.${level}`, fmt(args))
      orig(...args)
    }
  }
  ;(window as unknown as { __benchErrors: () => readonly BenchError[] }).__benchErrors = getErrors
}
