// The timeline over the store's rows, not only over hand-made view models.
import { expect, test, vi } from 'vitest'
import { act, fireEvent, screen, within } from '@testing-library/react'
import { normalizeEvent } from '@ari/agent-client'
import { renderUi } from '../../test/render'
import { translator } from '../i18n/I18n'
import { toTimelineItems } from '../adapter/viewModels'
import { ChatTimeline } from './ChatTimeline'
import { localDocuments } from '../artifact/localDocuments'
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
  expect(within(row).getByText('완료')).toBeTruthy() // said to a screen reader; the eye has the row's icon
  expect(row.getAttribute('aria-expanded')).toBe('false')
  expect(container.querySelector('.aui-tool-detail')).toBeNull()
  fireEvent.click(row)
  expect(row.getAttribute('aria-expanded')).toBe('true')
  const detail = container.querySelector('.aui-tool-detail')!
  // Attached to its row: right under it.
  expect(row.nextElementSibling?.contains(detail)).toBe(true)
  expect(detail.textContent).toContain('command: yarn test')
  expect(detail.textContent).toContain('ok 12 tests')
  // A failed call and one still running say so.
  rerender(<ChatTimeline items={[{ ...call, resultOk: false }]} />)
  expect(screen.getByText('오류: ok 12 tests')).toBeTruthy()
  rerender(<ChatTimeline items={[{ ...call, result: undefined, resultOk: undefined }]} />)
  expect(screen.getByText('실행 중')).toBeTruthy()
})

test('a run of calls is one list: folded under its newest call, and open, headed by what they were, when one failed', () => {
  const ok: TimelineItem[] = [
    { kind: 'tool', key: 'a', name: 'Read', input: { file_path: 'a.ts' }, result: 'x', resultOk: true },
    { kind: 'tool', key: 'b', name: 'Bash', input: { command: 'yarn test' }, result: 'ok', resultOk: true },
  ]
  const { rerender } = renderUi(<ChatTimeline items={ok} />)
  // Folded: the newest call and how many there are.
  const folded = screen.getByRole('button', { name: /Bash.*yarn test.*2/ })
  expect(folded.getAttribute('aria-expanded')).toBe('false')
  fireEvent.click(folded)
  const open = screen.getByRole('button', { name: /명령 1개 실행 · 1번 읽기·검색/ })
  expect(open.getAttribute('aria-expanded')).toBe('true')
  expect(screen.getByRole('button', { name: /Read/ }).textContent).toContain('a.ts')

  // A failure is not left folded away, and the row says why.
  rerender(<ChatTimeline items={[ok[0]!, { ...ok[1]!, key: 'c', result: 'boom\nmore', resultOk: false } as TimelineItem]} />)
  const failed = screen.getByRole('button', { name: /명령 1개 실행 · 1번 읽기·검색 · 1개 실패/ })
  expect(failed.getAttribute('aria-expanded')).toBe('true')
  const row = screen.getByRole('button', { name: /Bash/ })
  expect(row.textContent).toContain('boom')
  expect(row.textContent).not.toContain('more')
  expect(within(row).getByText('오류: boom')).toBeTruthy()
  // The person can still fold it.
  fireEvent.click(failed)
  expect(screen.getByRole('button', { name: /Bash.*yarn test.*2/ }).getAttribute('aria-expanded')).toBe('false')
})

test('a turn is one message: the agent’s text, its calls and how it ended under one avatar', () => {
  const items: TimelineItem[] = [
    { kind: 'user', key: 'u', text: '고쳐 주세요' },
    { kind: 'assistant', key: 'a1', text: '읽어 봅니다' },
    { kind: 'tool', key: 't', name: 'Read', input: { file_path: 'a.ts' }, result: 'x', resultOk: true },
    { kind: 'assistant', key: 'a2', text: '고쳤습니다' },
    { kind: 'turnEnd', key: 'e', outcome: 'completed', durationMs: 4_230 },
  ]
  const { container } = renderUi(<ChatTimeline items={items} avatar={<span data-testid="who" />} />)
  const messages = [...container.querySelectorAll('article')]
  expect(messages).toHaveLength(2)
  expect(screen.getAllByTestId('who')).toHaveLength(1)
  const turn = messages[1]!
  expect(turn.contains(screen.getByTestId('who'))).toBe(true)
  expect(turn.textContent).toContain('읽어 봅니다')
  expect(turn.textContent).toContain('고쳤습니다')
  expect(within(turn).getByRole('button', { name: /Read/ })).toBeTruthy()
  expect(turn.querySelector('.aui-turn-took')?.textContent).toBe('작업 시간 4.2초')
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

test('where a turn ends, a small line says why it did not finish and how long it worked; no line', () => {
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
  expect(container.querySelector('.aui-msg-row')?.nextElementSibling?.classList.contains('aui-turn-took')).toBe(true)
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

// ── a sub-agent: one row holding what it did ────────────────────────────────────────────────

const readCall = (key: string, file: string, over: Partial<Extract<TimelineItem, { kind: 'tool' }>> = {}): TimelineItem => ({
  kind: 'tool',
  key,
  name: 'Read',
  input: { file_path: file },
  result: 'x',
  resultOk: true,
  ...over,
})
const sub = (over: Partial<Extract<TimelineItem, { kind: 'tool' }>> = {}): Extract<TimelineItem, { kind: 'tool' }> => ({
  kind: 'tool',
  key: 'sa',
  name: 'Agent',
  subagent: true,
  input: { description: '파일 두 개 읽기', prompt: 'a.txt 와 b.txt 를 읽고 내용을 알려 주세요.', subagent_type: 'general-purpose' },
  children: [readCall('r1', 'a.txt'), readCall('r2', 'b.txt'), { kind: 'assistant', key: 'tx', text: '두 파일 모두 읽었습니다.' }],
  result: '두 파일 모두 읽었습니다.',
  resultOk: true,
  ...over,
})
const head = () => screen.getByRole('button', { name: /하위 에이전트/ })

test('a sub-agent is one line: icon word, what it was asked, its state and how much it did; its steps are not drawn until it opens', () => {
  const { container } = renderUi(<ChatTimeline items={[sub({ durationMs: 12_000 })]} />)
  const row = head()
  expect(row.getAttribute('aria-expanded')).toBe('false')
  expect(row.textContent).toContain('파일 두 개 읽기')
  expect(row.textContent).toContain('도구 2회')
  expect(row.textContent).toContain('12s')
  expect(within(row).getByText('완료')).toBeTruthy()
  // Not a row of a tool list: it has no list header of its own and none of its calls is on screen.
  expect(screen.queryByRole('button', { name: /Read/ })).toBeNull()
  expect(container.querySelector('.aui-sub-body')).toBeNull()
})

test('opened, it shows the task, its steps in order — text as Markdown, its calls as a tool-call list — and the result once', () => {
  const items = [
    sub({
      children: [
        { kind: 'assistant', key: 't0', text: '먼저 **읽겠습니다**' },
        readCall('r1', 'a.txt'),
        readCall('r2', 'b.txt'),
        { kind: 'assistant', key: 'tx', text: '두 파일 모두 읽었습니다.' },
      ],
    }),
  ]
  const { container } = renderUi(<ChatTimeline items={items} />)
  fireEvent.click(head())
  expect(head().getAttribute('aria-expanded')).toBe('true')
  const body = container.querySelector('.aui-sub-body')!
  expect(head().getAttribute('aria-controls')).toBe(body.id)
  expect(body.textContent).toContain('a.txt 와 b.txt 를 읽고 내용을 알려 주세요.')
  expect(body.querySelector('strong')?.textContent).toBe('읽겠습니다')
  // Its two calls are the same list the main agent's are, and open into arguments and result.
  const list = within(body as HTMLElement).getByRole('button', { name: /Read.*b\.txt.*2/ })
  fireEvent.click(list)
  const first = within(body as HTMLElement).getByRole('button', { name: /Read.*a\.txt/ })
  fireEvent.click(first)
  expect(body.querySelector('.aui-tool-detail')?.textContent).toContain('file_path: a.txt')
  // The result equals its last text: said once, under the label.
  expect(body.textContent?.split('두 파일 모두 읽었습니다.').length).toBe(2)
  expect(within(body as HTMLElement).getByText('결과')).toBeTruthy()
  expect(within(body as HTMLElement).getByText('작업')).toBeTruthy()
})

test('a result that is not its last text is shown under the label next to the text', () => {
  const { container } = renderUi(<ChatTimeline items={[sub({ result: '최종 보고: 완료' })]} />)
  fireEvent.click(head())
  const body = container.querySelector('.aui-sub-body')!
  expect(body.textContent).toContain('두 파일 모두 읽었습니다.')
  expect(body.textContent).toContain('최종 보고: 완료')
})

test('a long task is clamped with a toggle; a short one has none', () => {
  const long = 'x'.repeat(400)
  const { container, rerender } = renderUi(<ChatTimeline items={[sub({ input: { description: 'd', prompt: long } })]} />)
  fireEvent.click(head())
  expect(container.querySelector('.aui-sub-task')?.hasAttribute('data-clamped')).toBe(true)
  fireEvent.click(screen.getByRole('button', { name: '더 보기' }))
  expect(container.querySelector('.aui-sub-task')?.hasAttribute('data-clamped')).toBe(false)
  expect(screen.getByRole('button', { name: '접기' }).getAttribute('aria-expanded')).toBe('true')
  rerender(<ChatTimeline items={[sub()]} />)
  expect(screen.queryByRole('button', { name: '더 보기' })).toBeNull()
})

test('while it runs it says what it is doing now on a second line, and stays running after its turn ended', () => {
  const running = sub({ result: undefined, resultOk: undefined, children: [readCall('r1', 'a.txt'), readCall('r2', 'b.txt', { result: undefined, resultOk: undefined })] })
  const items: TimelineItem[] = [{ kind: 'assistant', key: 'm', text: '백그라운드에서 일하고 있습니다.' }, running, { kind: 'turnEnd', key: 'e', outcome: 'completed' }]
  const { container, rerender } = renderUi(<ChatTimeline items={items} />)
  expect(within(head()).getByText('실행 중')).toBeTruthy()
  expect(container.querySelector('.aui-sub-now')?.textContent).toBe('Read · b.txt')
  // Its newest text, when that is the newest thing.
  rerender(<ChatTimeline items={[{ ...running, children: [...running.children!, { kind: 'assistant', key: 'n', text: '찾는 중\n거의 다 됐습니다' }] }]} />)
  expect(container.querySelector('.aui-sub-now')?.textContent).toBe('거의 다 됐습니다')
  // Open, the line is not repeated; done, there is none.
  fireEvent.click(head())
  expect(container.querySelector('.aui-sub-now')).toBeNull()
  fireEvent.click(head())
  rerender(<ChatTimeline items={[sub()]} />)
  expect(container.querySelector('.aui-sub-now')).toBeNull()
})

test('a failed sub-agent says why in its row, is open from the start, and the person can fold it', () => {
  const { container } = renderUi(<ChatTimeline items={[sub({ result: '권한이 없어 읽지 못했습니다\n자세한 내용', resultOk: false })]} />)
  const row = head()
  expect(row.getAttribute('aria-expanded')).toBe('true')
  expect(row.textContent).toContain('권한이 없어 읽지 못했습니다')
  expect(row.textContent).not.toContain('자세한 내용')
  expect(within(row).getByText('실패: 권한이 없어 읽지 못했습니다')).toBeTruthy()
  expect(container.querySelector('.aui-sub-body')?.textContent).toContain('자세한 내용')
  fireEvent.click(row)
  expect(row.getAttribute('aria-expanded')).toBe('false')
})

test('a sub-agent it started is the same row inside it, and a line says when earlier steps were left out', () => {
  const inner = sub({ key: 'in', input: { description: '안쪽 일', prompt: 'p' }, children: [readCall('x', 'deep.txt')], result: '안쪽 보고', resultOk: true })
  const { container } = renderUi(<ChatTimeline items={[sub({ children: [readCall('r1', 'a.txt'), inner], childrenDropped: 7 })]} />)
  fireEvent.click(head())
  const body = container.querySelector('.aui-sub-body') as HTMLElement
  expect(body.textContent).toContain('앞쪽 7단계는 생략했습니다')
  const nested = within(body).getAllByRole('button', { name: /하위 에이전트/ })
  expect(nested).toHaveLength(1)
  expect(nested[0]!.textContent).toContain('안쪽 일')
  fireEvent.click(nested[0]!)
  expect(body.querySelector('.aui-sub-body')?.textContent).toContain('안쪽 보고')
})

test('a sub-agent breaks a run of calls: those after it are a list of their own', () => {
  renderUi(<ChatTimeline items={[readCall('a', 'a.ts'), readCall('b', 'b.ts'), sub({ children: [] }), readCall('c', 'c.ts')]} />)
  // The run before it is folded under its newest call (two of them); the one after is a single row.
  expect(screen.getByRole('button', { name: /Read.*b\.ts.*2/ })).toBeTruthy()
  expect(screen.getByRole('button', { name: /Read.*c\.ts/ }).textContent).not.toMatch(/2/)
  expect(screen.getAllByRole('button', { name: /하위 에이전트/ })).toHaveLength(1)
})

test('English words, and the mini chat’s compact density, show the same row', () => {
  renderUi(<ChatTimeline items={[sub()]} density="compact" />, { lang: 'en' })
  const row = screen.getByRole('button', { name: /Sub-agent/ })
  expect(row.textContent).toContain('2 tool call(s)')
  expect(within(row).getByText('Done')).toBeTruthy()
})

test('a file a sub-agent wrote is a card under the sub-agent’s row, not under a list inside it', () => {
  const write = { kind: 'tool', key: 'w', name: 'Write', input: { file_path: '/w/report.md', content: '# 보고서' }, result: 'ok', resultOk: true } as const
  const items: TimelineItem[] = [sub({ children: [readCall('r1', 'a.txt'), write] })]
  const artifacts = localDocuments(items)
  expect(artifacts.map((a) => a.callKey)).toEqual(['w'])
  const open = vi.fn()
  const { container } = renderUi(<ChatTimeline items={items} artifacts={artifacts} onOpenArtifact={open} />)
  // Under the row, before it is opened; and only once, after.
  expect(screen.getAllByTestId('artifact-card')).toHaveLength(1)
  fireEvent.click(head())
  expect(screen.getAllByTestId('artifact-card')).toHaveLength(1)
  expect(container.querySelector('.aui-sub')?.lastElementChild?.contains(screen.getByTestId('artifact-card'))).toBe(true)
  fireEvent.click(screen.getByTestId('artifact-card'))
  expect(open).toHaveBeenCalledWith(artifacts[0])
})
