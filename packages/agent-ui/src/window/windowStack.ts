// Several floating windows: which are open, where, and in what order (dialogWindows.ts + modalStack).
// A reducer so the stacking, cascading, maximising and tiling rules are testable without React.
import { cascadeOffset, fitRect, tileRects, type Rect, type Size, type TileMode } from './geometry'

export interface WindowState {
  id: string
  /** Where the user put it. Drawn through `fitRect`, so a small viewport never loses it. */
  rect: Rect
  maximized: boolean
}

export interface StackState {
  /** In opening order — the window list. */
  windows: WindowState[]
  /** Back to front. */
  order: string[]
  tile: TileMode | null
}

export type StackAction =
  | { type: 'open'; id: string; size: Size; viewport: Size; origin?: { x: number; y: number } }
  | { type: 'close'; id: string }
  | { type: 'raise'; id: string }
  /** `drawn`: where every window is drawn now — needed when the move ends a tiled arrangement. */
  | { type: 'setRect'; id: string; rect: Rect; drawn?: Record<string, Rect> }
  | { type: 'toggleMaximize'; id: string }
  | { type: 'tile'; mode: TileMode | null }

export const emptyStack: StackState = { windows: [], order: [], tile: null }

const raise = (order: string[], id: string) => [...order.filter((x) => x !== id), id]

export function stackReducer(s: StackState, a: StackAction): StackState {
  switch (a.type) {
    case 'open': {
      if (s.windows.some((w) => w.id === a.id)) return { ...s, order: raise(s.order, a.id) }
      // Opened in the middle, shifted by the cascade step so it does not land exactly on the last one.
      const off = cascadeOffset(s.windows.length)
      const base = a.origin ?? { x: Math.max(0, (a.viewport.w - a.size.w) / 2 - 3.5 * 28), y: Math.max(0, (a.viewport.h - a.size.h) / 2 - 3.5 * 28) }
      const rect = fitRect({ x: base.x + off, y: base.y + off, w: a.size.w, h: a.size.h }, a.viewport)
      // A window opened while another is maximised would land behind it: bring the others back.
      const windows = s.windows.map((w) => (w.maximized ? { ...w, maximized: false } : w))
      return { ...s, windows: [...windows, { id: a.id, rect, maximized: false }], order: [...s.order, a.id] }
    }
    case 'close': {
      const windows = s.windows.filter((w) => w.id !== a.id)
      // One window left is not an arrangement.
      return { windows, order: s.order.filter((x) => x !== a.id), tile: windows.length < 2 ? null : s.tile }
    }
    case 'raise':
      return s.order[s.order.length - 1] === a.id ? s : { ...s, order: raise(s.order, a.id) }
    case 'setRect':
      // Moving or resizing a tile takes the windows out of the arrangement, each where it is drawn now.
      return {
        ...s,
        tile: null,
        windows: s.windows.map((w) => (w.id === a.id ? { ...w, rect: a.rect, maximized: false } : s.tile && a.drawn?.[w.id] ? { ...w, rect: a.drawn[w.id]! } : w)),
      }
    case 'toggleMaximize':
      return {
        ...s,
        order: raise(s.order, a.id),
        windows: s.windows.map((w) => (w.id === a.id ? { ...w, maximized: !w.maximized } : { ...w, maximized: false })),
      }
    case 'tile':
      if (a.mode && s.windows.length < 2) return s
      return { ...s, tile: s.tile === a.mode ? null : a.mode, windows: s.windows.map((w) => ({ ...w, maximized: false })) }
  }
}

export interface PlacedWindow {
  id: string
  rect: Rect
  z: number
  maximized: boolean
  isTop: boolean
}

/** Where each window is drawn in this viewport: maximised, tiled, or its own rectangle fitted on screen. */
export function placeWindows(s: StackState, viewport: Size, reserveBottom = 0): PlacedWindow[] {
  const tiles = s.tile ? tileRects(s.windows.length, s.tile, viewport, reserveBottom) : null
  const top = s.order[s.order.length - 1]
  return s.windows.map((w, i) => ({
    id: w.id,
    rect: w.maximized ? { x: 0, y: 0, w: viewport.w, h: viewport.h } : tiles ? tiles[i]! : fitRect(w.rect, viewport),
    z: s.order.indexOf(w.id),
    maximized: w.maximized,
    isTop: w.id === top,
  }))
}
