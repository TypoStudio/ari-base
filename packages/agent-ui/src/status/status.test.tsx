import { describe, expect, test, vi } from 'vitest'
import { fireEvent, screen, within } from '@testing-library/react'
import { renderUi } from '../../test/render'
import { TargetStatusChip } from './TargetStatusChip'
import { Toasts } from './Toasts'

describe('TargetStatusChip', () => {
  test('offline statuses offer reconnect when the host supplies it; online ones do not', () => {
    const onReconnect = vi.fn()
    const { rerender } = renderUi(<TargetStatusChip status="disconnected" onReconnect={onReconnect} />)
    expect(screen.getByTestId('target-chip').textContent).toContain('연결 안 됨')
    fireEvent.click(screen.getByRole('button', { name: '다시 연결' }))
    expect(onReconnect).toHaveBeenCalledTimes(1)
    rerender(<TargetStatusChip status="direct" onReconnect={onReconnect} />)
    expect(screen.queryByRole('button', { name: '다시 연결' })).toBeNull()
  })
})

describe('Toasts', () => {
  test('open runs the action and dismisses; close only dismisses; nothing hides on its own', () => {
    vi.useFakeTimers()
    const onOpen = vi.fn()
    const onDismiss = vi.fn()
    renderUi(
      <Toasts
        toasts={[
          { id: 'a', source: 'session', title: '작업 완료', hasAction: true },
          { id: 'b', source: 'session', title: '승인 대기', asks: true, hasAction: true },
          { id: 'c', source: 'notice', title: '알림만' },
        ]}
        onOpen={onOpen}
        onDismiss={onDismiss}
      />,
    )
    vi.advanceTimersByTime(60_000)
    expect(onDismiss).not.toHaveBeenCalled()
    const stack = screen.getByTestId('toasts')
    fireEvent.click(within(stack).getByRole('button', { name: '응답하기' }))
    expect(onOpen).toHaveBeenCalledWith('b')
    expect(onDismiss).toHaveBeenCalledWith('b')
    expect(within(stack).getAllByRole('button', { name: '열기' })).toHaveLength(1)
    vi.useRealTimers()
  })
})
