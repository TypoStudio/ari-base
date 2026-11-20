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

  test('pending approvals sit in the footer above the composer, not in the transcript, and answers reach the callback', async () => {
    const onRespondPermission = vi.fn()
    const { container } = renderUi(
      <AgentChatWindow
        session={session({ status: 'running' })}
        items={items}
        permissions={[{ id: 'p', toolName: 'Bash', title: 'yarn test', options: [{ id: 'ok', label: '허용' }] }]}
        onRespondPermission={onRespondPermission}
        onSend={() => {}}
      />,
    )
    expect(screen.getByTestId('work-bar').textContent).toContain('답을 기다립니다')
    const box = screen.getByTestId('permission-box')
    expect(screen.getByTestId('chat-scroller').contains(box)).toBe(false)
    const foot = container.querySelector('.aui-foot')!
    expect(foot.contains(box)).toBe(true)
    // Above the composer: the box comes before it in the footer.
    expect(box.compareDocumentPosition(foot.querySelector('.aui-composer')!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    fireEvent.click(within(box).getByRole('button', { name: '허용' }))
    await waitFor(() => expect(onRespondPermission).toHaveBeenCalledWith('p', 'ok'))
  })

  test('the header bar has labelled buttons for compact and end session, and none for a session that ended', () => {
    const onCompact = vi.fn()
    const onEndSession = vi.fn()
    const { rerender } = renderUi(<AgentChatWindow session={session()} items={items} onSend={() => {}} onCompact={onCompact} onEndSession={onEndSession} />)
    const head = screen.getByTestId('chat-strip')
    expect(within(head).getByText('대기')).toBeTruthy()
    fireEvent.click(within(head).getByRole('button', { name: '대화 압축' }))
    expect(onCompact).toHaveBeenCalledTimes(1)
    fireEvent.click(within(head).getByRole('button', { name: '세션 종료' }))
    expect(onEndSession).toHaveBeenCalledTimes(1)
    // Compacting waits for the turn to finish.
    rerender(<AgentChatWindow session={session({ status: 'running' })} items={items} onSend={() => {}} onCompact={onCompact} onEndSession={onEndSession} />)
    expect(within(screen.getByTestId('chat-strip')).getByRole('button', { name: '대화 압축' }).getAttribute('aria-disabled')).toBe('true')
    rerender(<AgentChatWindow session={session({ status: 'exited' })} items={items} onSend={() => {}} onCompact={onCompact} onEndSession={onEndSession} />)
    expect(within(screen.getByTestId('chat-strip')).queryByRole('button')).toBeNull()
  })

  test('the work indicator shows only while something happens', () => {
    const { rerender } = renderUi(<AgentChatWindow session={session()} items={items} onSend={() => {}} />)
    expect(screen.queryByTestId('work-bar')).toBeNull()
    rerender(<AgentChatWindow session={session({ awaitingReply: true })} items={items} onSend={() => {}} />)
    expect(screen.getByTestId('work-bar').textContent).toContain('응답을 기다리는 중')
  })

  test('a draft has every picker open, a default runner and folder, and no status or session action', async () => {
    const onPickRunner = vi.fn()
    const onPickFolder = vi.fn()
    const runners = [
      { id: 'a', name: '에이전트 가', models: ['m1'], protocol: 'stream-json' as const },
      { id: 'http', name: '로컬 서버', models: [], protocol: null },
    ]
    renderUi(
      <AgentChatWindow
        isDraft
        session={{ id: 'draft', title: '새 대화', status: 'idle', runnerId: '', model: '' }}
        items={[]}
        runners={runners}
        emptyState="첫 메시지가 대화를 시작합니다."
        folders={[{ id: 'w1', label: '작업물' }]}
        folderId=""
        onPickFolder={onPickFolder}
        onPickRunner={onPickRunner}
        onPickModel={() => {}}
        onPickEffort={() => {}}
        onPickMode={() => {}}
        onEndSession={() => {}}
        onSend={() => {}}
      />,
    )
    expect(screen.getByText('첫 메시지가 대화를 시작합니다.')).toBeTruthy()
    const head = screen.getByTestId('chat-strip')
    expect(within(head).getByText('새 대화')).toBeTruthy()
    expect(within(head).queryByText('대기')).toBeNull()
    expect(within(head).queryByRole('button')).toBeNull()
    // The runner's protocol is not known, so no effort is offered; the rest are.
    expect(screen.getAllByRole('combobox').map((b) => b.getAttribute('aria-label') ?? b.textContent)).toHaveLength(4)
    const pick = async (name: string, option: string) => {
      const box = screen.getByRole('combobox', { name })
      fireEvent.click(box)
      await waitFor(() => expect(box.getAttribute('aria-expanded')).toBe('true'))
      fireEvent.click(within(document.getElementById(box.getAttribute('aria-controls')!)!).getByRole('option', { name: option }))
    }
    expect(screen.getByRole('combobox', { name: '에이전트' }).textContent).toContain('기본 에이전트')
    // Any runner may start a conversation, also one a live session could not switch to.
    await pick('에이전트', '로컬 서버')
    expect(onPickRunner).toHaveBeenCalledWith('http')
    expect(screen.getByRole('combobox', { name: '작업 폴더' }).textContent).toContain('기본 작업 폴더')
    await pick('작업 폴더', '작업물')
    expect(onPickFolder).toHaveBeenCalledWith('w1')
  })

  test('icon pickers show their icon alone and say what is chosen in their name; labelled ones show the value', async () => {
    const runners = [{ id: 'r', name: 'Claude Code', models: ['opus', 'sonnet'], protocol: 'stream-json' as const }]
    const onPickModel = vi.fn()
    const props = { session: session({ effort: 'high' }), items: [], runners, folderLabel: '문서함', onSend: () => {}, onPickModel, onPickEffort: () => {}, onPickMode: () => {} }
    const labelOf = (b: HTMLElement) => document.querySelector(`label[for="${b.id}"]`)?.textContent
    const { unmount } = renderUi(<AgentChatWindow {...props} />)
    expect(screen.getAllByRole('combobox').map(labelOf)).toEqual(['모델', '사고모드', '권한'])
    expect(screen.getByRole('combobox', { name: /모델/ }).textContent).toContain('opus')
    expect(document.querySelector('.aui-pickers')!.textContent).toContain('문서함')
    unmount()

    renderUi(<AgentChatWindow {...props} iconPickers />)
    const boxes = screen.getAllByRole('combobox')
    expect(boxes.map(labelOf)).toEqual(['모델: opus', '사고모드: 높음', '권한: 기본 권한'])
    // Each shows what is chosen in short, so the choice is seen without hovering.
    expect(boxes.map((b) => b.textContent)).toEqual(['opus', '높음', '기본 권한'])
    // Not chosen here: the runner and the folder, as icons with their names.
    expect(screen.getByRole('img', { name: '에이전트: Claude Code' })).toBeTruthy()
    expect(screen.getByRole('img', { name: '작업 폴더: 문서함' })).toBeTruthy()
    // The same list as the labelled picker.
    fireEvent.click(boxes[0]!)
    await waitFor(() => expect(boxes[0]!.getAttribute('aria-expanded')).toBe('true'))
    fireEvent.click(within(document.getElementById(boxes[0]!.getAttribute('aria-controls')!)!).getByRole('option', { name: 'sonnet' }))
    expect(onPickModel).toHaveBeenCalledWith('sonnet')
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

  test('older history is offered by a button at the top of the transcript', () => {
    const onLoadOlder = vi.fn()
    renderUi(<AgentChatWindow session={session({ olderHistory: true })} items={items} onSend={() => {}} onLoadOlder={onLoadOlder} />)
    fireEvent.click(within(screen.getByTestId('chat-scroller')).getByRole('button', { name: '이전 대화 불러오기' }))
    expect(onLoadOlder).toHaveBeenCalledTimes(1)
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
  test('a conversation with no session protocol (an HTTP agent) can change its model; ACP and app-server ones cannot', async () => {
    const onPickModel = vi.fn()
    const runners = [{ id: 'r', name: 'Local proxy', models: ['one', 'two'], protocol: null }]
    const { unmount } = renderUi(
      <AgentChatWindow session={session({ protocol: undefined, model: 'one' })} runners={runners} items={[]} onSend={() => {}} onPickModel={onPickModel} />,
    )
    const box = screen.getAllByRole('combobox').find((b) => b.textContent?.includes('one'))!
    fireEvent.click(box)
    await waitFor(() => expect(box.getAttribute('aria-expanded')).toBe('true'))
    fireEvent.click(within(document.getElementById(box.getAttribute('aria-controls')!)!).getByRole('option', { name: 'two' }))
    expect(onPickModel).toHaveBeenCalledWith('two')
    unmount()
    for (const protocol of ['acp', 'app-server'] as const) {
      const view = renderUi(
        <AgentChatWindow session={session({ protocol, model: 'one' })} runners={[{ ...runners[0]!, protocol }]} items={[]} onSend={() => {}} onPickModel={onPickModel} />,
      )
      expect(screen.queryAllByRole('combobox').some((b) => b.textContent?.includes('one'))).toBe(false)
      view.unmount()
    }
  })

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
