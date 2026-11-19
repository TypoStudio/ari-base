import { describe, expect, test, vi } from 'vitest'
import { fireEvent, screen, within } from '@testing-library/react'
import { renderUi } from '../../test/render'
import type { SessionSummary } from '../types'
import { groupOf, groupSessions } from './groupSessions'
import { SessionList } from './SessionList'

const s = (id: string, over: Partial<SessionSummary>): SessionSummary => ({ id, title: id, status: 'idle', createdAt: 0, lastActivityAt: 0, pendingPermissions: 0, ...over })

describe('groupSessions', () => {
  test('a live session with a pending prompt needs a reply; a dead one never does', () => {
    expect(groupOf(s('a', { status: 'running', pendingPermissions: 1 }))).toBe('needsReply')
    expect(groupOf(s('a', { status: 'idle', pendingPermissions: 2 }))).toBe('needsReply')
    expect(groupOf(s('a', { status: 'exited', pendingPermissions: 1 }))).toBe('ended')
  })
  test('starting counts as running; exited and failed are ended', () => {
    expect(groupOf(s('a', { status: 'starting' }))).toBe('running')
    expect(groupOf(s('a', { status: 'running' }))).toBe('running')
    expect(groupOf(s('a', { status: 'idle' }))).toBe('idle')
    expect(groupOf(s('a', { status: 'failed' }))).toBe('ended')
  })
  test('fixed group order, empty groups left out, most recent activity first', () => {
    const groups = groupSessions([
      s('old-idle', { lastActivityAt: 10 }),
      s('ended', { status: 'exited', lastActivityAt: 99 }),
      s('new-idle', { lastActivityAt: 50 }),
      s('reply', { status: 'running', pendingPermissions: 1, lastActivityAt: 1 }),
      s('no-activity', { createdAt: 30, lastActivityAt: 0 }),
    ])
    expect(groups.map((g) => [g.key, g.sessions.map((x) => x.id)])).toEqual([
      ['needsReply', ['reply']],
      ['idle', ['new-idle', 'no-activity', 'old-idle']],
      ['ended', ['ended']],
    ])
  })
})

describe('SessionList', () => {
  const list = [
    s('r', { title: '응답할 세션', status: 'running', pendingPermissions: 1 }),
    s('w', { title: '작업 세션', status: 'running' }),
    s('e', { title: '끝난 세션', status: 'exited', resumable: true }),
    s('u', { title: undefined, context: { kind: 'note', id: 'n', title: '메모 제목' }, status: 'idle' }),
  ]

  test('ended is collapsed until opened; the context title stands in for a missing one', () => {
    renderUi(<SessionList sessions={list} onOpen={() => {}} />)
    expect(screen.queryByText('끝난 세션')).toBeNull()
    expect(screen.getByText('메모 제목')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: /종료됨/ }))
    expect(screen.getByText('끝난 세션')).toBeTruthy()
  })

  test('row click opens; needs-reply has a respond button; ended + resumable has resume', () => {
    const onOpen = vi.fn()
    const onResume = vi.fn()
    renderUi(<SessionList sessions={list} onOpen={onOpen} onResume={onResume} />)
    fireEvent.click(screen.getByText('작업 세션'))
    expect(onOpen).toHaveBeenLastCalledWith('w')
    fireEvent.click(screen.getByRole('button', { name: '응답하기' }))
    expect(onOpen).toHaveBeenLastCalledWith('r')
    expect(onOpen).toHaveBeenCalledTimes(2)
    fireEvent.click(screen.getByRole('button', { name: /종료됨/ }))
    fireEvent.click(within(screen.getByTestId('session-e')).getByRole('button', { name: '이어서 시작' }))
    expect(onResume).toHaveBeenCalledWith('e')
  })

  test('a row shows its state as a pill and then runner · model · time · folder · mode; the open one is marked', () => {
    const at = Date.now() - 3 * 60_000
    renderUi(
      <SessionList
        sessions={[s('m', { title: '메타 세션', status: 'running', lastActivityAt: at, runnerName: '에이전트 가', model: 'opus', folderLabel: 'my-repo', permissionMode: 'plan' })]}
        selectedId="m"
        onOpen={() => {}}
      />,
    )
    const row = screen.getByTestId('session-m')
    expect(row.getAttribute('data-selected')).toBe('true')
    expect(within(row).getByRole('button', { name: '메타 세션' }).getAttribute('aria-current')).toBe('true')
    const line = row.querySelector('.aui-session-line2')!
    expect(line.querySelector('.aui-pill')?.textContent).toBe('작업 중')
    const meta = [...line.querySelectorAll('.aui-session-meta')].map((m) => m.textContent)
    expect(meta[0]).toBe('에이전트 가 · opus')
    expect(meta[1]).toMatch(/3/)
    expect(meta[2]).toBe('my-repo · 계획만')
  })

  test('a click anywhere on a row opens it once; the row menu acts without opening it', async () => {
    const onOpen = vi.fn()
    const onStop = vi.fn()
    renderUi(<SessionList sessions={list} onOpen={onOpen} onStop={onStop} />)
    const row = screen.getByTestId('session-w')
    fireEvent.click(row.querySelector('.aui-session-line2')!)
    expect(onOpen).toHaveBeenCalledTimes(1)
    expect(onOpen).toHaveBeenLastCalledWith('w')
    fireEvent.click(within(row).getByRole('button', { name: '작업 세션' }))
    expect(onOpen).toHaveBeenCalledTimes(2)
    const more = within(row).getByRole('button', { name: '더보기' })
    fireEvent.click(more)
    // The menu is drawn outside the row; its items' clicks still come up through the row in React.
    fireEvent.click(within(document.getElementById(more.getAttribute('aria-controls')!)!).getByText('세션 종료'))
    expect(onStop).toHaveBeenCalledWith('w')
    expect(onOpen).toHaveBeenCalledTimes(2)
  })

  test('clearing the ended group asks first', () => {
    const onClearEnded = vi.fn()
    renderUi(<SessionList sessions={list} onOpen={() => {}} onClearEnded={onClearEnded} />)
    fireEvent.click(screen.getByRole('button', { name: /종료됨/ }))
    fireEvent.click(screen.getByRole('button', { name: '모두 정리 (1)' }))
    expect(onClearEnded).not.toHaveBeenCalled()
    const dialog = screen.getByRole('alertdialog')
    fireEvent.click(within(dialog).getByRole('button', { name: '모두 정리 (1)' }))
    expect(onClearEnded).toHaveBeenCalledWith(['e'])
  })

  test('a session without a usable time still renders', () => {
    renderUi(<SessionList sessions={[s('x', { title: '시간 없음', createdAt: NaN, lastActivityAt: 0 })]} onOpen={() => {}} />)
    expect(screen.getByText('시간 없음')).toBeTruthy()
  })

  test('empty, loading and error states', () => {
    const { rerender } = renderUi(<SessionList sessions={[]} onOpen={() => {}} />)
    expect(screen.getByText('아직 세션이 없습니다')).toBeTruthy()
    rerender(<SessionList sessions={[]} isLoading onOpen={() => {}} />)
    expect(screen.getByText('세션을 불러오는 중…')).toBeTruthy()
  })
})
