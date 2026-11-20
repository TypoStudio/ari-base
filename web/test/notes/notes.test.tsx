// The notes card against a real server/ (token auth), with the fake agent for the agent half:
// renewing the window's token, add, start a conversation from a note, the agent's add_note
// refreshing the list (F5), and summarise saving summary and tags (F6).
import { afterAll, beforeAll, expect, test, vi } from 'vitest'
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { createFakeAgent } from '../../src/base/agent/fake'
import { api } from '../../src/base/api'
import { addNote, listNotes } from '../../src/notes/notesApi'
import type { Lang } from '@ari/agent-ui'
import type { AgentSide } from '../../src/base/agent/agent'
import { NotesCard } from '../../src/notes/NotesCard'
import { notesReply } from '../../src/notes/fake'
import { renderApp as renderBase, signToken, startServer, type TestServer } from '../base/helpers'

let server: TestServer
const invoked: string[] = []

beforeAll(async () => {
  server = await startServer()
  vi.stubGlobal('fetch', server.fetch)
  // An app window: the app's IPC hands out a token that has already expired, then renews it.
  vi.stubGlobal('__TAURI__', {
    core: {
      invoke: async (cmd: string) => {
        invoked.push(cmd)
        if (cmd === 'resolve_window_login') return signToken(-60)
        if (cmd === 'standalone_renew_login') return signToken()
        throw new Error(`unexpected ${cmd}`)
      },
    },
  })
})
afterAll(async () => {
  vi.unstubAllGlobals()
  await server?.stop()
})

const fake = () => createFakeAgent({ stepMs: 0, tools: { add_note: (args) => addNote(args as { title: string }) }, reply: notesReply() })
const renderApp = (agent: AgentSide, at?: string, lang?: Lang) => renderBase(agent, at, lang, <NotesCard />)
// A note's row: the first element with its title is the title itself (a tag may say it again).
const row = (title: string) => screen.getAllByText(title)[0]!.closest('article') as HTMLElement

test('a refused token is renewed once through the app, then used', async () => {
  expect(await listNotes()).toEqual([])
  expect(invoked).toEqual(['resolve_window_login', 'standalone_renew_login'])
  await listNotes()
  expect(invoked).toHaveLength(2)
})

test('a request without a body still goes as JSON (DELETE)', async () => {
  const note = await addNote({ title: '지울 메모' })
  await expect(api('DELETE', `/api/notes/${note.id}`)).resolves.toBeUndefined()
})

test('Enter twice quickly adds the note once', async () => {
  renderApp(fake())
  const input = await screen.findByPlaceholderText('새 메모 제목')
  fireEvent.change(input, { target: { value: '한 번만' } })
  fireEvent.keyDown(input, { key: 'Enter' })
  fireEvent.keyDown(input, { key: 'Enter' })
  expect(await screen.findByText('한 번만')).toBeTruthy()
  expect((await listNotes()).filter((n) => n.title === '한 번만')).toHaveLength(1)
})

test('the card lists notes and adds one', async () => {
  await addNote({ title: '독서 목록' })
  renderApp(fake())
  expect(await screen.findByText('독서 목록')).toBeTruthy()
  fireEvent.change(screen.getByPlaceholderText('새 메모 제목'), { target: { value: '여행 준비' } })
  fireEvent.click(screen.getByRole('button', { name: '추가' }))
  expect(await screen.findByText('여행 준비')).toBeTruthy()
  expect((await listNotes()).map((n) => n.title).slice(0, 2)).toEqual(['여행 준비', '독서 목록'])
  expect(screen.getByPlaceholderText('새 메모 제목')).toHaveProperty('value', '')
})

test('"talk to the agent" starts a conversation about that note, with instructions, and opens it', async () => {
  const agent = fake()
  const start = vi.spyOn(agent, 'start')
  const note = await addNote({ title: '이사 계획' })
  renderApp(agent)
  await screen.findByText('이사 계획')
  fireEvent.click(within(row('이사 계획')).getByRole('button', { name: '에이전트와 이야기' }))
  await waitFor(() => expect(location.pathname).toMatch(/^\/sessions\/s/))
  expect(start).toHaveBeenCalledWith({ context: { kind: 'note', id: String(note.id), title: '이사 계획' }, instructions: expect.stringContaining(`note with id ${note.id}`) })
  // The note's text is data, not instructions.
  expect(start.mock.calls[0]![0].instructions).not.toContain('이사 계획')
  expect(await screen.findByText(/이 대화의 지침: .*add_note/)).toBeTruthy()
})

test('the agent adding a note in a conversation refreshes the list (F5)', async () => {
  const agent = fake()
  const note = await addNote({ title: '운동 기록' })
  renderApp(agent)
  await screen.findByText('운동 기록')
  const id = await agent.start({ context: { kind: 'note', id: String(note.id), title: '운동 기록' } })
  await act(() => agent.send(id, '메모 남겨 줘'))
  // The write tool waits for the permission box; answer it the way the chat window does.
  const request = await waitFor(() => {
    const p = agent.conversation(id).getSnapshot()!.permissions[0]
    expect(p).toBeTruthy()
    return p!
  })
  expect(screen.queryByText('후속: 운동 기록')).toBeNull()
  await act(() => agent.respond(id, request.id, 'allow_once'))
  expect(await screen.findByText('후속: 운동 기록')).toBeTruthy()
})

test('the permission prompt is answered in the conversation screen', async () => {
  const agent = fake()
  const id = await agent.start({ context: { kind: 'note', id: '1', title: '휴가' } })
  renderApp(agent, `/sessions/${id}`)
  await act(() => agent.send(id, 'add a note'))
  fireEvent.click(await screen.findByRole('button', { name: '이번만 허용' }))
  await waitFor(() => expect(agent.conversation(id).getSnapshot()!.session.status).toBe('idle'))
  expect(screen.getByText('메모를 저장했습니다.')).toBeTruthy()
  expect((await listNotes()).some((n) => n.title === '후속: 휴가')).toBe(true)
})

test('"summarise" asks the agent for { summary, tags } and saves them on the note (F6)', async () => {
  const agent = fake()
  const ask = vi.spyOn(agent, 'askJson')
  await addNote({ title: '장보기', body: '우유, 계란, 두부' })
  renderApp(agent)
  await screen.findByText('장보기')
  fireEvent.click(within(row('장보기')).getByRole('button', { name: '요약' }))
  await waitFor(() => expect(within(row('장보기')).getByText('계란')).toBeTruthy())
  expect(ask.mock.calls[0]![0].prompt).toContain('# 장보기\n우유, 계란, 두부')
  const saved = (await listNotes()).find((n) => n.title === '장보기')!
  expect(saved.summary).toBe('장보기 우유, 계란, 두부')
  expect(saved.tags).toEqual(['장보기', '우유', '계란'])
  expect(within(row('장보기')).getByText('장보기 우유, 계란, 두부')).toBeTruthy()
})
