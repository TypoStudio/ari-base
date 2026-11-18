// A floating, non-modal window: drag by the title bar, resize from any edge or corner, raise on press,
// maximise, close. Several can be open and overlap; nothing behind them is blocked. Astryx's Dialog is
// always modal (showModal + scroll lock + focus trap), so this is hand-built (P0 bench result).
import { useCallback, useEffect, useReducer, useRef, useState, type ReactNode } from 'react'
import { Icon } from '@astryxdesign/core/Icon'
import { IconButton } from '@astryxdesign/core/IconButton'
import { useT } from '../i18n/I18n'
import { MaximizeIcon, RestoreIcon } from '../icons'
import { EDGE_NAMES, edgesOf, moveRect, resizeRect, type EdgeName, type Rect, type Size, type SizeLimits, type TileMode } from './geometry'
import { emptyStack, placeWindows, stackReducer, type PlacedWindow } from './windowStack'

const IGNORE_DRAG = 'button, input, select, textarea, a, [contenteditable="true"], [role="button"]'
const DEFAULT_LIMITS: SizeLimits = { minW: 320, minH: 260 }

export interface FloatingWindowProps {
  title: ReactNode
  /** Accessible name when `title` is not plain text. */
  label?: string
  placed: PlacedWindow
  viewport: Size
  limits?: SizeLimits
  /** Extra controls in the title bar, before maximise/close. */
  titleActions?: ReactNode
  onRaise: () => void
  onRectChange: (rect: Rect) => void
  onToggleMaximize?: () => void
  onClose: () => void
  children: ReactNode
}

export function FloatingWindow({ title, label, placed, viewport, limits = DEFAULT_LIMITS, titleActions, onRaise, onRectChange, onToggleMaximize, onClose, children }: FloatingWindowProps) {
  const t = useT()
  const [live, setLive] = useState<Rect | null>(null) // the rectangle while a drag is in progress
  const rect = live ?? placed.rect
  const interactive = !placed.maximized
  // A gesture whose handle goes away mid-drag (maximise, close) never sees its pointerup: end it here.
  const endGesture = useRef<(() => void) | null>(null)
  useEffect(() => () => endGesture.current?.(), [])
  useEffect(() => {
    if (!interactive) endGesture.current?.()
  }, [interactive])

  const startGesture = (e: React.PointerEvent, apply: (to: { x: number; y: number }) => Rect) => {
    e.preventDefault()
    const el = e.currentTarget as HTMLElement
    el.setPointerCapture?.(e.pointerId)
    let last = rect
    const move = (m: PointerEvent) => {
      last = apply({ x: m.clientX, y: m.clientY })
      setLive(last)
    }
    const detach = () => {
      el.removeEventListener('pointermove', move)
      el.removeEventListener('pointerup', up)
      el.removeEventListener('pointercancel', up)
      endGesture.current = null
      setLive(null)
    }
    const up = () => {
      detach()
      if (last !== rect) onRectChange(last)
    }
    endGesture.current = detach
    el.addEventListener('pointermove', move)
    el.addEventListener('pointerup', up)
    el.addEventListener('pointercancel', up)
  }

  // Eight handles straddle the frame's edge (outside its rounded clip, so a corner is a full square
  // to grab in every engine) and sit above the title bar, so a press there resizes rather than drags.
  const onHandleDown = (name: EdgeName) => (e: React.PointerEvent) => {
    if (e.button !== 0) return
    e.stopPropagation()
    const edges = edgesOf(name)
    const from = { x: e.clientX, y: e.clientY }
    const start = rect
    startGesture(e, (to) => resizeRect(start, edges, from, to, limits, viewport))
  }
  const onTitleDown = (e: React.PointerEvent) => {
    if (e.button !== 0 || !interactive || (e.target as HTMLElement).closest(IGNORE_DRAG)) return
    const from = { x: e.clientX, y: e.clientY }
    const start = rect
    startGesture(e, (to) => moveRect(start, to.x - from.x, to.y - from.y, viewport))
  }
  return (
    <div
      className="aui-window"
      role="dialog"
      aria-modal="false"
      aria-label={label ?? (typeof title === 'string' ? title : undefined)}
      data-top={placed.isTop || undefined}
      data-maximized={placed.maximized || undefined}
      data-testid="floating-window"
      style={{ left: rect.x, top: rect.y, width: rect.w, height: rect.h, zIndex: 100 + placed.z }}
      onPointerDownCapture={(e) => e.button === 0 && onRaise()}
    >
      <div className="aui-window-frame">
      <div className="aui-window-title" onPointerDown={onTitleDown} onDoubleClick={(e) => !(e.target as HTMLElement).closest(IGNORE_DRAG) && onToggleMaximize?.()} data-testid="window-title">
        <span className="aui-window-title-text">{title}</span>
        {titleActions}
        {onToggleMaximize ? (
          <IconButton
            label={placed.maximized ? t('window.restore') : t('window.maximize')}
            tooltip={placed.maximized ? t('window.restore') : t('window.maximize')}
            icon={<Icon icon={placed.maximized ? RestoreIcon : MaximizeIcon} />}
            size="sm"
            variant="ghost"
            onClick={onToggleMaximize}
          />
        ) : null}
        <IconButton label={t('window.close')} tooltip={t('window.close')} icon={<Icon icon="close" />} size="sm" variant="ghost" onClick={onClose} />
      </div>
      <div className="aui-window-body">{children}</div>
      </div>
      {interactive ? EDGE_NAMES.map((n) => <div key={n} className="aui-window-handle" data-edge={n} onPointerDown={onHandleDown(n)} aria-hidden />) : null}
    </div>
  )
}

/** The viewport size, following window resizes. */
export function useViewport(): Size {
  const read = () => ({ w: typeof window === 'undefined' ? 1280 : window.innerWidth, h: typeof window === 'undefined' ? 800 : window.innerHeight })
  const [size, setSize] = useState(read)
  useEffect(() => {
    let frame = 0
    const on = () => {
      if (frame) return
      frame = requestAnimationFrame(() => {
        frame = 0
        setSize(read())
      })
    }
    window.addEventListener('resize', on)
    return () => {
      window.removeEventListener('resize', on)
      cancelAnimationFrame(frame)
    }
  }, [])
  return size
}

/** State for a set of floating windows; `placed` is ready to hand to each FloatingWindow. */
export function useWindowStack(defaultSize: Size = { w: 560, h: 640 }) {
  const viewport = useViewport()
  const [state, dispatch] = useReducer(stackReducer, emptyStack)
  const placed = placeWindows(state, viewport)
  return {
    viewport,
    windows: placed,
    tile: state.tile,
    open: useCallback((id: string, size?: Size) => dispatch({ type: 'open', id, size: size ?? defaultSize, viewport }), [defaultSize, viewport]),
    close: useCallback((id: string) => dispatch({ type: 'close', id }), []),
    raise: useCallback((id: string) => dispatch({ type: 'raise', id }), []),
    setRect: (id: string, rect: Rect) => dispatch({ type: 'setRect', id, rect, drawn: Object.fromEntries(placed.map((p) => [p.id, p.rect])) }),
    toggleMaximize: useCallback((id: string) => dispatch({ type: 'toggleMaximize', id }), []),
    setTile: useCallback((mode: TileMode | null) => dispatch({ type: 'tile', mode }), []),
  }
}
