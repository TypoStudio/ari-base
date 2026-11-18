// Geometry of the floating chat windows: moving, resizing from any edge or corner, keeping a window reachable, cascading new windows and tiling several.
//
// Ported from the logic of the Vue app's `utils/edgeResize.ts`, `directives/dragHandle.ts`
// (`fitBox`), `composables/useResizableDialog.ts` (`clamp`) and `utils/dialogWindows.ts`
// (`cascadeOffset`, `applyTiles`). Pure functions over plain rectangles so the maths is testable
// without a layout engine; `FloatingWindow` and `useWindowStack` apply them to the DOM.

export interface Rect {
  x: number
  y: number
  w: number
  h: number
}

export interface Size {
  w: number
  h: number
}

export interface Edges {
  n: boolean
  s: boolean
  w: boolean
  e: boolean
}

export interface SizeLimits {
  minW: number
  minH: number
  maxW?: number
  maxH?: number
}

/** How far each new window is shifted from the one before. */
export const CASCADE_PX = 28
/** Gap between tiles and around the screen edge. */
export const TILE_GAP = 8

export type EdgeName = 'n' | 's' | 'e' | 'w' | 'ne' | 'nw' | 'se' | 'sw'
export const EDGE_NAMES: readonly EdgeName[] = ['n', 's', 'e', 'w', 'ne', 'nw', 'se', 'sw']

export function edgesOf(name: EdgeName): Edges {
  return { n: name.includes('n'), s: name.includes('s'), e: name.includes('e'), w: name.includes('w') }
}

const clamp = (v: number, lo: number, hi: number) => Math.min(Math.max(v, lo), hi)

/**
 * The rectangle after dragging `edges` of `start` from pointer `from` to pointer `to`. The pointer
 * is kept inside the viewport, so an edge cannot be dragged off screen; the opposite edge stays put.
 */
export function resizeRect(start: Rect, edges: Edges, from: { x: number; y: number }, to: { x: number; y: number }, limits: SizeLimits, viewport: Size): Rect {
  const x = clamp(to.x, 0, viewport.w)
  const y = clamp(to.y, 0, viewport.h)
  const dx = x - from.x
  const dy = y - from.y
  const maxW = Math.min(limits.maxW ?? Infinity, viewport.w)
  const maxH = Math.min(limits.maxH ?? Infinity, viewport.h)
  const clampW = (w: number) => clamp(w, Math.min(limits.minW, maxW), maxW)
  const clampH = (h: number) => clamp(h, Math.min(limits.minH, maxH), maxH)
  const out = { ...start }
  if (edges.e) out.w = clampW(start.w + dx)
  if (edges.s) out.h = clampH(start.h + dy)
  if (edges.w) {
    out.w = clampW(start.w - dx)
    out.x = start.x + start.w - out.w
  }
  if (edges.n) {
    out.h = clampH(start.h - dy)
    out.y = start.y + start.h - out.h
  }
  return out
}

/**
 * Where a window dragged by its title bar lands: the whole window stays on screen (the same rule
 * `fitRect` draws by, so nothing jumps on release); when it is larger than the viewport the top-left
 * corner wins, so the title bar and close button stay reachable.
 */
export function moveRect(start: Rect, dx: number, dy: number, viewport: Size): Rect {
  return fitRect({ ...start, x: start.x + dx, y: start.y + dy }, viewport)
}

/**
 * The rectangle a window is drawn at in a viewport of this size. The size is capped to the viewport
 * and the window moved fully inside; when it does not fit, the top-left corner wins so the title bar
 * and its close button stay reachable. The stored rectangle is left alone, so a window pushed in by a
 * small viewport returns to where the user put it when the viewport grows again.
 */
export function fitRect(r: Rect, viewport: Size): Rect {
  const w = Math.min(r.w, viewport.w)
  const h = Math.min(r.h, viewport.h)
  return { w, h, x: clamp(r.x, 0, Math.max(viewport.w - w, 0)), y: clamp(r.y, 0, Math.max(viewport.h - h, 0)) }
}

/** Offset for the window opened while `openCount` others are open — eight steps, then round again. */
export function cascadeOffset(openCount: number): number {
  return (openCount % 8) * CASCADE_PX
}

export type TileMode = 'grid' | 'columns'

/**
 * Rectangles for `n` windows: `grid` fills rows and columns (ceil(sqrt(n)) columns), `columns` puts
 * them side by side at full height. `reserveBottom` keeps room free under the tiles (an arrange bar).
 */
export function tileRects(n: number, mode: TileMode, viewport: Size, reserveBottom = 0): Rect[] {
  if (n <= 0) return []
  const cols = mode === 'columns' ? n : Math.ceil(Math.sqrt(n))
  const rows = Math.ceil(n / cols)
  const cellW = Math.floor((viewport.w - TILE_GAP * (cols + 1)) / cols)
  const cellH = Math.floor((viewport.h - reserveBottom - TILE_GAP * (rows + 1)) / rows)
  return Array.from({ length: n }, (_, i) => {
    const col = i % cols
    const row = Math.floor(i / cols)
    return { x: TILE_GAP + col * (cellW + TILE_GAP), y: TILE_GAP + row * (cellH + TILE_GAP), w: cellW, h: cellH }
  })
}
