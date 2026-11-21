// Stick-to-bottom for the conversation scroller — the only follower (P0 bench, `own-only` mode).
//
// Astryx's own follower releases its lock on any scroll that lowers scrollTop. In WebKit, layout
// alone can lower scrollTop (a streamed code block re-mounting at Markdown's collapse threshold), so
// the lock was released with no user input and never re-taken. Here the lock is released only by a
// scroll that moves up and follows user input (wheel, touch, keys, scrollbar drag) — input alone
// does not release it (a wheel over content that fits, or inside a nested scroller, moves nothing). A user scroll *downward* that
// ends within REATTACH_PX (the bottom moves while an answer streams, so landing exactly on it is
// luck). While attached, every content resize snaps to the bottom before paint.
//
// Ported from `app/src/astryx-check/ownFollow.ts`; the logic is a plain class so tests can drive it
// with a fake scroller and fake observers.

export const ATTACH_PX = 16
export const REATTACH_PX = 160
export const INTENT_MS = 400
const UP_KEYS = new Set(['ArrowUp', 'PageUp', 'Home'])
const DOWN_KEYS = new Set(['ArrowDown', 'PageDown', 'End'])

type Dir = 'up' | 'down' | null

export interface FollowEnv {
  now: () => number
  ResizeObserver: typeof ResizeObserver
  MutationObserver: typeof MutationObserver
}

const defaultEnv = (): FollowEnv => ({
  now: () => performance.now(),
  ResizeObserver: globalThis.ResizeObserver,
  MutationObserver: globalThis.MutationObserver,
})

export class StickToBottom {
  private attached = true
  private intentUntil = 0
  private intentDir: Dir = null
  private dragging = false
  private lastTop: number
  private readonly ro: ResizeObserver | null
  private readonly mo: MutationObserver | null
  private readonly env: FollowEnv
  private readonly cleanups: Array<() => void> = []

  constructor(
    private readonly el: HTMLElement,
    private readonly onChange: (attached: boolean) => void = () => {},
    env: Partial<FollowEnv> = {},
  ) {
    this.env = { ...defaultEnv(), ...env }
    this.lastTop = el.scrollTop
    const listen = <K extends keyof HTMLElementEventMap>(t: EventTarget, type: K, fn: (e: HTMLElementEventMap[K]) => void, opts?: AddEventListenerOptions) => {
      t.addEventListener(type, fn as EventListener, opts)
      this.cleanups.push(() => t.removeEventListener(type, fn as EventListener, opts))
    }
    listen(el, 'wheel', (e) => this.onWheel(e), { passive: true })
    listen(el, 'touchmove', () => this.intent(null), { passive: true })
    listen(el, 'keydown', (e) => this.onKey(e))
    // A press on the scroller's own scrollbar (past its client box, not its padding) is a grab. The
    // release does not always arrive as pointerup (Chromium after a native scrollbar drag), so any
    // end of the gesture clears it.
    listen(el, 'pointerdown', (e) => {
      if (e.target !== el) return
      const r = el.getBoundingClientRect()
      const x = e.clientX - r.left - el.clientLeft
      const y = e.clientY - r.top - el.clientTop
      if (x >= el.clientWidth || y >= el.clientHeight) {
        this.dragging = true
        this.intent(null)
      }
    })
    const endDrag = () => (this.dragging = false)
    for (const type of ['pointerup', 'pointercancel', 'blur'] as const) listen(globalThis as unknown as EventTarget, type, endDrag)
    listen(el, 'scrollend' as keyof HTMLElementEventMap, endDrag)
    listen(el, 'scroll', () => this.onScroll(), { passive: true })
    const RO = this.env.ResizeObserver
    const MO = this.env.MutationObserver
    this.ro = RO ? new RO(() => this.snap()) : null
    this.mo = MO ? new MO(() => this.observeChildren()) : null
    this.observeChildren()
    this.mo?.observe(el, { childList: true })
  }

  isAttached(): boolean {
    return this.attached
  }

  /** "Jump to latest": re-attach and go to the bottom now. */
  jumpToBottom(): void {
    this.setAttached(true)
    this.snap()
  }

  /** Keep the current view while older history is inserted above it. */
  hold(): void {
    this.setAttached(false)
    this.lastTop = this.el.scrollTop
  }

  /** Content changed outside a resize the observer sees (a new row on a host without ResizeObserver). */
  contentChanged(): void {
    this.snap()
  }

  dispose(): void {
    this.ro?.disconnect()
    this.mo?.disconnect()
    this.cleanups.forEach((c) => c())
  }

  private distance(): number {
    return this.el.scrollHeight - this.el.scrollTop - this.el.clientHeight
  }

  private setAttached(v: boolean): void {
    if (this.attached === v) return
    this.attached = v
    this.onChange(v)
  }

  private snap(): void {
    // WebKit may deliver a resize before the scroll event for the user's wheel or drag.
    if (this.attached && (this.dragging || this.env.now() < this.intentUntil) &&
        this.intentDir !== 'down' && this.el.scrollTop < this.lastTop - 0.5) {
      this.setAttached(false)
    }
    if (this.attached && this.distance() > 0.5) this.el.scrollTop = this.el.scrollHeight - this.el.clientHeight
    if (this.attached) this.lastTop = this.el.scrollTop
  }

  private observeChildren(): void {
    if (!this.ro) return
    // The scroller itself too: a shorter window or a taller dock moves the bottom without any child resizing.
    this.ro.observe(this.el)
    for (const c of Array.from(this.el.children)) this.ro.observe(c)
  }

  private intent(dir: Dir): void {
    this.intentDir = dir
    this.intentUntil = this.env.now() + INTENT_MS
  }

  private onWheel(e: WheelEvent): void {
    if (e.deltaY !== 0) this.intent(e.deltaY < 0 ? 'up' : 'down')
  }

  private onKey(e: KeyboardEvent): void {
    // Typing in the composer is not scrolling.
    const t = e.target as HTMLElement | null
    if (t && (t.isContentEditable || t.tagName === 'TEXTAREA' || t.tagName === 'INPUT')) return
    if (UP_KEYS.has(e.key) || (e.key === ' ' && e.shiftKey)) this.intent('up')
    else if (DOWN_KEYS.has(e.key) || e.key === ' ') this.intent('down')
  }

  private onScroll(): void {
    const top = this.el.scrollTop
    const movedUp = top < this.lastTop - 0.5
    const movedDown = top > this.lastTop + 0.5
    this.lastTop = top
    const d = this.distance()
    const userScroll = this.dragging || this.env.now() < this.intentUntil
    const userUp = userScroll && movedUp && this.intentDir !== 'down'
    // A small user step up stays inside ATTACH_PX; it must release, not re-attach.
    if (d <= ATTACH_PX && !userUp && ((this.attached && !userScroll) || (userScroll && movedDown && this.intentDir !== 'up'))) {
      this.setAttached(true)
      return
    }
    if (userScroll) {
      // Only the user's own scroll decides: up releases, down near the bottom re-attaches.
      if (userUp) this.setAttached(false)
      else if (movedDown && this.intentDir !== 'up' && d <= REATTACH_PX) {
        this.setAttached(true)
        this.snap()
      } else if (movedUp) this.snap() // layout moved us up during a downward scroll
      return
    }
    this.snap() // layout moved us while attached: put it back
  }
}
