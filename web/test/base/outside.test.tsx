// Opened in an ordinary browser: no IPC, so no token and no agent. The agent-dependent parts give
// way to one "open this in the app" notice; the notes card says why it is empty.
import { afterAll, beforeAll, describe, expect, test, vi } from 'vitest'
import { screen } from '@testing-library/react'
import { createAppAgent } from '../../src/base/agent/app'
import { createFakeAgent } from '../../src/base/agent/fake'
import { renderApp, startServer, type TestServer } from './helpers'

let server: TestServer
beforeAll(async () => {
  server = await startServer()
  vi.stubGlobal('fetch', server.fetch)
})
afterAll(async () => {
  vi.unstubAllGlobals()
  await server?.stop()
})

describe('in an ordinary browser (the real adapter, which finds no app IPC)', () => {
  test('the dashboard shows the notice instead of tiles and runners, and the server refuses the notes', async () => {
    const agent = createAppAgent()
    expect(agent.inApp).toBe(false)
    renderApp(agent)
    expect(screen.getByText('앱에서 여십시오')).toBeTruthy()
    expect(screen.getByText(new RegExp(`${__BRAND__.productName} 앱의 창에서`))).toBeTruthy()
    expect(screen.queryByRole('heading', { name: '러너' })).toBeNull()
    expect(screen.queryByRole('link', { name: /응답 필요/ })).toBeNull()
    expect(await screen.findByText('이 서버는 앱 창에서만 메모를 보여 줍니다.')).toBeTruthy()
    expect(screen.queryByPlaceholderText('새 메모 제목')).toBeNull()
  })

  test.each(['/sessions', '/sessions?state=running', '/sessions/abc'])('%s shows the notice', (path) => {
    renderApp(createAppAgent(), path)
    expect(screen.getByText('앱에서 여십시오')).toBeTruthy()
    expect(screen.queryByTestId('session-list')).toBeNull()
  })

  test('English', () => {
    renderApp(createAppAgent(), '/', 'en')
    expect(screen.getByText('Open this in the app')).toBeTruthy()
  })
})

test('a browser on a server without auth (AUTH_MODE=none) sees the notes, without the agent buttons', async () => {
  vi.stubGlobal('fetch', async () => new Response('{"data":[{"id":1,"title":"장보기","body":"","summary":null,"tags":[],"createdAt":"","updatedAt":""}]}', { status: 200 }))
  renderApp(createFakeAgent({ stepMs: 0, inApp: false }))
  expect(await screen.findByText('장보기')).toBeTruthy()
  expect(screen.queryByRole('button', { name: '에이전트와 이야기' })).toBeNull()
  expect(screen.queryByRole('button', { name: '요약' })).toBeNull()
  vi.stubGlobal('fetch', server.fetch)
})

test('inside an app window the real adapter says so (its lists stay empty until the stores exist)', () => {
  vi.stubGlobal('__TAURI__', { core: { invoke: async () => null } })
  expect(createAppAgent().inApp).toBe(true)
  vi.stubGlobal('__TAURI__', undefined)
})
