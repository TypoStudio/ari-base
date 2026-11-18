// The hooks: a screen is "hook + component", and a store change re-renders only what it touches.
import { act, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { AskStore, NotifyStore, SessionStore } from '@ari/agent-client'
import { FakeAgentTransport } from '@ari/agent-client/testing'
import { renderUi } from '../../test/render'
import { SessionList } from '../sessions/SessionList'
import { Toasts } from '../status/Toasts'
import { useAsk, useConversation, useSessions, useToasts } from './hooks'
import { TestTarget } from './testTarget'

async function sessionStore() {
  const transport = new FakeAgentTransport()
  transport.sessions = [
    { id: 'a', runnerId: 'r', model: '', status: 'idle', createdAt: 2, lastActivityAt: 2, title: '첫째' },
    { id: 'b', runnerId: 'r', model: '', status: 'idle', createdAt: 1, lastActivityAt: 1, title: '둘째' },
  ]
  const store = new SessionStore(new TestTarget(transport))
  await store.init()
  return { store, transport }
}

describe('useSessions', () => {
  it('feeds SessionList, and follows the store', async () => {
    const { store, transport } = await sessionStore()
    function Screen() {
      return <SessionList sessions={useSessions(store)} onOpen={() => {}} />
    }
    renderUi(<Screen />)
    expect(screen.getByText('첫째')).toBeTruthy()

    act(() => transport.emit('session/update', 'c', { id: 'c', runnerId: 'r', model: '', status: 'running', createdAt: 3, lastActivityAt: 3, title: '셋째' }))
    expect(screen.getByText('셋째')).toBeTruthy()
  })
})

describe('useConversation', () => {
  it('re-renders for its own conversation and not for another one', async () => {
    const { store, transport } = await sessionStore()
    let renders = 0
    function Probe() {
      renders++
      const view = useConversation(store, 'a')
      return <p data-testid="items">{view?.items.map((i) => ('text' in i ? i.text : i.kind)).join('|')}</p>
    }
    renderUi(<Probe />)
    const before = renders

    act(() => transport.emit('session/event', 'b', { sessionId: 'b', event: { type: 'relay', channel: 'assistant', text: '남의 말' } }))
    expect(renders).toBe(before)

    // A prompt raised and decided in the other conversation leaves this one alone too.
    act(() => transport.emit('session/permission', 'b', { sessionId: 'b', requestId: 'p', params: {} }))
    act(() => transport.emit('session/permission-resolved', 'b', { sessionId: 'b', requestId: 'p' }))
    expect(renders).toBe(before)

    act(() => transport.emit('session/event', 'a', { sessionId: 'a', event: { type: 'relay', channel: 'assistant', text: '내 말' } }))
    expect(renders).toBe(before + 1)
    expect(screen.getByTestId('items').textContent).toBe('내 말')
  })
})

describe('useToasts', () => {
  it('opens a card by running its action and taking it down', async () => {
    const notify = new NotifyStore({ hasFocus: () => true, systemNotify: () => {} })
    let opened = 0
    let open: ((id: string) => void) | null = null
    function Screen() {
      const { toasts, onOpen, onDismiss } = useToasts(notify)
      open = onOpen
      return <Toasts toasts={toasts} onOpen={onOpen} onDismiss={onDismiss} />
    }
    renderUi(<Screen />)
    act(() => notify.agentFinished({ source: 'session', title: '끝났습니다', visible: false, action: () => opened++ }))
    expect(screen.getByText('끝났습니다')).toBeTruthy()

    act(() => open!(notify.getSnapshot().toasts[0]!.id))
    expect(opened).toBe(1)
    expect(screen.queryByText('끝났습니다')).toBeNull()
  })
})

describe('useAsk', () => {
  it('answers askJson’s value and shows the job in flight', async () => {
    const transport = new FakeAgentTransport()
    transport.runners = [{ kind: 'http', id: 'h', type: 'ollama', name: 'h', baseUrl: '', models: [] }]
    transport.askAnswer = '{"n":1}'
    const ask = new AskStore(new TestTarget(transport))
    let api: ReturnType<typeof useAsk> | null = null
    function Probe() {
      api = useAsk(ask)
      return <p data-testid="pending">{api.pending}</p>
    }
    renderUi(<Probe />)
    let value: unknown
    await act(async () => {
      const job = api!.askJson<{ n: number }>({ prompt: 'n', schema: { type: 'object', additionalProperties: false, properties: { n: { type: 'integer' } } } })
      await Promise.resolve()
      expect(screen.getByTestId('pending').textContent).toBe('1')
      value = await job
    })
    expect(value).toEqual({ n: 1 })
    expect(screen.getByTestId('pending').textContent).toBe('0')
  })
})
