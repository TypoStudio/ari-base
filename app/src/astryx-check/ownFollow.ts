// Our own stick-to-bottom for ChatLayout's scroller, run beside Astryx's useChatStreamScroll.
//
// Astryx releases its lock on any scroll event that lowers scrollTop. In WebKit, layout alone can
// lower scrollTop (a streamed code block re-mounting at Markdown's collapse threshold), so the lock
// is released with no user input and is never re-taken. Here the lock is released only by a scroll
// that follows user input (wheel, touch, keys, scrollbar drag). A scroll that ends within
// ATTACH_PX of the bottom, from any source (including Astryx's scroll-to-bottom button), takes it
// back, and so does a user scroll *downward* that ends within REATTACH_PX (the bottom moves while
// an answer streams, so landing exactly on it is luck). While attached, every content resize snaps
// to the bottom before paint. `jumpToBottom` is for a "scroll to bottom" button.
import { useCallback, useEffect, useRef } from 'react'

const ATTACH_PX = 16
const REATTACH_PX = 160
const INTENT_MS = 400
const UP_KEYS = new Set(['ArrowUp', 'PageUp', 'Home', ' ']) // Space only with Shift

export function useOwnFollow(scroller: React.RefObject<HTMLElement | null>, enabled: boolean) {
  const attachRef = useRef<() => void>(() => {})
  useEffect(() => {
    const el = scroller.current
    if (!enabled || !el) return
    let attached = true
    let intentUntil = 0
    let dragging = false
    // Direction of the user's input when the event says it (wheel, keys); null for touch and
    // scrollbar drags, where only the position change tells. A layout jump that lands inside a
    // downward flick must not count as the user scrolling up.
    let intentDir: 'up' | 'down' | null = null
    let lastTop = el.scrollTop
    const distance = () => el.scrollHeight - el.scrollTop - el.clientHeight
    const snap = () => {
      if (attached && distance() > 0.5) el.scrollTop = el.scrollHeight - el.clientHeight
      lastTop = el.scrollTop
    }
    const intent = (dir: 'up' | 'down' | null) => {
      intentDir = dir
      intentUntil = performance.now() + INTENT_MS
    }
    const onWheel = (e: WheelEvent) => {
      if (e.deltaY < 0) attached = false
      if (e.deltaY !== 0) intent(e.deltaY < 0 ? 'up' : 'down')
    }
    const onTouch = () => intent(null)
    const onKey = (e: KeyboardEvent) => {
      if (e.target instanceof HTMLElement && e.target.isContentEditable) return
      if (UP_KEYS.has(e.key) && !(e.key === ' ' && !e.shiftKey)) intent('up')
      else if (['ArrowDown', 'PageDown', 'End', ' '].includes(e.key)) intent('down')
    }
    // A pointerdown on the scroller itself (not its content) is a scrollbar grab.
    const onPointerDown = (e: PointerEvent) => {
      if (e.target === el) (dragging = true), intent(null)
    }
    const onPointerUp = () => (dragging = false)
    const onScroll = () => {
      const top = el.scrollTop
      const movedUp = top < lastTop - 0.5
      lastTop = top
      const d = distance()
      if (d <= ATTACH_PX) {
        attached = true
        return
      }
      if (dragging || performance.now() < intentUntil) {
        // Only the user's own scroll decides: up releases, down near the bottom re-attaches.
        const userUp = intentDir === 'up' || (intentDir === null && movedUp)
        if (userUp) attached = false
        else if (d <= REATTACH_PX) (attached = true), snap()
        else if (movedUp) snap() // layout moved us up during a downward scroll
        return
      }
      snap() // layout moved us while attached: put it back
    }
    const ro = new ResizeObserver(snap)
    const observeChildren = () => Array.from(el.children).forEach((c) => ro.observe(c))
    observeChildren()
    const mo = new MutationObserver(observeChildren)
    mo.observe(el, { childList: true })
    el.addEventListener('wheel', onWheel, { passive: true })
    el.addEventListener('touchmove', onTouch, { passive: true })
    el.addEventListener('keydown', onKey)
    el.addEventListener('pointerdown', onPointerDown)
    window.addEventListener('pointerup', onPointerUp)
    el.addEventListener('scroll', onScroll, { passive: true })
    attachRef.current = () => {
      attached = true
      snap()
    }
    ;(window as unknown as { __ownFollow: () => boolean }).__ownFollow = () => attached
    return () => {
      attachRef.current = () => {}
      ro.disconnect()
      mo.disconnect()
      el.removeEventListener('wheel', onWheel)
      el.removeEventListener('touchmove', onTouch)
      el.removeEventListener('keydown', onKey)
      el.removeEventListener('pointerdown', onPointerDown)
      window.removeEventListener('pointerup', onPointerUp)
      el.removeEventListener('scroll', onScroll)
    }
  }, [scroller, enabled])
  return { jumpToBottom: useCallback(() => attachRef.current(), []) }
}
