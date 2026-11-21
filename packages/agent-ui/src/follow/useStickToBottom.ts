import { useCallback, useEffect, useRef, useState, type RefObject } from 'react'
import { StickToBottom } from './stickToBottom'

/** Attaches the follower to `scroller` while mounted; `attached` drives the "jump to latest" button. */
export function useStickToBottom(scroller: RefObject<HTMLElement | null>) {
  const follower = useRef<StickToBottom | null>(null)
  const [attached, setAttached] = useState(true)
  useEffect(() => {
    const el = scroller.current
    if (!el) return
    const f = new StickToBottom(el, setAttached)
    follower.current = f
    return () => {
      f.dispose()
      follower.current = null
    }
  }, [scroller])
  const jumpToBottom = useCallback(() => follower.current?.jumpToBottom(), [])
  const hold = useCallback(() => follower.current?.hold(), [])
  const contentChanged = useCallback(() => follower.current?.contentChanged(), [])
  return { attached, jumpToBottom, contentChanged, hold }
}
