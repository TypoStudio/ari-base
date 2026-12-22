// The artifact half of the conversation window: the card under the call, the panel at the side, the
// dialog where there is one column, and where the text comes from.
import { afterEach, describe, expect, test, vi } from 'vitest'
import { act, fireEvent, screen, waitFor } from '@testing-library/react'
import { renderUi } from '../../test/render'
import { AgentChatWindow } from '../chat/AgentChatWindow'
import type { ChatArtifact, ChatSessionView, TimelineItem } from '../types'

const session = (over: Partial<ChatSessionView> = {}): ChatSessionView => ({ id: 's', title: '대화', status: 'idle', runnerId: 'r', model: 'opus', protocol: 'stream-json', ...over })
const write = (key: string, content: string, over: Partial<Extract<TimelineItem, { kind: 'tool' }>> = {}): TimelineItem => ({ kind: 'tool', key, name: 'Write', input: { file_path: 'docs/plan.md', content }, result: 'ok', resultOk: true, ...over })
const items: TimelineItem[] = [{ kind: 'user', key: 'u', text: '계획을 써 주세요' }, write('w1', '# 계획\n\n**첫째** 항목'), { kind: 'assistant', key: 'a', text: '썼습니다' }]

/** The window's width, which decides one column or two (happy-dom lays nothing out). */
function width(px: number) {
  const had = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetWidth')
  Object.defineProperty(HTMLElement.prototype, 'offsetWidth', { configurable: true, get: () => px })
  return () => (had ? Object.defineProperty(HTMLElement.prototype, 'offsetWidth', had) : Reflect.deleteProperty(HTMLElement.prototype, 'offsetWidth'))
}
let restore: (() => void) | undefined
afterEach(() => {
  restore?.()
  restore = undefined
})

describe('artifacts in the conversation window', () => {
  test('a document the agent wrote has a card under the call; the card opens it beside the conversation, and close puts it away', () => {
    restore = width(1280)
    renderUi(<AgentChatWindow session={session()} items={items} onSend={() => {}} />)
    expect(screen.queryByTestId('artifact-panel')).toBeNull()
    const card = screen.getByRole('button', { name: 'plan.md 열기' })
    expect(screen.getByTestId('artifact-card').textContent).toBe('plan.md문서')
    fireEvent.click(card)
    const panel = screen.getByTestId('artifact-panel')
    expect(panel.textContent).toContain('문서 · docs/plan.md')
    // Drawn as Markdown, by the safe renderer.
    expect(panel.querySelector('strong')?.textContent).toBe('첫째')
    expect(panel.querySelector('h1')?.id).toBe('')
    fireEvent.click(screen.getByRole('button', { name: '문서 닫기' }))
    expect(screen.queryByTestId('artifact-panel')).toBeNull()
  })

  test('where there is one column, the card opens it over the window', () => {
    restore = width(420)
    renderUi(<AgentChatWindow session={session()} items={items} onSend={() => {}} />)
    fireEvent.click(screen.getByRole('button', { name: 'plan.md 열기' }))
    expect(screen.queryByTestId('artifact-panel')).toBeNull()
    expect(screen.getByTestId('artifact-dialog').textContent).toContain('첫째')
  })

  test('the panel shows the newest state of what is open, and a text the app cut says so', () => {
    restore = width(1280)
    const { rerender } = renderUi(<AgentChatWindow session={session()} items={items} onSend={() => {}} />)
    fireEvent.click(screen.getByRole('button', { name: 'plan.md 열기' }))
    rerender(<AgentChatWindow session={session()} items={[...items, write('w2', '# 계획 2', { inputTruncated: true })]} onSend={() => {}} />)
    const panel = screen.getByTestId('artifact-panel')
    expect(panel.querySelector('h1')?.textContent).toBe('계획 2')
    expect(panel.textContent).toContain('문서가 길어 앞부분만 표시합니다.')
  })

  test('with a reader the panel shows the file as it is, read again for a newer state; a failed read falls back to what the call carried', async () => {
    restore = width(1280)
    const read = vi.fn(async (a: ChatArtifact) => {
      if (a.callKey === 'w2') throw new Error('없는 파일')
      return { text: `# 디스크의 ${a.path}` }
    })
    const { rerender } = renderUi(<AgentChatWindow session={session()} items={items} onSend={() => {}} onReadArtifact={read} />)
    expect(read).not.toHaveBeenCalled() // nothing is read until something is open
    fireEvent.click(screen.getByRole('button', { name: 'plan.md 열기' }))
    await waitFor(() => expect(screen.getByTestId('artifact-panel').querySelector('h1')?.textContent).toBe('디스크의 docs/plan.md'))
    expect(read).toHaveBeenCalledTimes(1)
    rerender(<AgentChatWindow session={session()} items={[...items, write('w2', '# 대화에 남은 것')]} onSend={() => {}} onReadArtifact={read} />)
    await waitFor(() => expect(screen.getByTestId('artifact-panel').textContent).toContain('파일을 읽지 못해 대화에 남은 내용을 표시합니다: 없는 파일'))
    expect(screen.getByTestId('artifact-panel').querySelector('h1')?.textContent).toBe('대화에 남은 것')
    expect(read).toHaveBeenCalledTimes(2)
  })

  test('one made while a turn runs opens by itself — beside the conversation only, and never for what was already there', async () => {
    restore = width(1280)
    const running = session({ status: 'running', turnStartedAt: Date.now() })
    const { rerender } = renderUi(<AgentChatWindow session={running} items={items} onSend={() => {}} />)
    expect(screen.queryByTestId('artifact-panel')).toBeNull()
    const more: TimelineItem[] = [...items, { kind: 'tool', key: 'w2', name: 'Write', input: { file_path: 'docs/새 문서.md', content: '# 새 문서' }, result: 'ok', resultOk: true }]
    await act(async () => rerender(<AgentChatWindow session={running} items={more} onSend={() => {}} />))
    expect(screen.getByTestId('artifact-panel').textContent).toContain('새 문서.md')
    // Another conversation: its documents were already there, and the open one was the other's.
    await act(async () => rerender(<AgentChatWindow session={{ ...running, id: 's2' }} items={more} onSend={() => {}} />))
    expect(screen.queryByTestId('artifact-panel')).toBeNull()
  })

  test('in one column nothing opens by itself', async () => {
    restore = width(420)
    const running = session({ status: 'running', turnStartedAt: Date.now() })
    const { rerender } = renderUi(<AgentChatWindow session={running} items={[items[0]!]} onSend={() => {}} />)
    await act(async () => rerender(<AgentChatWindow session={running} items={items} onSend={() => {}} />))
    expect(screen.getByRole('button', { name: 'plan.md 열기' })).toBeTruthy()
    expect(screen.queryByTestId('artifact-dialog')).toBeNull()
  })

  test('the host names its own artifacts, drawn by itself if it likes, or none at all', () => {
    restore = width(1280)
    const mine = (rows: readonly TimelineItem[]): ChatArtifact[] =>
      rows.flatMap((r) => (r.kind === 'tool' && r.name === 'make_chart' ? [{ id: 'chart', callKey: r.key, title: '매출 차트', label: '차트', render: () => <figure data-testid="chart" /> }] : []))
    const rows: TimelineItem[] = [...items, { kind: 'tool', key: 'c', name: 'make_chart', input: {}, result: 'ok', resultOk: true }]
    const { rerender } = renderUi(<AgentChatWindow session={session()} items={rows} onSend={() => {}} artifacts={mine} />)
    expect(screen.queryByRole('button', { name: 'plan.md 열기' })).toBeNull()
    const card = screen.getByRole('button', { name: '매출 차트 열기' })
    expect(screen.getByTestId('artifact-card').textContent).toBe('매출 차트차트')
    fireEvent.click(card)
    expect(screen.getByTestId('artifact-panel').contains(screen.getByTestId('chart'))).toBe(true)
    rerender(<AgentChatWindow session={session()} items={rows} onSend={() => {}} artifacts={false} />)
    expect(screen.queryByTestId('artifact-card')).toBeNull()
    expect(screen.queryByTestId('artifact-panel')).toBeNull()
  })
})
