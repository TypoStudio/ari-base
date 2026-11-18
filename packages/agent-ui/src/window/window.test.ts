import { describe, expect, test } from 'vitest'
import { cascadeOffset, edgesOf, fitRect, moveRect, resizeRect, tileRects, TILE_GAP, type Rect } from './geometry'
import { emptyStack, placeWindows, stackReducer, type StackState } from './windowStack'

const VP = { w: 1000, h: 800 }
const R: Rect = { x: 100, y: 100, w: 400, h: 300 }
const LIM = { minW: 320, minH: 260 }
const at = (x: number, y: number) => ({ x, y })

describe('resizeRect', () => {
  test('the east and south edges grow from the far corner; the opposite edges stay put', () => {
    expect(resizeRect(R, edgesOf('se'), at(500, 400), at(560, 450), LIM, VP)).toEqual({ x: 100, y: 100, w: 460, h: 350 })
  })
  test('the north-west corner moves x/y and keeps the south-east corner fixed', () => {
    const r = resizeRect(R, edgesOf('nw'), at(100, 100), at(60, 70), LIM, VP)
    expect(r).toEqual({ x: 60, y: 70, w: 440, h: 330 })
    expect(r.x + r.w).toBe(R.x + R.w)
    expect(r.y + r.h).toBe(R.y + R.h)
  })
  test('minimum size holds, and the dragged edge stops instead of pushing the window', () => {
    const r = resizeRect(R, edgesOf('nw'), at(100, 100), at(400, 400), LIM, VP)
    expect(r).toEqual({ x: 180, y: 140, w: 320, h: 260 })
  })
  test('the pointer is kept inside the viewport, so an edge cannot leave the screen', () => {
    expect(resizeRect(R, edgesOf('e'), at(500, 200), at(5000, 200), LIM, VP)).toEqual({ ...R, w: 900 })
    expect(resizeRect(R, edgesOf('n'), at(300, 100), at(300, -500), LIM, VP)).toEqual({ ...R, y: 0, h: 400 })
  })
  test('a single edge leaves the other axis alone', () => {
    expect(resizeRect(R, edgesOf('w'), at(100, 200), at(80, 900), LIM, VP)).toEqual({ ...R, x: 80, w: 420 })
  })
})

describe('moveRect / fitRect', () => {
  test('a dragged window stays fully on screen, by the same rule it is drawn with', () => {
    expect(moveRect(R, -5000, -5000, VP)).toEqual({ ...R, x: 0, y: 0 })
    expect(moveRect(R, 5000, 5000, VP)).toEqual({ ...R, x: VP.w - R.w, y: VP.h - R.h })
    expect(moveRect(R, 30, 40, VP)).toEqual({ ...R, x: 130, y: 140 })
    const big = { x: 0, y: 0, w: 1200, h: 900 }
    expect(moveRect(big, 300, 300, VP)).toEqual(fitRect(big, VP))
  })
  test('drawn rectangles are pulled fully inside; when too big, the top-left corner wins', () => {
    expect(fitRect({ x: 900, y: 700, w: 400, h: 300 }, VP)).toEqual({ x: 600, y: 500, w: 400, h: 300 })
    expect(fitRect({ x: -50, y: 200, w: 1400, h: 900 }, VP)).toEqual({ x: 0, y: 0, w: 1000, h: 800 })
  })
  test('cascade steps eight times and starts again', () => {
    expect([0, 1, 7, 8, 9].map(cascadeOffset)).toEqual([0, 28, 196, 0, 28])
  })
  test('tiles: grid is ceil(sqrt(n)) columns, columns is one row; gaps all round', () => {
    const grid = tileRects(3, 'grid', VP)
    expect(grid).toHaveLength(3)
    expect(grid[0]).toEqual({ x: TILE_GAP, y: TILE_GAP, w: 488, h: 388 })
    expect(grid[2]!.y).toBe(TILE_GAP * 2 + 388)
    const cols = tileRects(3, 'columns', VP)
    expect(cols.every((r) => r.y === TILE_GAP && r.h === VP.h - 2 * TILE_GAP)).toBe(true)
    expect(cols[2]!.x + cols[2]!.w).toBeLessThanOrEqual(VP.w - TILE_GAP)
  })
})

describe('window stack', () => {
  const open = (s: StackState, id: string) => stackReducer(s, { type: 'open', id, size: { w: 400, h: 300 }, viewport: VP })
  test('new windows cascade and go on top; reopening raises instead of duplicating', () => {
    let s = open(open(emptyStack, 'a'), 'b')
    const [a, b] = s.windows
    expect(b!.rect.x - a!.rect.x).toBe(28)
    expect(s.order).toEqual(['a', 'b'])
    s = open(s, 'a')
    expect(s.windows).toHaveLength(2)
    expect(s.order).toEqual(['b', 'a'])
  })
  test('raise, close, and z order in the placement', () => {
    let s = open(open(open(emptyStack, 'a'), 'b'), 'c')
    s = stackReducer(s, { type: 'raise', id: 'a' })
    const placed = placeWindows(s, VP)
    expect(placed.find((p) => p.id === 'a')).toMatchObject({ isTop: true, z: 2 })
    s = stackReducer(s, { type: 'close', id: 'a' })
    expect(s.order).toEqual(['b', 'c'])
  })
  test('maximise covers the viewport; only one window is maximised; opening another brings it back', () => {
    let s = open(open(emptyStack, 'a'), 'b')
    s = stackReducer(s, { type: 'toggleMaximize', id: 'a' })
    expect(placeWindows(s, VP).find((p) => p.id === 'a')!.rect).toEqual({ x: 0, y: 0, ...{ w: VP.w, h: VP.h } })
    s = stackReducer(s, { type: 'toggleMaximize', id: 'b' })
    expect(s.windows.map((w) => w.maximized)).toEqual([false, true])
    s = open(s, 'c')
    expect(s.windows.some((w) => w.maximized)).toBe(false)
  })
  test('tiling needs two windows, ends when one is left, and a drag ends it keeping where each was drawn', () => {
    let s = open(emptyStack, 'a')
    expect(stackReducer(s, { type: 'tile', mode: 'grid' }).tile).toBeNull()
    s = open(s, 'b')
    s = stackReducer(s, { type: 'tile', mode: 'columns' })
    const drawn = Object.fromEntries(placeWindows(s, VP).map((p) => [p.id, p.rect]))
    const moved = stackReducer(s, { type: 'setRect', id: 'a', rect: { x: 5, y: 5, w: 400, h: 300 }, drawn })
    expect(moved.tile).toBeNull()
    expect(moved.windows[1]!.rect).toEqual(drawn.b)
    expect(stackReducer(s, { type: 'close', id: 'a' }).tile).toBeNull()
  })
  test('a window pushed outside a shrunken viewport is drawn inside it and returns to its place when it grows', () => {
    const s = stackReducer(open(emptyStack, 'a'), { type: 'setRect', id: 'a', rect: { x: 700, y: 500, w: 400, h: 300 } })
    expect(placeWindows(s, { w: 800, h: 600 })[0]!.rect).toEqual({ x: 400, y: 300, w: 400, h: 300 })
    expect(placeWindows(s, { w: 1400, h: 900 })[0]!.rect).toEqual({ x: 700, y: 500, w: 400, h: 300 })
  })
  test('a window larger than the viewport keeps its top-left corner on screen and its stored size', () => {
    const s = stackReducer(open(emptyStack, 'a'), { type: 'setRect', id: 'a', rect: { x: 100, y: 80, w: 1000, h: 700 } })
    const r = placeWindows(s, { w: 800, h: 600 })[0]!.rect
    expect(r.x).toBeGreaterThanOrEqual(0)
    expect(r.y).toBeGreaterThanOrEqual(0)
    expect(r.w).toBeGreaterThan(0)
    expect(r.h).toBeGreaterThan(0)
    expect(placeWindows(s, { w: 1400, h: 900 })[0]!.rect).toEqual({ x: 100, y: 80, w: 1000, h: 700 })
  })
})
