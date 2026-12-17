// The timeline over the store's rows, not only over hand-made view models.
import { expect, test, vi } from 'vitest'
import { act, fireEvent, screen, within } from '@testing-library/react'
import { normalizeEvent } from '@ari/agent-client'
import { renderUi } from '../../test/render'
import { translator } from '../i18n/I18n'
import { toTimelineItems } from '../adapter/viewModels'
import { ChatTimeline } from './ChatTimeline'
import type { TimelineItem } from '../types'

const input = { file_path: '/w/a.ts', old_string: 'const a = 1\nconst b = 2', new_string: 'const a = 1\nconst b = 3' }

test('an Edit call shows its +/− diff whether it comes from a view model or from the store (relay event)', () => {
  const direct: TimelineItem = { kind: 'tool', key: 't1', name: 'Edit', input, result: 'ok', resultOk: true }
  const a = renderUi(<ChatTimeline items={[direct]} />)
  expect(a.container.textContent).toMatch(/\+1/)
  a.unmount()

  const rows = normalizeEvent({ type: 'relay', channel: 'tool-call', toolName: 'Edit', toolUseId: 'u1', input }).map((i) => ({ ...i, key: 't1', result: 'ok', resultOk: true }))
  const b = renderUi(<ChatTimeline items={toTimelineItems(rows, translator('ko'))} />)
  expect(b.container.textContent).toMatch(/\+1/)
  // The row's subject is the path, not the first formatted line.
  expect(b.container.textContent).not.toMatch(/file_path:/)
})

test('a single call is a row with its name, subject and state; its detail opens underneath', () => {
  const call: TimelineItem = { kind: 'tool', key: 'c', name: 'Bash', input: { command: 'yarn test', timeout: 5 }, result: 'ok 12 tests', resultOk: true, durationMs: 1200 }
  const { container, rerender } = renderUi(<ChatTimeline items={[call]} />)
  const row = screen.getByRole('button', { name: /Bash/ })
  expect(row.textContent).toContain('yarn test')
  expect(row.textContent).toContain('1.2s')
  expect(within(row).getByText('완료')).toBeTruthy()
  expect(row.getAttribute('aria-expanded')).toBe('false')
  expect(container.querySelector('.aui-tool-detail')).toBeNull()
  fireEvent.click(row)
  expect(row.getAttribute('aria-expanded')).toBe('true')
  const detail = container.querySelector('.aui-tool-detail')!
  // Attached to its row: the next thing in the same block.
  expect(row.nextElementSibling).toBe(detail)
  expect(detail.textContent).toContain('command: yarn test')
  expect(detail.textContent).toContain('ok 12 tests')
  // A failed call and one still running say so.
  rerender(<ChatTimeline items={[{ ...call, resultOk: false }]} />)
  expect(screen.getByText('실패')).toBeTruthy()
  rerender(<ChatTimeline items={[{ ...call, result: undefined, resultOk: undefined }]} />)
  expect(screen.getByText('실행 중')).toBeTruthy()
})

test('two or more finished calls in a row fold into one row that opens into the calls', () => {
  const calls: TimelineItem[] = [
    { kind: 'tool', key: 'a', name: 'Read', input: { file_path: 'a.ts' }, result: 'x', resultOk: true },
    { kind: 'tool', key: 'b', name: 'Bash', input: { command: 'yarn test' }, result: 'boom', resultOk: false },
  ]
  renderUi(<ChatTimeline items={calls} />)
  const group = screen.getByRole('button', { name: /명령 1개 실행 · 1번 읽기·검색/ })
  expect(within(group).getByText('1개 실패')).toBeTruthy()
  expect(screen.queryByText('yarn test')).toBeNull()
  fireEvent.click(group)
  expect(screen.getByRole('button', { name: /Read/ })).toBeTruthy()
  expect(screen.getByRole('button', { name: /Bash/ }).textContent).toContain('yarn test')
})

test('messages are bubbles without a sender name, thinking is labelled, and a turn ends with no line', () => {
  const items: TimelineItem[] = [
    { kind: 'user', key: 'u', text: '고쳐 주세요' },
    { kind: 'thinking', key: 't', text: '먼저 읽어 봅니다' },
    { kind: 'assistant', key: 'a', text: '고쳤습니다' },
    { kind: 'turnEnd', key: 'e1', outcome: 'completed' },
    { kind: 'turnEnd', key: 'e2', outcome: 'interrupted' },
    { kind: 'denied', key: 'd', toolName: 'Edit', text: '허용되지 않았습니다' },
  ]
  const { container } = renderUi(<ChatTimeline items={items} />)
  expect(container.querySelector('.aui-msg-user')?.textContent).toBe('고쳐 주세요')
  expect(container.querySelector('.aui-msg-assistant')?.textContent).toBe('고쳤습니다')
  expect(container.querySelector('.aui-thinking')?.textContent).toBe('생각 중먼저 읽어 봅니다')
  expect(screen.queryAllByRole('separator')).toEqual([])
  expect([...container.querySelectorAll('.aui-turn-took')].map((e) => e.textContent)).toEqual(['중단됨'])
  expect(screen.getByText('권한 거부').parentElement?.textContent).toBe('권한 거부Edit허용되지 않았습니다')
})

test('where a turn ends, a small note says why it did not finish and how long it worked; no line', () => {
  const items: TimelineItem[] = [
    { kind: 'assistant', key: 'a', text: '답' },
    { kind: 'turnEnd', key: 'e1', outcome: 'completed', durationMs: 4_230 },
    { kind: 'turnEnd', key: 'e2', outcome: 'completed', durationMs: 65_400 },
    { kind: 'turnEnd', key: 'e3', outcome: 'interrupted', durationMs: 12_000 },
    { kind: 'turnEnd', key: 'e4', outcome: 'failed' },
  ]
  const { container } = renderUi(<ChatTimeline items={items} />)
  expect(screen.queryAllByRole('separator')).toEqual([])
  expect([...container.querySelectorAll('.aui-turn-took')].map((e) => e.textContent)).toEqual([
    '작업 시간 4.2초',
    '작업 시간 1분 5초',
    '중단됨 · 작업 시간 12초',
    '이 턴은 실패했습니다',
  ])
  // Right under the answer it belongs to.
  expect(container.querySelector('.aui-msg-row')?.nextElementSibling?.className).toBe('aui-turn-took')
})

test('a person’s message keeps every line break they typed and is drawn as Markdown', () => {
  const items: TimelineItem[] = [{ kind: 'user', key: 'u', text: '첫 줄\n둘째 줄\n\n**굵게** 와 `코드`\n- 하나\n- 둘' }]
  const { container } = renderUi(<ChatTimeline items={items} />)
  const bubble = container.querySelector('.aui-msg-user')!
  expect(bubble.querySelectorAll('br').length).toBeGreaterThanOrEqual(1)
  expect(bubble.querySelector('strong')?.textContent).toBe('굵게')
  expect(bubble.querySelector('code')?.textContent).toBe('코드')
  expect(bubble.querySelectorAll('li')).toHaveLength(2)
})

test('the copy button puts the rendered message on the clipboard as HTML, with the Markdown as plain text', async () => {
  const written: Array<Record<string, Blob>> = []
  const writeText = vi.fn(async () => {})
  class FakeItem {
    constructor(readonly parts: Record<string, Blob>) {}
  }
  vi.stubGlobal('ClipboardItem', FakeItem)
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { write: async (items: FakeItem[]) => void written.push(items[0]!.parts), writeText } })
  try {
    const text = '**굵게**\n다음 줄'
    renderUi(<ChatTimeline items={[{ kind: 'assistant', key: 'a', text }, { kind: 'user', key: 'u', text: '- 하나' }]} />)
    const buttons = screen.getAllByRole('button', { name: '복사' })
    expect(buttons).toHaveLength(2)
    await act(async () => fireEvent.click(buttons[0]!))
    const html = await written[0]!['text/html']!.text()
    expect(html).toContain('<strong>굵게</strong>')
    expect(html).not.toMatch(/class=|style=/)
    expect(await written[0]!['text/plain']!.text()).toBe(text)
    expect(screen.getByRole('button', { name: '복사됨' })).toBeTruthy()
    expect(writeText).not.toHaveBeenCalled()
  } finally {
    vi.unstubAllGlobals()
    Reflect.deleteProperty(navigator, 'clipboard')
  }
})

test('a streaming answer has no copy button until it is finished', () => {
  renderUi(<ChatTimeline items={[{ kind: 'assistant', key: 'a', text: '쓰는 중', streaming: true }]} />)
  expect(screen.queryByRole('button', { name: '복사' })).toBeNull()
})
