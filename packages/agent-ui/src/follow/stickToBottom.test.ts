import { beforeEach, describe, expect, test } from 'vitest'
import { INTENT_MS, StickToBottom } from './stickToBottom'

// A scroller with a settable layout: content height, viewport height, scrollTop clamped like a browser.
function fakeScroller(content = 2000, viewport = 500) {
  const el = document.createElement('div')
  el.appendChild(document.createElement('div'))
  let top = 0
  const layout = { content, viewport }
  Object.defineProperty(el, 'scrollHeight', { get: () => layout.content })
  Object.defineProperty(el, 'clientHeight', { get: () => layout.viewport })
  Object.defineProperty(el, 'scrollTop', {
    get: () => top,
    set: (v: number) => (top = Math.max(0, Math.min(v, layout.content - layout.viewport))),
  })
  return { el, layout }
}

// Observers the test fires by hand.
let resizeCallbacks: Array<() => void> = []
let observed: Element[] = []
class FakeRO {
  constructor(private cb: () => void) {
    resizeCallbacks.push(() => this.cb())
  }
  observe(e: Element) {
    observed.push(e)
  }
  disconnect() {}
}
class FakeMO {
  observe() {}
  disconnect() {}
}

describe('StickToBottom', () => {
  let clock = 0
  const env = () => ({ now: () => clock, ResizeObserver: FakeRO as unknown as typeof ResizeObserver, MutationObserver: FakeMO as unknown as typeof MutationObserver })
  const grow = (s: ReturnType<typeof fakeScroller>, by: number) => {
    s.layout.content += by
    resizeCallbacks.forEach((cb) => cb())
  }
  const scrollTo = (el: HTMLElement, top: number) => {
    el.scrollTop = top
    el.dispatchEvent(new Event('scroll'))
  }

  beforeEach(() => {
    clock = 1000
    resizeCallbacks = []
    observed = []
  })

  test('follows the bottom as content grows', () => {
    const s = fakeScroller()
    const f = new StickToBottom(s.el, undefined, env())
    grow(s, 300)
    expect(s.el.scrollTop).toBe(1800)
    grow(s, 50)
    expect(s.el.scrollTop).toBe(1850)
    f.dispose()
  })

  test('a layout jump that lowers scrollTop without user input does not release (the WebKit re-mount case)', () => {
    const s = fakeScroller()
    const changes: boolean[] = []
    const f = new StickToBottom(s.el, (a) => changes.push(a), env())
    grow(s, 0)
    expect(s.el.scrollTop).toBe(1500)
    // A code block re-mounts: the engine moves scrollTop up by itself.
    scrollTo(s.el, 1200)
    expect(f.isAttached()).toBe(true)
    expect(s.el.scrollTop).toBe(1500)
    grow(s, 400)
    expect(s.el.scrollTop).toBe(1900)
    expect(changes).toEqual([])
    f.dispose()
  })

  test('the user scrolling up releases, and growth then leaves the view alone', () => {
    const s = fakeScroller()
    const changes: boolean[] = []
    const f = new StickToBottom(s.el, (a) => changes.push(a), env())
    grow(s, 0)
    s.el.dispatchEvent(new WheelEvent('wheel', { deltaY: -100 }))
    scrollTo(s.el, 1000)
    expect(f.isAttached()).toBe(false)
    grow(s, 500)
    expect(s.el.scrollTop).toBe(1000)
    expect(changes).toEqual([false])
    f.dispose()
  })

  test('a downward user scroll that lands near the bottom re-attaches', () => {
    const s = fakeScroller()
    const f = new StickToBottom(s.el, undefined, env())
    grow(s, 0)
    s.el.dispatchEvent(new WheelEvent('wheel', { deltaY: -100 }))
    scrollTo(s.el, 800)
    expect(f.isAttached()).toBe(false)
    clock += INTENT_MS + 1
    // Far from the bottom: still detached.
    s.el.dispatchEvent(new WheelEvent('wheel', { deltaY: 200 }))
    scrollTo(s.el, 1000)
    expect(f.isAttached()).toBe(false)
    // Within REATTACH_PX while the answer keeps growing: attached again, snapped to the bottom.
    s.el.dispatchEvent(new WheelEvent('wheel', { deltaY: 200 }))
    scrollTo(s.el, 1400)
    expect(f.isAttached()).toBe(true)
    expect(s.el.scrollTop).toBe(1500)
    f.dispose()
  })

  test('a programmatic scroll does not re-attach; jumpToBottom does', () => {
    const s = fakeScroller()
    const f = new StickToBottom(s.el, undefined, env())
    grow(s, 0)
    s.el.dispatchEvent(new WheelEvent('wheel', { deltaY: -100 }))
    scrollTo(s.el, 300)
    expect(f.isAttached()).toBe(false)
    clock += INTENT_MS + 1
    scrollTo(s.el, 1495) // e.g. a button scrolled it programmatically
    expect(f.isAttached()).toBe(false)
    expect(f.isAttached()).toBe(false)
    f.jumpToBottom()
    expect(f.isAttached()).toBe(true)
    expect(s.el.scrollTop).toBe(1500)
    f.dispose()
  })

  test('repeated top scroll events in a short conversation do not reattach', () => {
    const s = fakeScroller(600, 500)
    const f = new StickToBottom(s.el, undefined, env())
    grow(s, 0)
    s.el.dispatchEvent(new WheelEvent('wheel', { deltaY: -100 }))
    scrollTo(s.el, 0)
    scrollTo(s.el, 0)
    expect(f.isAttached()).toBe(false)
    expect(s.el.scrollTop).toBe(0)
    grow(s, 50)
    expect(s.el.scrollTop).toBe(0)
    f.dispose()
  })

  test('a resize delivered before the user scroll event preserves the upward movement', () => {
    const s = fakeScroller()
    const f = new StickToBottom(s.el, undefined, env())
    grow(s, 0)
    s.el.dispatchEvent(new WheelEvent('wheel', { deltaY: -60 }))
    s.el.scrollTop = 1300
    grow(s, 20)
    expect(f.isAttached()).toBe(false)
    expect(s.el.scrollTop).toBe(1300)
    s.el.dispatchEvent(new Event('scroll'))
    expect(s.el.scrollTop).toBe(1300)
    f.dispose()
  })

  test('holding for a history prepend keeps the anchor and later content growth in place', () => {
    const s = fakeScroller(600, 500)
    const f = new StickToBottom(s.el, undefined, env())
    grow(s, 0)
    s.el.dispatchEvent(new WheelEvent('wheel', { deltaY: -100 }))
    scrollTo(s.el, 0)
    f.hold()
    grow(s, 300)
    scrollTo(s.el, 300) // the host restores the old viewport after prepending rows
    expect(f.isAttached()).toBe(false)
    grow(s, 60)
    expect(s.el.scrollTop).toBe(300)
    s.el.dispatchEvent(new WheelEvent('wheel', { deltaY: 100 }))
    scrollTo(s.el, 400)
    expect(f.isAttached()).toBe(true)
    expect(s.el.scrollTop).toBe(460)
    f.dispose()
  })

  test('typing in the composer is not a scroll intent', () => {
    const s = fakeScroller()
    const input = document.createElement('textarea')
    s.el.appendChild(input)
    const f = new StickToBottom(s.el, undefined, env())
    grow(s, 0)
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true }))
    scrollTo(s.el, 1000) // layout moved it
    expect(f.isAttached()).toBe(true)
    expect(s.el.scrollTop).toBe(1500)
    f.dispose()
  })

  test('the scroller itself is observed, so a shorter viewport snaps back to the bottom', () => {
    const s = fakeScroller()
    const f = new StickToBottom(s.el, undefined, env())
    expect(observed).toContain(s.el)
    grow(s, 0)
    s.layout.viewport = 300 // the window got shorter: same content, bottom moved
    resizeCallbacks.forEach((cb) => cb())
    expect(s.el.scrollTop).toBe(1700)
    f.dispose()
  })

  test('a wheel that scrolls nothing (content fits, or a nested scroller) does not release', () => {
    const s = fakeScroller()
    const f = new StickToBottom(s.el, undefined, env())
    grow(s, 0)
    s.el.dispatchEvent(new WheelEvent('wheel', { deltaY: -100 }))
    expect(f.isAttached()).toBe(true)
    grow(s, 200)
    expect(s.el.scrollTop).toBe(1700)
    f.dispose()
  })

  test('a scrollbar drag that ends without pointerup does not leave later layout jumps counted as the user', () => {
    const s = fakeScroller()
    const f = new StickToBottom(s.el, undefined, env())
    grow(s, 0)
    s.el.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }))
    globalThis.dispatchEvent(new PointerEvent('pointercancel'))
    clock += 5000
    scrollTo(s.el, 1000) // layout, no user
    expect(f.isAttached()).toBe(true)
    f.dispose()
  })

  test('a scrollbar drag upward releases', () => {
    const s = fakeScroller()
    const f = new StickToBottom(s.el, undefined, env())
    grow(s, 0)
    s.el.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }))
    scrollTo(s.el, 900)
    expect(f.isAttached()).toBe(false)
    globalThis.dispatchEvent(new PointerEvent('pointerup'))
    f.dispose()
  })

  test('a slow trackpad scroll up (a few px per event) escapes the follower while tokens stream in', () => {
    const s = fakeScroller()
    const f = new StickToBottom(s.el, undefined, env())
    resizeCallbacks.forEach((cb) => cb())
    // Each frame the wheel moves the view up 6 px, then a token grows the content by 2 px.
    for (let i = 0; i < 60; i++) {
      clock += 16
      s.el.dispatchEvent(new WheelEvent('wheel', { deltaY: -6 }))
      scrollTo(s.el, s.el.scrollTop - 6)
      grow(s, 2)
    }
    expect(f.isAttached()).toBe(false)
    f.dispose()
  })
})
