import { describe, expect, test, vi } from 'vitest'
import { fireEvent, renderHook, screen, waitFor, within } from '@testing-library/react'
import { renderUi } from '../../test/render'
import { createFakeAgent, type FakeTurn } from '../agentSide/fake'
import { AgentMiniChat, quoted, useAgentWorking, type MiniChatTopic } from './AgentMiniChat'

const ID = 'conv_AAAAAAAAAAAAAAAAAAAAAA'
const topic = (over: Partial<MiniChatTopic> = {}): MiniChatTopic => ({
  id: ID,
  title: '장보기',
  context: { kind: 'doc', id: 'doc_1', title: '장보기' },
  instructions: 'Read the document, then change it.',
  quote: '달걀 한 판',
  ...over,
})

function agentWithDoc() {
  const doc = { id: 'doc_1', body: '- 우유\n- 달걀 한 판\n' }
  const update = vi.fn(async (args: Record<string, unknown>) => {
    doc.body = String(args.body)
    return { doc: { ...doc } }
  })
  // The host's script: asked to change the document, the agent sets the quoted line in bold, after
  // the approval; anything else it only answers.
  const reply = async (turn: FakeTurn) => {
    if (!/고쳐|바꿔/.test(turn.text)) return turn.say('네, 듣고 있습니다.')
    await turn.say('읽고 고치겠습니다.')
    const line = /^> (.+)$/m.exec(turn.text)?.[1]?.trim()
    const body = line ? doc.body.replace(line, `**${line}**`) : doc.body
    // With the change the app's tool preview gives such a prompt (S-48): the whole body, before and after.
    const change = { kind: 'diff' as const, path: '장보기', oldText: doc.body, newText: body }
    const saved = !turn.stopped() && (await turn.call('update_doc', { id: doc.id, body }, change))
    if (!turn.stopped()) await turn.say(saved ? '고쳤습니다.' : '고치지 않았습니다.')
  }
  const agent = createFakeAgent({ lang: 'ko', stepMs: 0, tools: { update_doc: update }, reply })
  return { agent, doc, update }
}
const box = () => within(screen.getByTestId('agent-mini-chat')).getByRole('textbox')
const say = async (text: string) => {
  box().textContent = text
  fireEvent.input(box())
  fireEvent.click(await screen.findByRole('button', { name: '보내기' }))
}
const bubbles = () => [...document.querySelectorAll('.aui-msg-user')].map((e) => e.textContent ?? '')

describe('quoted', () => {
  test('what was pointed at leads the message as a Markdown quote', () => {
    expect(quoted('달걀 한 판', '두 판으로')).toBe('> 달걀 한 판\n\n두 판으로')
    expect(quoted('one\ntwo', 'x')).toBe('> one\n> two\n\nx')
    expect(quoted('  ', 'x')).toBe('x')
  })
})

describe('AgentMiniChat', () => {
  test('nothing exists until the first message: it starts the conversation under the id the host keeps, with the quote in front', async () => {
    const { agent } = agentWithDoc()
    const start = vi.spyOn(agent, 'start')
    const send = vi.spyOn(agent, 'send')
    renderUi(<AgentMiniChat agent={agent} topic={topic()} />)
    expect(agent.sessions.getSnapshot().some((s) => s.id === ID)).toBe(false)
    // The quoted line sits right above the message box, in the chat's footer — not at the top.
    const quote = screen.getByTestId('mini-quote')
    expect(quote.textContent).toContain('달걀 한 판')
    expect(quote.parentElement?.className).toBe('aui-foot')
    expect(quote.nextElementSibling?.contains(box())).toBe(true)

    await say('두 판으로 바꿔 줘')

    await waitFor(() => expect(send).toHaveBeenCalled())
    expect(start).toHaveBeenCalledWith({ conversationId: ID, context: { kind: 'doc', id: 'doc_1', title: '장보기' }, instructions: 'Read the document, then change it.' })
    expect(send.mock.calls[0]).toEqual([ID, '> 달걀 한 판\n\n두 판으로 바꿔 줘'])
    // The quote went with that message: the next one is on its own.
    await waitFor(() => expect(screen.queryByTestId('mini-quote')).toBeNull())
  })

  test('a call with the same id goes on with the same conversation, in order — from another line, and in a window opened anew', async () => {
    const { agent } = agentWithDoc()
    const start = vi.spyOn(agent, 'start')
    const view = renderUi(<AgentMiniChat agent={agent} topic={topic()} />)
    await say('안녕')
    await waitFor(() => expect(bubbles()).toHaveLength(1))

    view.rerender(<AgentMiniChat agent={agent} topic={topic({ quote: '우유' })} />)
    expect(screen.getByTestId('mini-quote').textContent).toContain('우유')
    await say('이건 어때')
    await waitFor(() => expect(bubbles()).toHaveLength(2))

    // The window is closed and opened again: the history is the conversation's, not the window's.
    view.unmount()
    renderUi(<AgentMiniChat agent={agent} topic={topic({ quote: undefined })} />)
    await waitFor(() => expect(bubbles()).toEqual(['달걀 한 판안녕', '우유이건 어때']))
    await say('하나 더')
    await waitFor(() => expect(bubbles()).toHaveLength(3))
    expect(start).toHaveBeenCalledTimes(1)
  })

  test('another id is another conversation, and the unsent text of each stays with it', async () => {
    const { agent } = agentWithDoc()
    const other = topic({ id: 'conv_BBBBBBBBBBBBBBBBBBBBBB', title: '여행', quote: undefined })
    const view = renderUi(<AgentMiniChat agent={agent} topic={topic()} />)
    await say('안녕')
    await waitFor(() => expect(bubbles()).toHaveLength(1))
    box().textContent = '쓰다 만 글'
    fireEvent.input(box())

    view.rerender(<AgentMiniChat agent={agent} topic={other} />)
    expect(bubbles()).toHaveLength(0)
    expect(box().textContent).toBe('')
    view.rerender(<AgentMiniChat agent={agent} topic={topic({ quote: undefined })} />)
    expect(bubbles()).toHaveLength(1)
    await waitFor(() => expect(box().textContent).toBe('쓰다 만 글'))
  })

  test('a conversation removed elsewhere since begins again under the same id at the next message', async () => {
    const { agent } = agentWithDoc()
    renderUi(<AgentMiniChat agent={agent} topic={topic({ quote: undefined })} />)
    await say('안녕')
    await waitFor(() => expect(bubbles()).toHaveLength(1))
    const start = vi.spyOn(agent, 'start')
    const send = vi.spyOn(agent, 'send').mockRejectedValueOnce(Object.assign(new Error('scope'), { rejectionCode: 'scope' }))

    await say('다시')

    await waitFor(() => expect(send).toHaveBeenCalledTimes(2))
    expect(start).toHaveBeenCalledWith({ conversationId: ID, context: { kind: 'doc', id: 'doc_1', title: '장보기' }, instructions: 'Read the document, then change it.' })
    expect(send.mock.calls[1]).toEqual([ID, '다시'])
  })

  test('the tool the agent calls waits for the approval in this window, and the document is changed after it', async () => {
    const { agent, doc, update } = agentWithDoc()
    renderUi(<AgentMiniChat agent={agent} topic={topic()} />)
    await say('굵게 고쳐 줘')

    // The approval shows the line that would change, before and after, not the start of an argument.
    const diff = await screen.findByTestId('diff-view')
    expect([...diff.querySelectorAll('.aui-diff-del .aui-diff-code')].map((e) => e.textContent)).toEqual(['- 달걀 한 판'])
    expect([...diff.querySelectorAll('.aui-diff-add .aui-diff-code')].map((e) => e.textContent)).toEqual(['- **달걀 한 판**'])
    fireEvent.click(await screen.findByRole('button', { name: '이번만 허용' }))

    await waitFor(() => expect(update).toHaveBeenCalledWith({ id: 'doc_1', body: '- 우유\n- **달걀 한 판**\n' }))
    expect(doc.body).toContain('**달걀 한 판**')
    await screen.findByText('고쳤습니다.')
  })

  test('the quote can be left out', async () => {
    const { agent } = agentWithDoc()
    const send = vi.spyOn(agent, 'send')
    renderUi(<AgentMiniChat agent={agent} topic={topic()} />)
    fireEvent.click(screen.getByRole('button', { name: '고른 줄 빼기' }))
    await say('안녕')
    await waitFor(() => expect(send).toHaveBeenCalledWith(ID, '안녕'))
  })

  test('a start that is refused leaves the message in the box and no conversation behind', async () => {
    const { agent } = agentWithDoc()
    vi.spyOn(agent, 'start').mockRejectedValue(new Error('runner_required'))
    renderUi(<AgentMiniChat agent={agent} topic={topic()} />)
    await say('고쳐 줘')
    await screen.findByText(/runner_required/)
    expect(box().textContent).toBe('고쳐 줘')
    expect(screen.getByTestId('mini-quote')).toBeTruthy()
  })

  test('a first message that starts the conversation but does not land comes back in its box, and the retry starts no second one', async () => {
    const { agent } = agentWithDoc()
    const start = vi.spyOn(agent, 'start')
    const send = vi.spyOn(agent, 'send').mockRejectedValueOnce(new Error('offline'))
    renderUi(<AgentMiniChat agent={agent} topic={topic()} />)
    await say('고쳐 줘')
    await waitFor(() => expect(box().textContent).toBe('고쳐 줘'))
    expect(screen.getByTestId('mini-quote')).toBeTruthy()
    await say('고쳐 줘')
    await waitFor(() => expect(send).toHaveBeenCalledTimes(2))
    expect(start).toHaveBeenCalledTimes(1)
    expect(send.mock.calls[1]![1]).toBe('> 달걀 한 판\n\n고쳐 줘')
  })
})

describe('AgentMiniChat bar', () => {
  /** Opens the combobox named `name` and clicks `option` in its list. */
  const pick = async (name: string, option: string) => {
    const box = screen.getByRole('combobox', { name })
    fireEvent.click(box)
    await waitFor(() => expect(box.getAttribute('aria-expanded')).toBe('true'))
    fireEvent.click(within(document.getElementById(box.getAttribute('aria-controls')!)!).getByRole('option', { name: option }))
  }
  // A combobox is named by its field's label.
  const names = () => screen.getAllByRole('combobox').map((b) => document.querySelector(`label[for="${b.id}"]`)?.textContent ?? '')
  const attach = (name: string) => {
    const input = screen.getByTestId('attach-input') as HTMLInputElement
    fireEvent.change(input, { target: { files: [new File(['x'], name, { type: 'text/plain' })] } })
  }

  test('the bar holds files, runner, model and permissions as icons showing their value, and the folder as an icon too', async () => {
    const { agent } = agentWithDoc()
    renderUi(<AgentMiniChat agent={agent} topic={topic()} />)
    expect(screen.getByRole('button', { name: '파일 첨부' })).toBeTruthy()
    expect(names()).toEqual(['에이전트: 기본 에이전트', '모델: 기본 모델', '권한: 기본 권한'])
    // Each icon shows its value in short, so what is chosen is seen without hovering.
    expect(screen.getAllByRole('combobox').map((b) => b.textContent)).toEqual(['기본 에이전트', '기본 모델', '기본 권한'])
    expect(screen.getByRole('img', { name: '작업 폴더: 기본 작업 폴더' })).toBeTruthy()
    // A runner with a thinking effort brings that picker in.
    await pick('에이전트: 기본 에이전트', 'Claude Code')
    expect(names()).toEqual(['에이전트: Claude Code', '모델: 기본 모델', '사고모드: 기본 사고모드', '권한: 기본 권한'])
  })

  test('what is chosen before the first message starts the conversation with it', async () => {
    const { agent } = agentWithDoc()
    const start = vi.spyOn(agent, 'start')
    const setEffort = vi.spyOn(agent, 'setEffort')
    renderUi(<AgentMiniChat agent={agent} topic={topic({ quote: undefined })} />)
    await pick('에이전트: 기본 에이전트', 'Claude Code')
    await pick('모델: 기본 모델', 'opus')
    await pick('사고모드: 기본 사고모드', '높음')
    await pick('권한: 기본 권한', '계획만')
    expect(names()).toEqual(['에이전트: Claude Code', '모델: opus', '사고모드: 높음', '권한: 계획만'])
    await say('안녕')
    await waitFor(() => expect(bubbles()).toHaveLength(1))
    expect(start).toHaveBeenCalledWith({
      conversationId: ID,
      context: { kind: 'doc', id: 'doc_1', title: '장보기' },
      instructions: 'Read the document, then change it.',
      runnerId: 'claude',
      model: 'opus',
      permissionMode: 'plan',
    })
    expect(setEffort).toHaveBeenCalledWith(ID, 'high')
  })

  test('a started conversation’s model, effort and permissions are changed on it', async () => {
    const { agent } = agentWithDoc()
    await agent.start({ conversationId: ID, runnerId: 'claude', model: 'sonnet' })
    const setModel = vi.spyOn(agent, 'setModel')
    const setEffort = vi.spyOn(agent, 'setEffort')
    const setMode = vi.spyOn(agent, 'setMode')
    renderUi(<AgentMiniChat agent={agent} topic={topic({ quote: undefined })} />)
    // The runner of a conversation that has started is shown, not chosen.
    expect(screen.getByRole('img', { name: '에이전트: Claude Code' })).toBeTruthy()
    await pick('모델: sonnet', 'opus')
    await waitFor(() => expect(setModel).toHaveBeenCalledWith(ID, 'opus'))
    await pick('사고모드: 기본 사고모드', '최대')
    await waitFor(() => expect(setEffort).toHaveBeenCalledWith(ID, 'max'))
    await pick('권한: 기본 권한', '파일 편집 허용')
    await waitFor(() => expect(setMode).toHaveBeenCalledWith(ID, 'acceptEdits'))
    await waitFor(() => expect(names()).toEqual(['모델: opus', '사고모드: 최대', '권한: 파일 편집 허용']))
  })

  test('files go with the message, uploaded into the conversation it starts; one that failed to send is not uploaded twice', async () => {
    const { agent } = agentWithDoc()
    const stage = vi.spyOn(agent, 'stageFile')
    const send = vi.spyOn(agent, 'send').mockRejectedValueOnce(new Error('offline'))
    renderUi(<AgentMiniChat agent={agent} topic={topic({ quote: undefined })} />)
    attach('목록.txt')
    expect(screen.getByRole('group', { name: '첨부 파일' }).textContent).toContain('목록.txt')
    await say('이 파일대로')
    await waitFor(() => expect(box().textContent).toBe('이 파일대로'))
    await say('이 파일대로')
    await waitFor(() => expect(send).toHaveBeenCalledTimes(2))
    expect(stage).toHaveBeenCalledTimes(1)
    expect(stage.mock.calls[0]![0]).toBe(ID)
    expect(send.mock.calls[1]).toEqual([ID, '이 파일대로', { ids: ['att_fake1'], shown: [{ name: '목록.txt' }] }])
    await waitFor(() => expect(screen.queryByRole('group', { name: '첨부 파일' })).toBeNull())
  })

  test('the host’s work folder starts the conversation — also when it begins again — and is shown by name', async () => {
    const agent = createFakeAgent({ lang: 'ko', stepMs: 0, workspaces: [{ id: 'wks_docs', key: 'docs', label: '문서함', hasRoot: true }] })
    const start = vi.spyOn(agent, 'start')
    renderUi(<AgentMiniChat agent={agent} topic={topic({ quote: undefined, workspaceId: 'wks_docs' })} />)
    await screen.findByRole('img', { name: '작업 폴더: 문서함' })
    await say('안녕')
    await waitFor(() => expect(bubbles()).toHaveLength(1))
    expect(start.mock.calls[0]![0]).toMatchObject({ conversationId: ID, workspaceId: 'wks_docs' })
    vi.spyOn(agent, 'send').mockRejectedValueOnce(Object.assign(new Error('scope'), { rejectionCode: 'scope' }))
    await say('다시')
    await waitFor(() => expect(start).toHaveBeenCalledTimes(2))
    expect(start.mock.calls[1]![0]).toMatchObject({ conversationId: ID, workspaceId: 'wks_docs' })
  })

  test('the host is told how far the message box grew, up to two lines, and only when that changes', () => {
    const watched = new Map<Element, () => void>()
    vi.stubGlobal(
      'ResizeObserver',
      class {
        constructor(private cb: () => void) {}
        observe(el: Element) {
          watched.set(el, this.cb)
        }
        unobserve() {}
        disconnect() {}
      },
    )
    try {
      const { agent } = agentWithDoc()
      const onGrow = vi.fn()
      const { container } = renderUi(<AgentMiniChat agent={agent} topic={topic()} onGrow={onGrow} />)
      const field = container.querySelector<HTMLElement>('.aui-composer-input')!
      expect(watched.has(field)).toBe(true)
      const at = (height: number) => {
        Object.defineProperty(field, 'offsetHeight', { configurable: true, value: height })
        watched.get(field)!()
      }
      at(0)
      expect(onGrow).not.toHaveBeenCalled()
      at(field.offsetHeight + 22)
      expect(onGrow).toHaveBeenLastCalledWith(22)
      at(200)
      expect(onGrow).toHaveBeenLastCalledWith(44)
      at(240)
      expect(onGrow).toHaveBeenCalledTimes(2)
      at(0)
      expect(onGrow).toHaveBeenLastCalledWith(0)
    } finally {
      vi.unstubAllGlobals()
    }
  })
})

describe('AgentMiniChat when things go wrong', () => {
  const pick = async (name: string, option: string) => {
    const combo = screen.getAllByRole('combobox').find((b) => document.querySelector(`label[for="${b.id}"]`)?.textContent === name)!
    fireEvent.click(combo)
    await waitFor(() => expect(combo.getAttribute('aria-expanded')).toBe('true'))
    fireEvent.click(within(document.getElementById(combo.getAttribute('aria-controls')!)!).getByRole('option', { name: option }))
  }
  // What the small chat says above the conversation.
  const notice = () => document.querySelector('.aui-mini > .aui-notice')
  const attach = (name: string) =>
    fireEvent.change(screen.getByTestId('attach-input'), { target: { files: [new File(['x'], name, { type: 'text/plain' })] } })

  test('a conversation the app lost shows as not started, and the next message begins it again under its id', async () => {
    const { agent } = agentWithDoc()
    await agent.start({ conversationId: ID, context: { kind: 'doc', id: 'doc_1', title: '장보기' } })
    // The store marks it lost when a command finds it gone; started again, it is not.
    let lost = true
    let cache: { from: unknown; lost: boolean; rows: unknown } | null = null
    const sessions = {
      subscribe: agent.sessions.subscribe,
      getSnapshot: () => {
        const from = agent.sessions.getSnapshot()
        if (!cache || cache.from !== from || cache.lost !== lost) cache = { from, lost, rows: from.map((s) => (s.id === ID && lost ? { ...s, status: 'exited' as const, lost: true } : s)) }
        return cache.rows as typeof from
      },
    }
    const start = vi.spyOn(agent, 'start').mockImplementation(async (args) => {
      lost = false
      return args.conversationId!
    })
    const send = vi.spyOn(agent, 'send')
    renderUi(<AgentMiniChat agent={{ ...agent, sessions }} topic={topic({ quote: undefined })} />)
    expect(box().getAttribute('contenteditable')).toBe('true')
    expect(screen.getByText('어떻게 고칠지 적으십시오. 고른 줄을 함께 보냅니다.')).toBeTruthy()
    await say('다시')
    await waitFor(() => expect(send).toHaveBeenCalledWith(ID, '다시'))
    expect(start).toHaveBeenCalledWith(expect.objectContaining({ conversationId: ID }))
  })

  test('an effort the new conversation would not take is said, and the first message goes all the same', async () => {
    const { agent } = agentWithDoc()
    vi.spyOn(agent, 'setEffort').mockRejectedValue(new Error('effort_refused'))
    const send = vi.spyOn(agent, 'send')
    renderUi(<AgentMiniChat agent={agent} topic={topic({ quote: undefined })} />)
    await pick('에이전트: 기본 에이전트', 'Claude Code')
    await pick('사고모드: 기본 사고모드', '높음')
    await say('안녕')
    await waitFor(() => expect(send).toHaveBeenCalledWith(ID, '안녕'))
    await waitFor(() => expect(notice()?.textContent).toContain('effort_refused'))
  })

  test('a file that does not upload with the first message is said, and the message waits in its box with it', async () => {
    const { agent } = agentWithDoc()
    vi.spyOn(agent, 'stageFile').mockRejectedValueOnce(new Error('too_big'))
    const send = vi.spyOn(agent, 'send')
    renderUi(<AgentMiniChat agent={agent} topic={topic({ quote: undefined })} />)
    attach('큰 파일.bin')
    await say('이 파일대로')
    await waitFor(() => expect(notice()?.textContent).toContain('too_big'))
    await waitFor(() => expect(box().textContent).toBe('이 파일대로'))
    expect(send).not.toHaveBeenCalled()
    expect(screen.getByRole('group', { name: '첨부 파일' }).textContent).toContain('큰 파일.bin')
    await say('이 파일대로')
    await waitFor(() => expect(send).toHaveBeenCalledWith(ID, '이 파일대로', { ids: ['att_fake1'], shown: [{ name: '큰 파일.bin' }] }))
    await waitFor(() => expect(notice()).toBeNull())
  })

  test('a message that fails after the window moved to another conversation is back in its box when it returns', async () => {
    const { agent } = agentWithDoc()
    await agent.start({ conversationId: ID })
    let fail!: (e: Error) => void
    vi.spyOn(agent, 'send').mockImplementationOnce(() => new Promise<void>((_, reject) => (fail = reject)))
    const view = renderUi(<AgentMiniChat agent={agent} topic={topic({ quote: undefined })} />)
    await say('잃으면 안 되는 글')
    await waitFor(() => expect(fail).toBeTypeOf('function'))
    view.rerender(<AgentMiniChat agent={agent} topic={topic({ id: 'conv_BBBBBBBBBBBBBBBBBBBBBB', quote: undefined })} />)
    fail(new Error('offline'))
    await new Promise((r) => setTimeout(r, 0))
    view.rerender(<AgentMiniChat agent={agent} topic={topic({ quote: undefined })} />)
    await waitFor(() => expect(box().textContent).toBe('잃으면 안 되는 글'))
  })

  test('a call that moves the same subject’s conversation keeps the quote the window shows', () => {
    const { agent } = agentWithDoc()
    const view = renderUi(<AgentMiniChat agent={agent} topic={topic()} />)
    fireEvent.click(screen.getByRole('button', { name: '고른 줄 빼기' }))
    view.rerender(<AgentMiniChat agent={agent} topic={topic({ id: 'conv_BBBBBBBBBBBBBBBBBBBBBB', workspaceId: 'wks_a', keepQuote: true })} />)
    expect(screen.queryByTestId('mini-quote')).toBeNull()
    view.rerender(<AgentMiniChat agent={agent} topic={topic({ quote: '우유' })} />)
    expect(screen.getByTestId('mini-quote').textContent).toContain('우유')
  })
})

describe('useAgentWorking', () => {
  test('is true from the turn until its approval is answered, and false for no conversation', async () => {
    const { agent } = agentWithDoc()
    const { result } = renderHook(({ id }: { id: string | null }) => useAgentWorking(agent, id), { initialProps: { id: ID as string | null } })
    expect(result.current).toBe(false)
    await agent.start({ conversationId: ID, context: { kind: 'doc', id: 'doc_1', title: '장보기' } })
    expect(result.current).toBe(false)
    await agent.send(ID, '굵게 고쳐 줘')
    await waitFor(() => expect(result.current).toBe(true))
    await waitFor(() => expect(agent.conversation(ID).getSnapshot()?.permissions).toHaveLength(1))
    expect(result.current).toBe(true)
    await agent.respond(ID, agent.conversation(ID).getSnapshot()!.permissions[0]!.id, 'allow_once')
    await waitFor(() => expect(result.current).toBe(false))
  })
})
