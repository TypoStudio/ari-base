// The real adapter end to end (P5): createAppAgent → @ari/agent-client's stores → the v2 transport →
// this window's IPC (`agent_window_status` / `agent_window_attach` / `agent_loopback_frame`) →
// `DeviceDouble`, which plays the app: sealed frames, a real handshake with the key this document
// made, the conversation list, snapshots, event pages and control commands. The notes are the real
// server/ with token auth. No real app can be driven from a test; this is the whole road short of it.
import { afterAll, afterEach, beforeAll, expect, test, vi } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { DeviceDouble } from '@ari/agent-client/testing'
import type { AgentSide } from '../../src/base/agent/agent'
import { createAppAgent as create } from '../../src/base/agent/app'
import { addNote, listNotes } from '../../src/notes/notesApi'
import { renderApp, signToken, startServer, type TestServer } from './helpers'

let server: TestServer
let device: DeviceDouble
/** Per conversation, the events the app has recorded, in order (seq = index). */
const logs = new Map<string, Record<string, unknown>[]>()
/** Which conversations' snapshots the page has read, in order. */
const snapshotReads: string[] = []
const LIVE = 'conv_LiveConversation00000A'
const RUNNER = { runnerId: 'rnr_claude', kind: 'cli', type: 'claude', name: 'Claude Code', models: ['opus'], protocol: 'stream-json', hasApiKey: false, envCount: 0 }
let askAnswer = ''

/** Records one event on a conversation, as the app would, for the next events page. */
function record(conversationId: string, event: Record<string, unknown>) {
  const log = logs.get(conversationId) ?? []
  log.push({ conversationId, generation: 0, seq: log.length, emittedAtMs: Date.now(), ...event })
  logs.set(conversationId, log)
}

function snapshotOf(conversationId: string) {
  const start = device.received.find((r) => r.inner.type === 'conversation.start' && r.inner.conversationId === conversationId)?.inner as Record<string, unknown> | undefined
  const context = start?.['context'] as { title?: string } | undefined
  const live = conversationId === LIVE
  return {
    type: 'conversation.snapshot',
    conversationId,
    generation: 0,
    seq: (logs.get(conversationId)?.length ?? 0) - 1,
    emittedAtMs: Date.now(),
    revision: 1,
    state: live ? 'running' : 'idle',
    runnerId: 'rnr_claude',
    model: 'opus',
    mode: '',
    title: live ? '진행 중인 대화' : (context?.title ?? ''),
    ...(context ? { context } : {}),
    turns: live
      ? [
          { turnId: 'turn_q', role: 'user', startedAtMs: 1, endedAtMs: 1, text: '메모를 정리해 줘' },
          { turnId: 'turn_a', role: 'assistant', startedAtMs: 2, endedAtMs: null, text: '정리를 시작합니다.' },
        ]
      : [],
    pendingPermissionIds: [],
    truncatedBeforeSeq: null,
  }
}

beforeAll(async () => {
  server = await startServer()
  vi.stubGlobal('fetch', server.fetch)
  // The double keeps real time: the real client refuses envelopes from a clock two months behind.
  device = await DeviceDouble.create({ nowMs: Date.now(), deploymentId: 'http://127.0.0.1' })
  device.conversations = [
    { conversationId: LIVE, revision: 1, generation: 0, updatedAt: Date.now(), lastSeq: -1, runnerId: 'rnr_claude', model: 'opus', mode: '', title: '진행 중인 대화', state: 'running' },
  ]
  // Control commands: what the app answers for the runner list, the settings and one-off asks.
  device.stub('POST /v1/conversations/-/commands', async (request) => {
    const inner = (await device.openCommand(request.body as never)) as unknown as Record<string, unknown>
    device.received.push({ path: request.path, frame: request.body as never, inner: inner as never })
    const result =
      inner['type'] === 'runners.list' ? { runners: [RUNNER] } : inner['type'] === 'runners.ask' ? { text: askAnswer } : inner['type'] === 'runners.probe' ? { candidates: [] } : {}
    return {
      body: await device.sealEvent('-', {
        type: 'command.completed',
        conversationId: '-',
        generation: 0,
        seq: 0,
        emittedAtMs: Date.now(),
        commandId: inner['commandId'],
        clientRequestId: inner['clientRequestId'],
        outcome: 'ok',
        revision: 0,
        result,
      }),
    }
  })
  // A conversation's snapshot and its events pages.
  device.stub('GET /v1/conversations/conv_', async (request) => {
    const id = decodeURIComponent(request.path.split('/')[3]!)
    if (!request.path.endsWith('/events')) snapshotReads.push(id)
    if (!request.path.endsWith('/events')) return { body: await device.sealSnapshot(id, snapshotOf(id), (logs.get(id)?.length ?? 0) - 1) }
    const after = Number(request.query.get('after') ?? -1)
    const events = (logs.get(id) ?? []).filter((e) => (e['seq'] as number) > after)
    const cursor = events.length ? (events.at(-1)!['seq'] as number) : after
    return { body: await device.sealEventPage(id, events, cursor, 0) }
  })
  const app = device.appInvoke()
  vi.stubGlobal('__TAURI__', {
    core: {
      invoke: async (cmd: string, args?: Record<string, unknown>) => {
        if (cmd === 'resolve_window_login' || cmd === 'standalone_renew_login') return signToken()
        return app.invoke(cmd, args)
      },
    },
  })
})
afterAll(async () => {
  vi.unstubAllGlobals()
  await server?.stop()
})

const SLOW = { timeout: 10_000 }
// One live agent at a time, as in a page: an earlier test's poll loops would take events meant for this one.
const agents: AgentSide[] = []
const createAppAgent: typeof create = (opts) => {
  const agent = create(opts)
  agents.push(agent)
  return agent
}
afterEach(() => {
  for (const agent of agents.splice(0)) agent.dispose()
})
const row = (title: string) => screen.getAllByText(title)[0]!.closest('article') as HTMLElement

test('the dashboard counts the app’s conversations and lists its runner', async () => {
  const agent = createAppAgent({ lang: 'ko' })
  expect(agent.inApp).toBe(true)
  renderApp(agent)

  expect(await screen.findByRole('link', { name: '실행 중 1' }, SLOW)).toBeTruthy()
  expect(await screen.findByTestId('runner-rnr_claude', {}, SLOW)).toBeTruthy()
  await waitFor(() => expect(agent.target.getSnapshot().status).toBe('direct'))
})

test('the agent finishing add_note in a live conversation refreshes the notes (F5)', async () => {
  const reads = snapshotReads.length
  renderApp(createAppAgent({ lang: 'ko' }))
  await screen.findByRole('link', { name: '실행 중 1' }, SLOW)
  await screen.findByPlaceholderText('새 메모 제목')

  // Live means after this page read the conversation's snapshot: the double's snapshot covers every
  // event recorded before it is read, and a call the snapshot already holds is history, which never
  // calls onToolDone. Recording earlier made this test fail whenever the read came late.
  await waitFor(() => expect(snapshotReads.slice(reads)).toContain(LIVE), SLOW)
  // What the tool does on the server, and then the events the app records for the call.
  await addNote({ title: '에이전트가 남긴 메모' })
  expect(screen.queryByText('에이전트가 남긴 메모')).toBeNull()
  // `source: "host"` — the app's tool host answered (fixture variants/conversation.tool-call.host).
  record(LIVE, { type: 'conversation.tool-call', turnId: 'turn_a', toolUseId: 'toolu_1', name: 'add_note', input: { title: '에이전트가 남긴 메모' }, source: 'host' })
  record(LIVE, { type: 'conversation.tool-result', turnId: 'turn_a', toolUseId: 'toolu_1', ok: true, text: '{"id":1}' })

  expect(await screen.findByText('에이전트가 남긴 메모', {}, SLOW)).toBeTruthy()
})

test('the conversation page shows the app’s transcript and what streams after it', async () => {
  renderApp(createAppAgent({ lang: 'ko' }), `/sessions/${LIVE}`)

  expect(await screen.findByText('정리를 시작합니다.', {}, SLOW)).toBeTruthy()
  record(LIVE, { type: 'conversation.delta', turnId: 'turn_a', channel: 'assistant', textDelta: ' 두 개를 합쳤습니다.' })
  // Joined to the turn's paragraph (same stream id as the transcript's), which draws word by word while it streams.
  await waitFor(() => expect(document.body.textContent).toContain('정리를 시작합니다. 두 개를 합쳤습니다.'), SLOW)
})

test('"talk" on a note starts a conversation with its context and instructions, and opens it', async () => {
  const note = await addNote({ title: '이사 계획' })
  renderApp(createAppAgent({ lang: 'ko' }))
  await screen.findByText('이사 계획', {}, SLOW)
  await screen.findByRole('link', { name: '실행 중 1' }, SLOW)

  fireEvent.click(within(row('이사 계획')).getByRole('button', { name: '에이전트와 이야기' }))

  await waitFor(() => expect(location.pathname).toMatch(/^\/sessions\/conv_/), SLOW)
  const start = [...device.received].reverse().find((r) => r.inner.type === 'conversation.start')!.inner as unknown as Record<string, unknown>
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
  askAnswer = answers[0]!
  device.stub('POST /v1/conversations/-/commands', async (request) => {
    const inner = (await device.openCommand(request.body as never)) as unknown as Record<string, unknown>
    device.received.push({ path: request.path, frame: request.body as never, inner: inner as never })
    const result = inner['type'] === 'runners.list' ? { runners: [RUNNER] } : inner['type'] === 'runners.ask' ? { text: answers.shift() ?? '' } : {}
    return {
      body: await device.sealEvent('-', { type: 'command.completed', conversationId: '-', generation: 0, seq: 0, emittedAtMs: Date.now(), commandId: inner['commandId'], clientRequestId: inner['clientRequestId'], outcome: 'ok', revision: 0, result }),
    }
  })
  renderApp(createAppAgent({ lang: 'ko' }))
  await screen.findByText('장보기', {}, SLOW)
  await screen.findByRole('link', { name: '실행 중 1' }, SLOW)

  fireEvent.click(within(row('장보기')).getByRole('button', { name: '요약' }))

  await waitFor(() => expect(within(row('장보기')).getByText('우유와 계란')).toBeTruthy(), SLOW)
  const asks = device.received.filter((r) => r.inner.type === 'runners.ask').map((r) => r.inner as unknown as Record<string, unknown>)
  expect(asks).toHaveLength(2)
  // The page names no runner: the app picks its role default (README §3.2 러너), the page does not guess one.
  expect(asks.map((a) => 'runnerId' in a)).toEqual([false, false])
  expect(String(asks[1]!['prompt'])).toContain('answer.tags is required')
  const saved = (await listNotes()).find((n) => n.title === '장보기')!
  expect(saved.summary).toBe('우유와 계란')
  expect(saved.tags).toEqual(['장보기'])
})
