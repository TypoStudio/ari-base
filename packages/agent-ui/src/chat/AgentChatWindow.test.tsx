import { describe, expect, test, vi } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { renderUi } from '../../test/render'
import type { ChatSessionView, TimelineItem } from '../types'
import { AgentChatWindow } from './AgentChatWindow'

const session = (over: Partial<ChatSessionView> = {}): ChatSessionView => ({ id: 's', title: '대화', status: 'idle', runnerId: 'r', model: 'opus', protocol: 'stream-json', ...over })
const items: TimelineItem[] = [
  { kind: 'user', key: 'u', text: '고쳐 주세요' },
  { kind: 'tool', key: 't1', name: 'Read', input: { file_path: 'a.ts' }, result: 'x', resultOk: true },
  { kind: 'tool', key: 't2', name: 'Bash', input: { command: 'yarn test' } },
  { kind: 'assistant', key: 'a', text: '**고쳤습니다** [문서](https://example.com)', streaming: true },
]

describe('AgentChatWindow', () => {
  test('renders the conversation, a running tool in the work bar, and agent text through the safe Markdown', () => {
    const onOpenLink = vi.fn()
    // A finished message: a streaming one reveals its text over a few frames.
    const done = items.map((i) => (i.kind === 'assistant' ? { ...i, streaming: false } : i))
    const { container } = renderUi(<AgentChatWindow session={session({ status: 'running' })} items={done} onSend={() => {}} />, { policy: { onOpenLink } })
    expect(screen.getByText('고쳐 주세요')).toBeTruthy()
    // Text after the running call: the bar says "working", as the Vue dialog did.
    expect(screen.getByTestId('work-bar').textContent).toContain('작업 중')
    expect(container.querySelector('strong')?.textContent).toBe('고쳤습니다')
    fireEvent.click(screen.getByText('문서'))
    expect(onOpenLink).toHaveBeenCalledWith('https://example.com/')
  })

  test('a running call with nothing after it names the tool in the work bar', () => {
    renderUi(<AgentChatWindow session={session({ status: 'running' })} items={items.slice(0, 3)} onSend={() => {}} />)
    expect(screen.getByTestId('work-bar').textContent).toContain('Bash 실행 중')
  })

  test('pending approvals render in the conversation and answers reach the callback', async () => {
    const onRespondPermission = vi.fn()
    renderUi(
      <AgentChatWindow
        session={session({ status: 'running' })}
        items={items}
        permissions={[{ id: 'p', toolName: 'Bash', title: 'yarn test', options: [{ id: 'ok', label: '허용' }] }]}
        onRespondPermission={onRespondPermission}
        onSend={() => {}}
      />,
    )
    expect(screen.getByTestId('work-bar').textContent).toContain('답을 기다립니다')
    fireEvent.click(within(screen.getByTestId('permission-box')).getByRole('button', { name: '허용' }))
    await waitFor(() => expect(onRespondPermission).toHaveBeenCalledWith('p', 'ok'))
  })

  test('an ended, resumable session offers resume and keeps the composer disabled', () => {
    const onResume = vi.fn()
    const { container } = renderUi(<AgentChatWindow session={session({ status: 'exited', resumable: true })} items={items} onSend={() => {}} onResume={onResume} />)
    fireEvent.click(screen.getByRole('button', { name: '이어서 시작' }))
    expect(onResume).toHaveBeenCalled()
    expect(container.querySelector('[contenteditable="true"]')).toBeNull()
  })

  test('offline shows the bar with reconnect', () => {
    const onReconnect = vi.fn()
    renderUi(<AgentChatWindow session={session()} items={items} target={{ status: 'disconnected' }} onReconnect={onReconnect} onSend={() => {}} />)
    expect(screen.getByText(/연결이 끊겼습니다/)).toBeTruthy()
    fireEvent.click(screen.getAllByRole('button', { name: '다시 연결' })[0]!)
    expect(onReconnect).toHaveBeenCalled()
  })

  test('denials raised after opening show the grant bar; ones already there do not', () => {
    const denied: TimelineItem = { kind: 'denied', key: 'd', toolName: 'Edit', text: '' }
    const props = { session: session(), onSend: () => {}, onGrantMode: vi.fn() }
    const { rerender } = renderUi(<AgentChatWindow {...props} items={[...items, denied]} />)
    expect(screen.queryByText('권한이 필요합니다')).toBeNull()
    rerender(<AgentChatWindow {...props} items={[...items, denied, { ...denied, key: 'd2' }]} />)
    expect(screen.getByText('권한이 필요합니다')).toBeTruthy()
  })

  test('denials in older history loaded above, or in another session, do not raise the bar', () => {
    const denied: TimelineItem = { kind: 'denied', key: 'old-d', toolName: 'Bash', text: '' }
    const props = { onSend: () => {}, onGrantMode: vi.fn() }
    const { rerender } = renderUi(<AgentChatWindow {...props} session={session()} items={items} />)
    rerender(<AgentChatWindow {...props} session={session()} items={[denied, ...items]} />)
    expect(screen.queryByText('권한이 필요합니다')).toBeNull()
    rerender(<AgentChatWindow {...props} session={session({ id: 'other' })} items={[...items, { ...denied, key: 'x-d' }]} />)
    expect(screen.queryByText('권한이 필요합니다')).toBeNull()
    rerender(<AgentChatWindow {...props} session={session({ id: 'other' })} items={[...items, { ...denied, key: 'x-d' }, { ...denied, key: 'new-d' }]} />)
    expect(screen.getByText('권한이 필요합니다')).toBeTruthy()
  })

  test('empty conversation shows the empty state', () => {
    renderUi(<AgentChatWindow session={session()} items={[]} onSend={() => {}} />)
    expect(screen.getByText('아직 대화가 없습니다')).toBeTruthy()
  })

  test('a near-top scroll asks for older history again after a load that changed nothing', () => {
    const onLoadOlder = vi.fn()
    renderUi(<AgentChatWindow session={session({ olderHistory: true })} items={items} onSend={() => {}} onLoadOlder={onLoadOlder} />)
    const scroller = screen.getByTestId('chat-scroller')
    fireEvent.scroll(scroller)
    expect(onLoadOlder).toHaveBeenCalledTimes(1)
    fireEvent.scroll(scroller)
    expect(onLoadOlder).toHaveBeenCalledTimes(2)
  })

  test('a near-top scroll does not ask again while older history is loading', () => {
    const onLoadOlder = vi.fn()
    renderUi(<AgentChatWindow session={session({ olderHistory: 'loading' })} items={items} onSend={() => {}} onLoadOlder={onLoadOlder} />)
    const scroller = screen.getByTestId('chat-scroller')
    fireEvent.scroll(scroller)
    expect(onLoadOlder).not.toHaveBeenCalled()
  })

  // The app passes a runner's own effort value through; one this package has no word for is shown as itself.
  test('an effort with no wording of its own is labelled by its value, not by a message key', async () => {
    renderUi(<AgentChatWindow session={session({ effort: 'minimal' })} items={[]} onSend={() => {}} onPickEffort={() => {}} />)
    const box = screen.getAllByRole('combobox').find((b) => b.textContent?.includes('minimal') || b.textContent?.includes('effort.'))!
    fireEvent.click(box)
    await waitFor(() => expect(box.getAttribute('aria-expanded')).toBe('true'))
    const list = document.getElementById(box.getAttribute('aria-controls')!)!
    expect(within(list).getByRole('option', { name: 'minimal' })).toBeTruthy()
    expect(document.body.textContent).not.toContain('effort.minimal')
  })
})
