// The three routes, the side navigation, tiles → filtered list, and unknown paths.
import { beforeEach, describe, expect, test, vi } from 'vitest'
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { navigate } from '../../src/base/router'
import type { ConversationView } from '../../src/base/agent/agent'
import { createFakeAgent } from '../../src/base/agent/fake'
import { renderApp } from './helpers'

beforeEach(() => {
  // No server here: the notes card gets an empty list.
  vi.stubGlobal('fetch', async () => new Response('{"data":[]}', { status: 200, headers: { 'Content-Type': 'application/json' } }))
})

describe('routes', () => {
  test('/ is the dashboard with tiles, runners and notes', async () => {
    renderApp(createFakeAgent({ stepMs: 0, seed: true }))
    expect(screen.getByRole('heading', { level: 1, name: '대시보드' })).toBeTruthy()
    expect(screen.getByRole('heading', { name: '에이전트' })).toBeTruthy()
    expect(await screen.findByText('메모가 없습니다')).toBeTruthy()
    // The seed has one conversation that ended today and one that ended yesterday.
    expect(screen.getByRole('link', { name: '오늘 끝남 1' })).toBeTruthy()
    expect(screen.getByRole('link', { name: '응답 필요 0' })).toBeTruthy()
  })

  test('the side navigation moves between pages without a reload', async () => {
    renderApp(createFakeAgent({ stepMs: 0, seed: true }))
    const nav = screen.getByRole('navigation')
    fireEvent.click(within(nav).getByRole('link', { name: '대화' }))
    expect(location.pathname).toBe('/sessions')
    expect(await screen.findByRole('heading', { level: 1, name: '대화' })).toBeTruthy()
    fireEvent.click(within(nav).getByRole('link', { name: '대시보드' }))
    expect(location.pathname).toBe('/')
  })

  test('a tile opens the list filtered to its state', async () => {
    renderApp(createFakeAgent({ stepMs: 0, seed: true }))
    fireEvent.click(screen.getByRole('link', { name: '오늘 끝남 1' }))
    expect(location.pathname + location.search).toBe('/sessions?state=endedToday')
    const list = await screen.findByTestId('session-list')
    // Only today's: the ended group holds one row (the list collapses ended rows behind its header).
    expect(within(list).getByText(/종료/)).toBeTruthy()
    expect(within(list).getByText('1')).toBeTruthy()
  })

  test('/sessions/:id shows that conversation, and an unknown one says so', async () => {
    const agent = createFakeAgent({ stepMs: 0, seed: true })
    renderApp(agent, '/sessions/seed-1')
    expect(await screen.findByText('정리했습니다.')).toBeTruthy()
    renderApp(agent, '/sessions/nope')
    expect(screen.getByText('이 대화를 찾을 수 없습니다')).toBeTruthy()
  })

  test('an unknown path is a not-found page with a way home', () => {
    renderApp(createFakeAgent({ stepMs: 0 }), '/nowhere')
    expect(screen.getByText('없는 페이지입니다')).toBeTruthy()
    fireEvent.click(screen.getByRole('link', { name: '대시보드로' }))
    expect(location.pathname).toBe('/')
  })

  test('English', async () => {
    renderApp(createFakeAgent({ stepMs: 0, lang: 'en' }), '/', 'en')
    expect(screen.getByRole('heading', { level: 1, name: 'Dashboard' })).toBeTruthy()
    expect(await screen.findByText('No notes yet')).toBeTruthy()
  })
})

test('runners are probed when the dashboard opens, and settings open from the card', async () => {
  const agent = createFakeAgent({ stepMs: 5 })
  const probe = vi.spyOn(agent, 'probeRunners')
  const settings = vi.spyOn(agent, 'openSettings')
  renderApp(agent)
  expect(probe).toHaveBeenCalledOnce()
  await waitFor(() => expect(screen.getByTestId('runner-claude').textContent).toContain('확인 중'))
  await waitFor(() => expect(screen.getByTestId('runner-claude').textContent).toContain('사용 가능'))
  fireEvent.click(screen.getByRole('button', { name: '설정 열기' }))
  await waitFor(() => expect(settings).toHaveBeenCalledOnce())
})

test('an action that fails says so', async () => {
  const agent = createFakeAgent({ stepMs: 0 })
  vi.spyOn(agent, 'openSettings').mockRejectedValue(new Error('agent_not_connected'))
  renderApp(agent)
  fireEvent.click(screen.getByRole('button', { name: '설정 열기' }))
  expect(await screen.findByText('작업을 마치지 못했습니다')).toBeTruthy()
})

describe('addresses', () => {
  test('a path that does not decode is not found rather than a crash', () => {
    renderApp(createFakeAgent({ stepMs: 0 }), '/sessions/%E0%A4%A')
    expect(screen.getByText('없는 페이지입니다')).toBeTruthy()
  })

  test('an unknown ?state= shows every conversation', async () => {
    renderApp(createFakeAgent({ stepMs: 0, seed: true }), '/sessions?state=bogus')
    expect(screen.getByRole('radio', { name: '모두' }).getAttribute('aria-checked')).toBe('true')
  })

  test('the filter control changes the address, and back returns', async () => {
    renderApp(createFakeAgent({ stepMs: 0, seed: true }), '/sessions')
    fireEvent.click(screen.getByRole('radio', { name: '실행 중' }))
    expect(location.search).toBe('?state=running')
    history.back()
    await waitFor(() => expect(location.search).toBe(''))
    await waitFor(() => expect(screen.getByRole('radio', { name: '모두' }).getAttribute('aria-checked')).toBe('true'))
  })

  test('a conversation page opened before its session is known fills in when it appears', async () => {
    // A store for an id the agent side has not loaded yet (a reload on /sessions/:id): null, then the view.
    let view: ConversationView | null = null
    const listeners = new Set<() => void>()
    const store = { subscribe: (l: () => void) => (listeners.add(l), () => void listeners.delete(l)), getSnapshot: () => view }
    const agent = { ...createFakeAgent({ stepMs: 0 }), conversation: () => store }
    renderApp(agent, '/sessions/s-later')
    expect(screen.getByText('이 대화를 찾을 수 없습니다')).toBeTruthy()
    view = { session: { id: 's-later', status: 'idle', runnerId: 'claude', model: 'sonnet' }, items: [{ kind: 'user', key: 'u1', text: '안녕' }], permissions: [] }
    act(() => listeners.forEach((l) => l()))
    expect(await screen.findByText('안녕')).toBeTruthy()
  })

  test('the fake keeps one store per id, known or not', async () => {
    const agent = createFakeAgent({ stepMs: 0 })
    const id = await agent.start({})
    expect(agent.conversation(id)).toBe(agent.conversation(id))
    expect(agent.conversation('later')).toBe(agent.conversation('later'))
  })
})

describe('a conversation page', () => {
  // The page is one component instance per route; a failure belongs to the conversation it was on.
  test('a failure on conversation A is not shown on conversation B', async () => {
    const agent = createFakeAgent({ stepMs: 0, lang: 'en' })
    const a = await agent.start({ context: { kind: 'note', id: '1', title: 'A' } })
    const b = await agent.start({ context: { kind: 'note', id: '2', title: 'B' } })
    vi.spyOn(agent, 'end').mockRejectedValue(new Error('agent_not_connected'))
    renderApp(agent, `/sessions/${a}`, 'en')
    // "End session" is a labelled button of the header bar (it used to sit in the bar's ⋯ menu).
    const strip = await screen.findByTestId('chat-strip')
    fireEvent.click(within(strip).getByRole('button', { name: 'End session' }))
    const failed = await screen.findByText(/did not finish/i)
    act(() => navigate(`/sessions/${b}`))
    await waitFor(() => expect(location.pathname).toBe(`/sessions/${b}`))
    expect(screen.queryByText(failed.textContent!)).toBeNull()
  })
})
