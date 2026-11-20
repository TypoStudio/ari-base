// The notes card opened in an ordinary browser: no IPC, so no token — the real server refuses the
// notes and the card says why it is empty; on a server without auth the notes show, without the
// agent's buttons.
import { afterAll, beforeAll, describe, expect, test, vi } from 'vitest'
import { screen } from '@testing-library/react'
import type { AgentSide } from '../../src/base/agent/agent'
import { createAppAgent } from '../../src/base/agent/app'
import { createFakeAgent } from '../../src/base/agent/fake'
import { NotesCard } from '../../src/notes/NotesCard'
import { renderApp as renderBase, startServer, type TestServer } from '../base/helpers'

let server: TestServer
beforeAll(async () => {
  server = await startServer()
  vi.stubGlobal('fetch', server.fetch)
})
afterAll(async () => {
  vi.unstubAllGlobals()
  await server?.stop()
})

const renderApp = (agent: AgentSide) => renderBase(agent, '/', 'ko', <NotesCard />)

describe('in an ordinary browser (the real adapter, which finds no app IPC)', () => {
  test('the server refuses the notes, and the card says so', async () => {
    const agent = createAppAgent()
    expect(agent.inApp).toBe(false)
    renderApp(agent)
    expect(await screen.findByText('이 서버는 앱 창에서만 메모를 보여 줍니다.')).toBeTruthy()
    expect(screen.queryByPlaceholderText('새 메모 제목')).toBeNull()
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

