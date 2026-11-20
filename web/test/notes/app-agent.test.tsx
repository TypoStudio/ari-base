// The notes card on the real adapter (P5), against the app played by `DeviceDouble` and the real
// server/ with token auth: the agent's add_note at /api/mcp refreshing the list (F5), "talk" starting
// a conversation about a note, and "summarise" over runners.ask (F6).
import { afterAll, beforeAll, expect, test, vi } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import type { AgentSide } from '../../src/base/agent/agent'
import type { Lang } from '@ari/agent-ui'
import { NotesCard } from '../../src/notes/NotesCard'
import { addNote, listNotes } from '../../src/notes/notesApi'
import { LIVE, RUNNER, SLOW, useAppDevice } from '../base/appDevice'
import { renderApp as renderBase, startServer, type TestServer } from '../base/helpers'

const dev = useAppDevice()
let server: TestServer
beforeAll(async () => {
  server = await startServer()
  vi.stubGlobal('fetch', server.fetch)
})
afterAll(() => server?.stop())

const renderApp = (agent: AgentSide, at?: string, lang?: Lang) => renderBase(agent, at, lang, <NotesCard />)
const row = (title: string) => screen.getAllByText(title)[0]!.closest('article') as HTMLElement

test('the agent finishing add_note in a live conversation refreshes the notes (F5)', async () => {
  const reads = dev.snapshotReads.length
  renderApp(dev.createAppAgent({ lang: 'ko' }))
  await screen.findByRole('link', { name: '실행 중 1' }, SLOW)
  await screen.findByPlaceholderText('새 메모 제목')

  // Live means after this page read the conversation's snapshot: the double's snapshot covers every
  // event recorded before it is read, and a call the snapshot already holds is history, which never
  // calls onToolDone. Recording earlier made this test fail whenever the read came late.
  await waitFor(() => expect(dev.snapshotReads.slice(reads)).toContain(LIVE), SLOW)
  // The call as the app's tool host makes it on the server (an `mcp` token at /api/mcp), and then the
  // events the app records for it — the same name and `source: "host"` that the app's own test of this
  // call asserts (app/src-tauri/tests/toolhost.rs, an_http_conversation_calls_add_note_on_the_real_server;
  // fixture variants/conversation.tool-call.host).
  const input = { title: '에이전트가 남긴 메모' }
  const result = await server.callTool('add_note', input)
  expect(result.isError).toBeUndefined()
  expect(screen.queryByText('에이전트가 남긴 메모')).toBeNull()
  dev.record(LIVE, { type: 'conversation.tool-call', turnId: 'turn_a', toolUseId: 'toolu_1', name: 'add_note', input, source: 'host' })
  dev.record(LIVE, { type: 'conversation.tool-result', turnId: 'turn_a', toolUseId: 'toolu_1', ok: true, text: JSON.stringify(result.structuredContent) })

  expect(await screen.findByText('에이전트가 남긴 메모', {}, SLOW)).toBeTruthy()
})

test('"talk" on a note starts a conversation with its context and instructions, and opens it', async () => {
  const note = await addNote({ title: '이사 계획' })
  renderApp(dev.createAppAgent({ lang: 'ko' }))
  await screen.findByText('이사 계획', {}, SLOW)
  await screen.findByRole('link', { name: '실행 중 1' }, SLOW)

  fireEvent.click(within(row('이사 계획')).getByRole('button', { name: '에이전트와 이야기' }))

  await waitFor(() => expect(location.pathname).toMatch(/^\/sessions\/conv_/), SLOW)
  const start = [...dev.device.received].reverse().find((r) => r.inner.type === 'conversation.start')!.inner as unknown as Record<string, unknown>
  expect(start['context']).toEqual({ kind: 'note', id: String(note.id), title: '이사 계획' })
  expect(start['instructions']).toContain(`note with id ${note.id}`)
  expect(start['runnerId']).toBe('rnr_claude')
  expect(start['conversationId']).toBe(location.pathname.split('/')[2])
  // The page found the conversation the store now holds.
  await screen.findByText('아직 대화가 없습니다', {}, SLOW).catch((e) => {
    console.log(document.body.textContent?.slice(0, 600))
    throw e
  })
})

test('"summarise" asks over runners.ask with the app’s own runner, checks the JSON, and saves it on the note (F6)', async () => {
  await addNote({ title: '장보기', body: '우유, 계란' })
  // The first answer is not valid against the schema; askJson asks once more.
  const answers = ['{"summary": 3}', '{"summary":"우유와 계란","tags":["장보기"]}']
  dev.askAnswer = answers[0]!
  dev.device.stub('POST /v1/conversations/-/commands', async (request) => {
    const inner = (await dev.device.openCommand(request.body as never)) as unknown as Record<string, unknown>
    dev.device.received.push({ path: request.path, frame: request.body as never, inner: inner as never })
    const result = inner['type'] === 'runners.list' ? { runners: [RUNNER] } : inner['type'] === 'runners.ask' ? { text: answers.shift() ?? '' } : {}
    return {
      body: await dev.device.sealEvent('-', { type: 'command.completed', conversationId: '-', generation: 0, seq: 0, emittedAtMs: Date.now(), commandId: inner['commandId'], clientRequestId: inner['clientRequestId'], outcome: 'ok', revision: 0, result }),
    }
  })
  renderApp(dev.createAppAgent({ lang: 'ko' }))
  await screen.findByText('장보기', {}, SLOW)
  await screen.findByRole('link', { name: '실행 중 1' }, SLOW)

  fireEvent.click(within(row('장보기')).getByRole('button', { name: '요약' }))

  await waitFor(() => expect(within(row('장보기')).getByText('우유와 계란')).toBeTruthy(), SLOW)
  const asks = dev.device.received.filter((r) => r.inner.type === 'runners.ask').map((r) => r.inner as unknown as Record<string, unknown>)
  expect(asks).toHaveLength(2)
  // The page names no runner: the app picks its role default (README §3.2 러너), the page does not guess one.
  expect(asks.map((a) => 'runnerId' in a)).toEqual([false, false])
  expect(String(asks[1]!['prompt'])).toContain('answer.tags is required')
  const saved = (await listNotes()).find((n) => n.title === '장보기')!
  expect(saved.summary).toBe('우유와 계란')
  expect(saved.tags).toEqual(['장보기'])
})
