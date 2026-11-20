// The floating window as a component (its geometry and stack are window.test.ts): title bar
// buttons, raise on press, drag by the title, resize from a handle, and what a maximised window
// no longer offers.
import { describe, expect, test, vi } from 'vitest'
import { fireEvent, screen, within } from '@testing-library/react'
import { renderUi } from '../../test/render'
import { FloatingWindow, type FloatingWindowProps } from './FloatingWindow'

const VP = { w: 1000, h: 800 }
const RECT = { x: 100, y: 100, w: 400, h: 300 }

function show(over: Partial<FloatingWindowProps> = {}) {
  const props = {
    title: '대화',
    placed: { id: 'a', rect: RECT, z: 2, maximized: false, isTop: true },
    viewport: VP,
    onRaise: vi.fn(),
    onRectChange: vi.fn(),
    onToggleMaximize: vi.fn(),
    onClose: vi.fn(),
    children: <p>본문</p>,
    ...over,
  }
  renderUi(<FloatingWindow {...props} />)
  return props
}

describe('FloatingWindow', () => {
  test('a non-modal dialog named by its title, drawn at its rectangle above the page', () => {
    show()
    const win = screen.getByRole('dialog', { name: '대화' })
    expect(win.getAttribute('aria-modal')).toBe('false')
    expect(win.style.left).toBe('100px')
    expect(win.style.width).toBe('400px')
    expect(win.style.zIndex).toBe('102')
    expect(win.dataset['top']).toBe('true')
    expect(within(win).getByText('본문')).toBeTruthy()
    expect(win.querySelectorAll('.aui-window-handle')).toHaveLength(8)
  })

  test('close and maximise are the title bar buttons; a double click on the title maximises too', () => {
    const p = show()
    fireEvent.click(screen.getByRole('button', { name: '닫기' }))
    expect(p.onClose).toHaveBeenCalledTimes(1)
    fireEvent.click(screen.getByRole('button', { name: '크게 보기' }))
    fireEvent.doubleClick(screen.getByTestId('window-title'))
    expect(p.onToggleMaximize).toHaveBeenCalledTimes(2)
    // A double click on a button in the title bar is that button's, not the title's.
    fireEvent.doubleClick(screen.getByRole('button', { name: '닫기' }))
    expect(p.onToggleMaximize).toHaveBeenCalledTimes(2)
  })

  test('no maximise button when the owner gives no onToggleMaximize', () => {
    show({ onToggleMaximize: undefined })
    expect(screen.queryByRole('button', { name: '크게 보기' })).toBeNull()
    expect(screen.getByRole('button', { name: '닫기' })).toBeTruthy()
  })

  test('a primary press anywhere raises it; another button does not', () => {
    const p = show()
    fireEvent.pointerDown(screen.getByText('본문'), { button: 0 })
    fireEvent.pointerDown(screen.getByText('본문'), { button: 2 })
    expect(p.onRaise).toHaveBeenCalledTimes(1)
  })

  test('dragging the title moves the window, kept on screen, and reports once on release', () => {
    const p = show()
    const title = screen.getByTestId('window-title')
    fireEvent.pointerDown(title, { button: 0, clientX: 200, clientY: 110, pointerId: 1 })
    fireEvent.pointerMove(title, { clientX: 230, clientY: 150, pointerId: 1 })
    expect(screen.getByRole('dialog').style.left).toBe('130px')
    fireEvent.pointerMove(title, { clientX: 5000, clientY: 150, pointerId: 1 })
    expect(p.onRectChange).not.toHaveBeenCalled()
    fireEvent.pointerUp(title, { pointerId: 1 })
    expect(p.onRectChange).toHaveBeenCalledTimes(1)
    expect(p.onRectChange).toHaveBeenCalledWith({ ...RECT, x: VP.w - RECT.w, y: 140 })
  })

  test('a press on a title bar button does not start a drag', () => {
    const p = show()
    const close = screen.getByRole('button', { name: '닫기' })
    fireEvent.pointerDown(close, { button: 0, clientX: 480, clientY: 110 })
    fireEvent.pointerMove(close, { clientX: 300, clientY: 300 })
    fireEvent.pointerUp(close)
    expect(p.onRectChange).not.toHaveBeenCalled()
  })

  test('the south-east handle resizes from the far corner', () => {
    const p = show()
    const handle = screen.getByRole('dialog').querySelector('[data-edge="se"]')!
    fireEvent.pointerDown(handle, { button: 0, clientX: 500, clientY: 400, pointerId: 1 })
    fireEvent.pointerMove(handle, { clientX: 560, clientY: 450, pointerId: 1 })
    fireEvent.pointerUp(handle, { pointerId: 1 })
    expect(p.onRectChange).toHaveBeenCalledWith({ x: 100, y: 100, w: 460, h: 350 })
  })

  test('maximised: no handles, the title does not drag, and the button restores', () => {
    const p = show({ placed: { id: 'a', rect: { x: 0, y: 0, w: VP.w, h: VP.h }, z: 0, maximized: true, isTop: false } })
    const win = screen.getByRole('dialog')
    expect(win.querySelectorAll('.aui-window-handle')).toHaveLength(0)
    expect(win.dataset['maximized']).toBe('true')
    const title = screen.getByTestId('window-title')
    fireEvent.pointerDown(title, { button: 0, clientX: 200, clientY: 10 })
    fireEvent.pointerMove(title, { clientX: 300, clientY: 100 })
    fireEvent.pointerUp(title)
    expect(p.onRectChange).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: '원래 크기로' }))
    expect(p.onToggleMaximize).toHaveBeenCalledTimes(1)
  })
})
