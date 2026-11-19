import { describe, expect, test, vi } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { renderUi } from '../../test/render'
import { createFakeAgent } from '../agentSide/fake'
import { AgentMiniChat, quoted, type MiniChatTopic } from './AgentMiniChat'

const topic = (over: Partial<MiniChatTopic> = {}): MiniChatTopic => ({
  key: 'note_1',
  title: '장보기',
  context: { kind: 'note', id: 'note_1', title: '장보기' },
  instructions: 'Read the note, then change it.',
  quote: '달걀 한 판',
  ...over,
})

function agentWithNote() {
  const note = { id: 'note_1', body: '- 우유\n- 달걀 한 판\n' }
  const update = vi.fn(async (args: Record<string, unknown>) => {
    note.body = String(args.body)
    return { id: note.id }
  })
  const agent = createFakeAgent({ lang: 'ko', stepMs: 0, tools: { read_note: async () => ({ ...note }), update_note: update } })
  return { agent, note, update }
}
const say = async (text: string) => {
  const box = within(screen.getByTestId('agent-mini-chat')).getByRole('textbox')
  box.textContent = text
  fireEvent.input(box)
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
  test('is not there until the host hands it a topic', () => {
    const { agent } = agentWithNote()
    renderUi(<AgentMiniChat agent={agent} topic={null} onClose={() => {}} />)
    expect(screen.queryByTestId('agent-mini-chat')).toBeNull()
  })

  test('the first message starts the conversation about the topic, with the quote in front, after the host has saved', async () => {
    const { agent } = agentWithNote()
    const start = vi.spyOn(agent, 'start')
    const order: string[] = []
    const send = vi.spyOn(agent, 'send').mockImplementation(async () => void order.push('send'))
    renderUi(<AgentMiniChat agent={agent} topic={topic()} onClose={() => {}} beforeSend={async () => void order.push('saved')} />)
    expect(screen.getByRole('dialog', { name: '에이전트와 대화 — 장보기' })).toBeTruthy()
    expect(screen.getByTestId('mini-quote').textContent).toContain('달걀 한 판')

    await say('두 판으로 바꿔 줘')

    await waitFor(() => expect(send).toHaveBeenCalled())
    expect(start).toHaveBeenCalledWith({ context: { kind: 'note', id: 'note_1', title: '장보기' }, instructions: 'Read the note, then change it.' })
    expect(send.mock.calls[0]![1]).toBe('> 달걀 한 판\n\n두 판으로 바꿔 줘')
    expect(order).toEqual(['saved', 'send'])
    // The quote went with that message: the next one is on its own.
    await waitFor(() => expect(screen.queryByTestId('mini-quote')).toBeNull())
  })

  test('the tool the agent calls waits for the approval in this window, and the note is changed after it', async () => {
    const { agent, note, update } = agentWithNote()
    renderUi(<AgentMiniChat agent={agent} topic={topic()} onClose={() => {}} />)
    await say('굵게 고쳐 줘')

    fireEvent.click(await screen.findByRole('button', { name: '이번만 허용' }))

    await waitFor(() => expect(update).toHaveBeenCalledWith({ id: 'note_1', body: '- 우유\n- **달걀 한 판**\n' }))
    expect(note.body).toContain('**달걀 한 판**')
    await screen.findByText('메모를 고쳤습니다.')
  })

  test('asking again from another line goes on with the same conversation; another topic starts its own', async () => {
    const { agent } = agentWithNote()
    const start = vi.spyOn(agent, 'start')
    const view = renderUi(<AgentMiniChat agent={agent} topic={topic()} onClose={() => {}} />)
    await say('안녕')
    await waitFor(() => expect(bubbles()).toHaveLength(1))

    view.rerender(<AgentMiniChat agent={agent} topic={topic({ quote: '우유' })} onClose={() => {}} />)
    expect(screen.getByTestId('mini-quote').textContent).toContain('우유')
    await say('이건 어때')
    await waitFor(() => expect(bubbles()).toHaveLength(2))
    expect(start).toHaveBeenCalledTimes(1)

    view.rerender(<AgentMiniChat agent={agent} topic={topic({ key: 'note_2', title: '여행', quote: undefined })} onClose={() => {}} />)
    expect(screen.queryByTestId('mini-quote')).toBeNull()
    expect(bubbles()).toHaveLength(0)
    // Back on the first: its conversation is still the one shown.
    view.rerender(<AgentMiniChat agent={agent} topic={topic({ quote: undefined })} onClose={() => {}} />)
    expect(bubbles()).toHaveLength(2)
  })

  test('the quote can be left out, and a new conversation can be started in place of the open one', async () => {
    const { agent } = agentWithNote()
    const send = vi.spyOn(agent, 'send')
    renderUi(<AgentMiniChat agent={agent} topic={topic()} onClose={() => {}} />)
    fireEvent.click(screen.getByRole('button', { name: '고른 줄 빼기' }))
    await say('안녕')
    await waitFor(() => expect(send).toHaveBeenCalled())
    expect(send.mock.calls[0]![1]).toBe('안녕')
    await waitFor(() => expect(bubbles()).toHaveLength(1))

    fireEvent.click(screen.getByRole('button', { name: '새 대화' }))
    expect(bubbles()).toHaveLength(0)
    expect(screen.queryByRole('button', { name: '새 대화' })).toBeNull()
  })

  test('a start that is refused leaves the message in the box and no conversation behind', async () => {
    const { agent } = agentWithNote()
    vi.spyOn(agent, 'start').mockRejectedValue(new Error('runner_required'))
    renderUi(<AgentMiniChat agent={agent} topic={topic()} onClose={() => {}} />)
    await say('고쳐 줘')
    await screen.findByText(/runner_required/)
    expect(within(screen.getByTestId('agent-mini-chat')).getByRole('textbox').textContent).toBe('고쳐 줘')
    expect(screen.getByTestId('mini-quote')).toBeTruthy()
  })

  test('closing asks the host, which takes the topic away', () => {
    const { agent } = agentWithNote()
    const onClose = vi.fn()
    renderUi(<AgentMiniChat agent={agent} topic={topic()} onClose={onClose} />)
    fireEvent.click(screen.getByRole('button', { name: '닫기' }))
    expect(onClose).toHaveBeenCalled()
  })
})
