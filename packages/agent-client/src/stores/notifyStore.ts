// Where an agent's "I'm done" goes (design §6.1 `notifyStore`, ported from `agentNotifyStore`).
//
//   surface open        nothing. The answer is already on screen; a toast about it is noise.
//   surface closed      a card in the page.
//   window unfocused    a system notification, on top of the above.
//
// Focus is checked at completion, not at request time: what matters is whether anyone is looking
// when the answer arrives. Unchanged from the original except for two names: the issue code a card
// was deduplicated by is `about` (a conversation or a context id — whatever the card is about), and
// the palette is gone, so is its sidebar alert and its source.

import { Store } from './store'

export type AgentNotifySource = 'session' | 'job' | 'notice'

export interface AgentToast {
  id: string
  source: AgentNotifySource
  title: string
  body: string
  failed: boolean
  /** Reopens whatever produced it. */
  action: (() => void) | null
  /** What the card is about, when that outlives the card — see `dismissByKey`. */
  key?: string
  /** A newer card about the same thing replaces the older one, whatever produced either. */
  about?: string
  /** A pending question. Never replaced by another card; it goes when answered (`dismissByKey`). */
  asks?: boolean
  at: number
}

export interface NotifyState {
  toasts: readonly AgentToast[]
}

export interface NotifyStoreDeps {
  /** Whether anyone is looking at this window. Defaults to the document's focus. */
  hasFocus?: () => boolean
  /** The system notification. Defaults to the Web Notification API. */
  systemNotify?: (title: string, body: string, action?: () => void, tag?: string) => void
}

interface NoticeOptions {
  source: AgentNotifySource
  title: string
  body?: string
  action?: () => void
  key?: string
  about?: string
}

const TOAST_MAX = 4

export class NotifyStore extends Store<NotifyState> {
  private seq = 0
  private readonly hasFocus: () => boolean
  private readonly systemNotify: NonNullable<NotifyStoreDeps['systemNotify']>

  constructor(deps: NotifyStoreDeps = {}) {
    super({ toasts: [] })
    this.hasFocus = deps.hasFocus ?? documentHasFocus
    this.systemNotify = deps.systemNotify ?? webNotify
  }

  dismiss(id: string): void {
    this.set({ toasts: this.getSnapshot().toasts.filter((t) => t.id !== id) })
  }

  /** Takes down a card by what it is about: a question answered in one window is settled for all. */
  dismissByKey(key: string): void {
    this.set({ toasts: this.getSnapshot().toasts.filter((t) => t.key !== key) })
  }

  /** `visible`: whether the surface that produced this is on screen right now. */
  agentFinished(opts: NoticeOptions & { failed?: boolean; visible: boolean }): void {
    const body = opts.body || ''
    if (!opts.visible) this.pushToast({ ...this.card(opts), failed: !!opts.failed })
    // Independent of the above: a backgrounded app shows no card at all.
    if (!this.hasFocus()) this.systemNotify(opts.title, body, opts.action, opts.about)
  }

  /**
   * The agent stopped and is waiting on the user — the more urgent of the two: nothing happens at
   * all until someone answers. Never `failed` styling: nothing has gone wrong yet.
   */
  agentAsks(opts: NoticeOptions & { visible: boolean }): void {
    if (!opts.visible) this.pushToast({ ...this.card(opts), asks: true })
    if (!this.hasFocus()) this.systemNotify(opts.title, opts.body || '', opts.action, opts.about)
  }

  /**
   * A notice the agent did not produce. Never a system notification — interrupting the OS for a
   * tip is how people learn to turn notifications off — and shown while in focus too.
   */
  notice(opts: NoticeOptions): void {
    this.pushToast(this.card(opts))
  }

  private card(opts: NoticeOptions): Omit<AgentToast, 'id' | 'at'> {
    return {
      source: opts.source,
      title: opts.title,
      body: opts.body || '',
      failed: false,
      action: opts.action || null,
      key: opts.key,
      about: opts.about,
    }
  }

  private pushToast(t: Omit<AgentToast, 'id' | 'at'>): void {
    const id = `t${++this.seq}`
    const toasts = this.getSnapshot().toasts
    // Same subject, newer news: drop the older card. A pending question survives — two sessions on
    // one subject can run at once, and a finish in one must not hide the other's unanswered ask.
    const kept = t.about ? toasts.filter((x) => x.about !== t.about || x.asks) : toasts
    // Oldest first out, but never a pending question: the agent waits on it, and it goes when
    // answered. Nothing expires: a timer would decide on the user's behalf that they had seen it.
    const all = [...kept, { ...t, id, at: Date.now() }]
    let over = all.length - TOAST_MAX
    this.set({ toasts: all.filter((x) => x.asks || over-- <= 0) })
  }
}

export function createNotifyStore(deps?: NotifyStoreDeps): NotifyStore {
  return new NotifyStore(deps)
}

function documentHasFocus(): boolean {
  // `hidden` covers a minimised window; hasFocus covers another window on top of ours.
  if (typeof document === 'undefined') return true
  if (document.hidden) return false
  return typeof document.hasFocus === 'function' ? document.hasFocus() : true
}

/** Web Notification: the app's web view implements it. Permission is asked on first use. */
function webNotify(title: string, body: string, action?: () => void, tag?: string): void {
  if (typeof Notification === 'undefined') return
  const show = () => {
    try {
      const n = new Notification(title, tag ? { body, tag } : { body })
      if (action) {
        n.onclick = () => {
          globalThis.focus?.()
          action()
        }
      }
    } catch {
      // Some web views expose the constructor and then refuse it. Nothing to fall back to.
    }
  }
  if (Notification.permission === 'granted') show()
  else if (Notification.permission !== 'denied') {
    void Notification.requestPermission().then((p) => {
      if (p === 'granted') show()
    })
  }
}
