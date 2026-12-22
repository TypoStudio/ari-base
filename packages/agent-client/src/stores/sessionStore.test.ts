// The session store's behaviour, ported from the source app's store tests with only the Pinia
// scaffolding removed: `vi.mock` of `getAgentTransport` / `agentCan` became a `FakeTarget` over a
// `FakeAgentTransport`, and writes into `timelines` from a mocked call became events on the
// transport — the road live output really takes.
//
//   relay-send-failure.test.ts       a prompt that never lands says so (RLY-5-121)
//   relay-send-rollback.test.ts      a refused prompt takes its bubble back (RLY-5-65)
//   relay-older-history.test.ts      older turns, page by page (IST-26, IST-37)
//   relay-session-live-attach.test.ts  live events after a late boot or a rebuilt transport (IST-58)
//   relay-tool-detail.test.ts        the timeline half: results fold into their calls (RLY-5-66)
//   relay-dialog-windows.test.ts     the session-window half (IST-57)
//   relay-lost-conversation.test.ts  rewritten — see that block

import { beforeEach, describe, expect, it, vi } from 'vitest'

import { RelayError } from '../relay/client'
import { RelayCommandRejectedError } from '../relay/transportShared'
import type { AgentSession } from '../transport/AgentTransport'
import { FakeAgentTransport } from '../transport/fakeTransport'
import { FakeTarget } from './fakeTarget'
import { isConversationGone, SessionStore } from './sessionStore'
import { MAX_ITEMS } from './timeline'

const SESSION = 'conv_1'

let transport: FakeAgentTransport
let target: FakeTarget

beforeEach(() => {
  transport = new FakeAgentTransport()
  transport.decidesPermissionsOnStream = true
  target = new FakeTarget(transport)
})

function store(): SessionStore {
  return new SessionStore(target)
}

function session(overrides: Partial<AgentSession> = {}): AgentSession {
  return { id: SESSION, runnerId: 'rnr_1', model: '', status: 'idle', createdAt: 1, lastActivityAt: 1, ...overrides }
}

/** One event down the live path. */
function emit(event: Record<string, unknown>, sessionId = SESSION) {
  transport.emit('session/event', sessionId, { sessionId, event })
}

const timeline = (s: SessionStore) => s.timelineOf(SESSION)

// ── relay-send-failure ──────────────────────────────────────────────────────────────────────

describe('a model change', () => {
  it('shows on the session at once: a conversation with no live session reports none of its own', async () => {
    transport.sessions = [session({ model: 'first' })]
    const s = store()
    await s.resume(SESSION) // the store learns of the session
    expect(s.getSnapshot().sessions.get(SESSION)?.model).toBe('first')

    await s.setModel(SESSION, 'second')

    expect(transport.modelChanges).toEqual([{ sessionId: SESSION, model: 'second' }])
    expect(s.getSnapshot().sessions.get(SESSION)?.model).toBe('second')
  })

  it('leaves the session as it was when the change is refused', async () => {
    transport.sessions = [session({ model: 'first' })]
    const s = store()
    await s.resume(SESSION) // the store learns of the session
    transport.failNext = new Error('refused')

    await expect(s.setModel(SESSION, 'second')).rejects.toThrow()

    expect(s.getSnapshot().sessions.get(SESSION)?.model).toBe('first')
  })
})

describe('an opening brief that does not land', () => {
  it('leaves the reason in the conversation rather than an empty one', async () => {
    const s = store()
    transport.failNext = new Error('unknown-session')

    await expect(s.send(SESSION, '이 노트를 정리하라')).rejects.toThrow()

    const items = timeline(s)
    // The question is taken back — it was never asked …
    expect(items.some((i) => i.kind === 'user')).toBe(false)
    // … and what is left says why, rather than nothing at all.
    expect(items.at(-1)?.kind).toBe('error')
    expect(items.at(-1)?.text).toContain('unknown-session')
  })

  it('refuses out loud when the target cannot run sessions', async () => {
    target.change({ capabilities: null })
    const s = store()

    await expect(s.send(SESSION, '이 노트를 정리하라')).rejects.toThrow()
    expect(transport.prompts).toEqual([])
  })

  it('shows the files on the message they were sent with (IST-7)', async () => {
    const s = store()
    const sent = vi.spyOn(transport, 'sendPrompt')

    await s.send(SESSION, '이 화면 봐줘', ['att_1'], [{ name: 'shot.png', preview: 'data:image/png;base64,aGk=' }])

    expect(sent).toHaveBeenCalledWith(SESSION, '이 화면 봐줘', ['att_1'])
    const user = timeline(s).find((i) => i.kind === 'user')
    expect(user?.attachments).toEqual([{ name: 'shot.png', preview: 'data:image/png;base64,aGk=' }])
  })

  it('keeps the question when it does land', async () => {
    const s = store()

    await s.send(SESSION, '이 노트를 정리하라')

    expect(timeline(s).at(-1)?.kind).toBe('user')
    expect(timeline(s).some((i) => i.kind === 'error')).toBe(false)
  })
})

// ── relay-send-rollback ─────────────────────────────────────────────────────────────────────

describe('sending a prompt', () => {
  it('keeps the bubble when the prompt lands', async () => {
    const s = store()

    await s.send(SESSION, '커밋 안된 파일 보여줘')

    expect(timeline(s)).toHaveLength(1)
    expect(timeline(s)[0]!.text).toBe('커밋 안된 파일 보여줘')
  })

  it('takes the bubble back when the prompt is refused', async () => {
    const s = store()
    transport.failNext = new RelayCommandRejectedError('revision_conflict', 'moved', true)

    await expect(s.send(SESSION, '커밋 안된 파일 보여줘')).rejects.toThrow()

    expect(timeline(s).some((item) => item.kind === 'user')).toBe(false)
    expect(timeline(s).map((item) => item.kind)).toEqual(['error'])
    // The code travels with it, so the screen can word it.
    expect(timeline(s)[0]).toMatchObject({ reason: 'sendFailed', code: 'revision_conflict' })
  })

  it('leaves an answer that arrived in between alone', async () => {
    const s = store()
    await s.init()
    vi.spyOn(transport, 'sendPrompt').mockImplementation(async () => {
      emit({ type: 'relay', channel: 'assistant', text: '앞선 답이 도착' })
      throw new Error('refused')
    })

    await expect(s.send(SESSION, '두 번째 질문')).rejects.toThrow()

    // The question, the answer that arrived in between, and the refusal (RLY-5-121).
    expect(timeline(s)).toHaveLength(3)
    expect(timeline(s).some((item) => item.text === '두 번째 질문')).toBe(true)
    expect(timeline(s).at(-1)?.kind).toBe('error')
  })
})

// ── relay-older-history ─────────────────────────────────────────────────────────────────────

/** One turn as the relay transport writes it. */
function line(turnId: string, channel: 'user' | 'assistant', text: string): string {
  return JSON.stringify({ type: 'relay', channel, text, streamId: `${turnId}:${channel}` })
}

describe('older turns', () => {
  let readOlderTranscript: ReturnType<typeof vi.fn>

  beforeEach(() => {
    readOlderTranscript = vi.fn()
    Object.assign(transport, { readOlderTranscript })
  })

  // The cap trims the middle; a page the person scrolled up for is not middle, and the transport's
  // history cursor has already moved past it, so a cut row could not be read again.
  it('keep a page just loaded into a full timeline when the next live token arrives', async () => {
    const s = store()
    transport.transcript = line('turn_z', 'assistant', 'newest restored')
    await s.restoreTimeline(SESSION)
    await s.init()
    for (let i = 0; i < MAX_ITEMS; i++) emit({ type: 'relay', channel: 'assistant', text: `live ${i}`, streamId: `s${i}` })
    expect(timeline(s)).toHaveLength(MAX_ITEMS)
    readOlderTranscript.mockResolvedValue({
      text: Array.from({ length: 40 }, (_, i) => line(`turn_${i}`, 'user', `old ${i}`)).join('\n'),
      more: true,
    })
    expect(await s.loadOlder(SESSION)).toBe(true)
    emit({ type: 'relay', channel: 'assistant', text: 'one more token', streamId: 'next' })
    emit({ type: 'relay', channel: 'assistant', text: 'and another', streamId: 'next2' })

    expect(timeline(s).filter((i) => i.text.startsWith('old '))).toHaveLength(40)
    expect(timeline(s).at(-1)?.text).toBe('and another')
  })

  async function restored() {
    const s = store()
    transport.transcript = [line('turn_a', 'assistant', '뒷부분'), line('turn_q2', 'user', '두 번째 질문')].join('\n')
    await s.restoreTimeline(SESSION)
    return s
  }

  it('go in front, and a turn cut by the page boundary is one bubble', async () => {
    const s = await restored()
    expect(s.olderOf(SESSION)).toBe(true)
    readOlderTranscript.mockResolvedValue({
      text: [line('turn_q1', 'user', '첫 질문'), line('turn_a', 'assistant', '앞부분 ')].join('\n'),
      more: true,
    })

    expect(await s.loadOlder(SESSION)).toBe(true)

    expect(timeline(s).map((i) => [i.kind, i.text])).toEqual([
      ['user', '첫 질문'],
      ['assistant', '앞부분 뒷부분'],
      ['user', '두 번째 질문'],
    ])
    expect(s.olderOf(SESSION)).toBe(true)
  })

  it('keeps live output that arrived while the page was in flight, after it and once', async () => {
    const s = await restored()
    await s.init()
    readOlderTranscript.mockImplementation(async () => {
      emit({ type: 'relay', channel: 'assistant', text: '실시간 답' })
      return { text: line('turn_q1', 'user', '첫 질문'), more: false }
    })

    await s.loadOlder(SESSION)

    expect(timeline(s).map((i) => i.text)).toEqual(['첫 질문', '뒷부분', '두 번째 질문', '실시간 답'])
  })

  it('stops asking once the start is reached', async () => {
    const s = await restored()
    readOlderTranscript.mockResolvedValue({ text: line('turn_q1', 'user', '첫 질문'), more: false })

    await s.loadOlder(SESSION)
    expect(s.olderOf(SESSION)).toBe(false)
    expect(await s.loadOlder(SESSION)).toBe(false)
    expect(readOlderTranscript).toHaveBeenCalledTimes(1)
  })

  it('leaves the timeline alone and can be tried again after a failure', async () => {
    const s = await restored()
    readOlderTranscript.mockRejectedValueOnce(new Error('offline'))

    expect(await s.loadOlder(SESSION)).toBe(false)
    expect(timeline(s)).toHaveLength(2)
    expect(s.olderOf(SESSION)).toBe(true)
  })

  // IST-37 — a reopened turn with tool calls.
  it('keeps the text pieces apart, with each call as a finished row between them', async () => {
    const s = store()
    transport.transcript = [
      line('turn_a', 'assistant', 'template first:'),
      JSON.stringify({ type: 'relay', channel: 'tool-call', toolUseId: 'tu_1', toolName: 'Edit', input: { file_path: '/a.vue' }, truncated: false }),
      JSON.stringify({ type: 'relay', channel: 'tool-result', toolUseId: 'tu_1', ok: true, text: '' }),
      line('turn_a', 'assistant', 'Now the script:'),
    ].join('\n')

    await s.restoreTimeline(SESSION)

    expect(timeline(s).map((i) => [i.kind, i.text, i.result, i.resultOk])).toEqual([
      ['assistant', 'template first:', undefined, undefined],
      ['tool', '/a.vue', '', true],
      ['assistant', 'Now the script:', undefined, undefined],
    ])
  })
})

// ── relay-session-live-attach (IST-58) ──────────────────────────────────────────────────────

const permission = () => ({ sessionId: SESSION, requestId: 'perm_1', params: { toolName: 'AskUserQuestion', input: {} } })

describe('live events reach a conversation started later', () => {
  it('subscribes once the target answers, even though boot ran before it could', async () => {
    target.change({ capabilities: null })
    const s = store()
    // Boot: the app has not answered yet, so the gate is closed.
    await s.init()
    expect(s.getSnapshot().list).toHaveLength(0)

    target.change({ capabilities: transport.caps })
    await vi.waitFor(() => expect(s.getSnapshot().initialized).toBe(true))

    const started = await s.start({ runnerId: 'rnr_1' })
    await s.send(started.id, '질문해 줘')
    transport.emit('session/permission', started.id, { ...permission(), sessionId: started.id })

    expect(s.permissionsOf(started.id)).toHaveLength(1)
  })

  it('re-attaches to a transport built after a reattach', async () => {
    const first = transport
    const s = store()
    await s.init()

    // The app restarted: a fresh transport whose scope nobody has subscribed to.
    const second = new FakeAgentTransport()
    target.change({ transport: second })
    const started = await s.start({ runnerId: 'rnr_1' })
    await s.send(started.id, '질문해 줘')
    second.emit('session/permission', started.id, { ...permission(), sessionId: started.id })

    expect(s.permissionsOf(started.id)).toHaveLength(1)
    // The old transport's handlers were let go.
    first.emit('session/permission', started.id, { ...permission(), sessionId: started.id, requestId: 'perm_old' })
    expect(s.permissionsOf(started.id)).toHaveLength(1)
    // And the first answer ends the wait.
    expect(s.getSnapshot().awaitingReply.has(started.id)).toBe(true)
    second.emit('session/update', started.id, { ...started, status: 'running' })
    expect(s.getSnapshot().awaitingReply.has(started.id)).toBe(false)
  })
})

// ── relay-tool-detail, the timeline half ────────────────────────────────────────────────────

const call = {
  type: 'relay',
  channel: 'tool-call',
  toolUseId: 'toolu_1',
  toolName: 'Bash',
  input: { command: 'git status --short', description: '변경 확인' },
}
const result = { type: 'relay', channel: 'tool-result', toolUseId: 'toolu_1', ok: true, text: ' M web/src/stores/agentSessionStore.ts' }

describe('the timeline a tool call and its result produce', () => {
  it('folds the result into the call, which is what makes the row expandable and groupable', async () => {
    const s = store()
    await s.init()

    emit(call)
    emit(result)

    expect(timeline(s)).toHaveLength(1)
    expect(timeline(s)[0]!.kind).toBe('tool')
    expect(timeline(s)[0]!.result).toBe(' M web/src/stores/agentSessionStore.ts')
    expect(timeline(s)[0]!.resultOk).toBe(true)
  })

  it('leaves a call with no result unfinished', async () => {
    const s = store()
    await s.init()

    emit(call)

    const [row] = timeline(s)
    expect(row!.input).toContain('git status --short')
    expect(row!.result).toBeUndefined()
  })

  it('keeps two calls of one turn as two rows', async () => {
    const s = store()
    await s.init()

    emit(call)
    emit({ ...call, toolUseId: 'toolu_2', input: { command: 'yarn test' } })
    emit({ ...result, toolUseId: 'toolu_2', text: 'ok' })

    expect(timeline(s)).toHaveLength(2)
    expect(timeline(s)[0]!.result).toBeUndefined()
    expect(timeline(s)[1]!.result).toBe('ok')
  })

  it('tells a listener when a call finishes live, with the call’s name — not for a replayed transcript', async () => {
    const s = store()
    const finished: unknown[] = []
    s.onToolFinished((e) => finished.push(e))
    transport.transcript = [JSON.stringify(call), JSON.stringify(result)].join('\n')
    await s.restoreTimeline('conv_old')
    await s.init()

    emit({ ...call, toolName: 'save_item', toolUseId: 'toolu_9', source: 'host' })
    emit({ ...result, toolUseId: 'toolu_9', text: '{"id":1}' })
    emit({ ...call, toolName: 'Bash', toolUseId: 'toolu_10' })
    emit({ ...result, toolUseId: 'toolu_10', text: 'ok' })

    expect(finished).toEqual([
      { sessionId: SESSION, name: 'save_item', source: 'host', ok: true, result: 'id: 1' },
      { sessionId: SESSION, name: 'Bash', ok: true, result: 'ok' },
    ])
  })

  it('tells a listener about a tool a sub-agent called, found inside the sub-agent’s row', async () => {
    const s = store()
    const finished: unknown[] = []
    s.onToolFinished((e) => finished.push(e))
    await s.init()

    emit({ ...call, toolName: 'Agent', toolUseId: 'A', input: { description: 'x', prompt: 'y' }, subagent: true })
    emit({ ...call, toolName: 'save_item', toolUseId: 'toolu_n', source: 'host', parentToolUseId: 'A' })
    emit({ ...result, toolUseId: 'toolu_n', text: '{"id":2}' })

    expect(finished).toEqual([{ sessionId: SESSION, name: 'save_item', source: 'host', ok: true, result: 'id: 2' }])
    expect(timeline(s)).toHaveLength(1)
    expect(timeline(s)[0]!.children![0]!.result).toBe('id: 2')
  })

  it('keeps a row’s key while it grows and when its result folds in', async () => {
    const s = store()
    await s.init()
    emit({ type: 'relay', channel: 'assistant', text: '하나', streamId: 't1:assistant' })
    const key = timeline(s)[0]!.key
    emit({ type: 'relay', channel: 'assistant', text: ' 둘', streamId: 't1:assistant' })
    emit(call)
    const callKey = timeline(s)[1]!.key
    emit(result)

    expect(timeline(s).map((i) => i.key)).toEqual([key, callKey])
    expect(new Set(timeline(s).map((i) => i.key)).size).toBe(2)
  })
})

// ── relay-dialog-windows, the session half (IST-57) ─────────────────────────────────────────

describe('conversation windows', () => {
  it('opens one window per session and brings an open one forward instead of adding another', () => {
    const s = store()

    s.open('s1')
    s.open('s2')
    expect(s.getSnapshot().openWindows.map((w) => w.id)).toEqual(['s1', 's2'])

    s.open('s1')
    expect(s.getSnapshot().openWindows).toHaveLength(2)
    expect(s.getSnapshot().front.id).toBe('s1')

    s.close('s1')
    expect(s.getSnapshot().openWindows.map((w) => w.id)).toEqual(['s2'])
  })

  it('hands a window to a new session in place, keeping the window key', () => {
    const s = store()
    s.open('s1')
    const win = s.getSnapshot().openWindows[0]!.win

    s.open('s3', { replace: 's1' })
    expect(s.getSnapshot().openWindows).toEqual([{ win, id: 's3' }])
  })
})

// ── a conversation the app no longer has ────────────────────────────────────────────────────
//
// `relay-lost-conversation.test.ts` covered the quick chat's answer — start a new conversation and
// resend once on `scope` (RLY-5-100). The quick chat is gone with `quick.*` (protocol v2). What is
// left is an ordinary conversation the app has lost: the page must say so and stop offering a
// composer, rather than show a permission sentence on every send.

describe('a conversation the app no longer has', () => {
  async function withSession() {
    transport.sessions = [session({ revivesOnPrompt: true })]
    const s = store()
    await s.init()
    return s
  }

  it('ends it when a prompt is refused with scope, and keeps it ended', async () => {
    const s = await withSession()
    transport.failNext = new RelayCommandRejectedError('scope', '이 대화에 대한 권한이 없습니다.', false)

    await expect(s.send(SESSION, '안녕')).rejects.toBeInstanceOf(RelayCommandRejectedError)

    expect(s.getSnapshot().lost.has(SESSION)).toBe(true)
    expect(s.getSnapshot().sessions.get(SESSION)).toMatchObject({ status: 'exited', revivesOnPrompt: false })
    // A late update from somewhere does not bring it back.
    transport.emit('session/update', SESSION, session({ status: 'idle', revivesOnPrompt: true }))
    expect(s.getSnapshot().sessions.get(SESSION)?.status).toBe('exited')
  })

  it('ends it when its history read answers 404', async () => {
    transport.sessions = [session({ status: 'exited' })]
    const s = store()
    await s.init()
    vi.spyOn(transport, 'readSessionTranscript').mockRejectedValue(new RelayError('REFUSED', 'not found', 404))

    await expect(s.restoreTimeline(SESSION)).rejects.toThrow()

    expect(s.getSnapshot().lost.has(SESSION)).toBe(true)
  })

  it('leaves it alone on any other refusal', async () => {
    // The negative control: a refusal that names another reason is about this prompt.
    const s = await withSession()
    transport.failNext = new RelayCommandRejectedError('preempted', '이전 질문이 아직 끝나지 않았습니다.', true)

    await expect(s.send(SESSION, '안녕')).rejects.toThrow('preempted')

    expect(s.getSnapshot().lost.has(SESSION)).toBe(false)
    expect(s.getSnapshot().sessions.get(SESSION)?.status).toBe('idle')
  })

  it('is a new conversation when started again under its id: nothing of the removed one is shown', async () => {
    const s = await withSession()
    transport.failNext = new RelayCommandRejectedError('scope', '이 대화에 대한 권한이 없습니다.', false)
    await expect(s.send(SESSION, '안녕')).rejects.toThrow()
    expect(s.getSnapshot().timelines.get(SESSION)?.some((i) => i.kind === 'error')).toBe(true)

    await s.start({ conversationId: SESSION, runnerId: 'claude' })

    expect(s.getSnapshot().lost.has(SESSION)).toBe(false)
    expect(s.getSnapshot().timelines.get(SESSION) ?? []).toEqual([])
    expect(s.getSnapshot().sessions.get(SESSION)?.status).toBe('idle')
  })
})

describe('isConversationGone', () => {
  it('is the store’s rule: scope, no_conversation, or a 404 read', () => {
    expect(isConversationGone(new RelayCommandRejectedError('scope', 'x', false))).toBe(true)
    expect(isConversationGone(Object.assign(new Error('x'), { rejectionCode: 'no_conversation' }))).toBe(true)
    expect(isConversationGone(new RelayError('REFUSED', 'not found', 404))).toBe(true)
    expect(isConversationGone(new RelayError('REFUSED', 'bad', 500))).toBe(false)
    expect(isConversationGone(new RelayCommandRejectedError('preempted', 'x', true))).toBe(false)
    expect(isConversationGone(new Error('offline'))).toBe(false)
  })
})

// ── permissions (RLY-4-7), carried over from the store's own rules ─────────────────────────

describe('an answered permission prompt', () => {
  it('stays up marked sent until the app decides, then goes', async () => {
    const s = store()
    await s.init()
    transport.emit('session/permission', SESSION, permission())
    const [req] = s.permissionsOf(SESSION)

    await s.respondPermission(req!, 'allow')
    expect(s.permissionSendState(SESSION, 'perm_1')).toBe('sent')
    expect(s.permissionsOf(SESSION)).toHaveLength(1)

    transport.emit('session/permission-resolved', SESSION, { sessionId: SESSION, requestId: 'perm_1' })
    expect(s.permissionsOf(SESSION)).toHaveLength(0)
    expect(s.permissionSendState(SESSION, 'perm_1')).toBe('')
  })

  it('stays answerable, marked pending, when the answer could not be delivered', async () => {
    const s = store()
    await s.init()
    transport.emit('session/permission', SESSION, permission())
    transport.failNext = new RelayError('DISCONNECTED', 'no answer')

    await s.respondPermission(s.permissionsOf(SESSION)[0]!, 'allow')

    expect(s.permissionSendState(SESSION, 'perm_1')).toBe('pending')
    expect(s.permissionsOf(SESSION)).toHaveLength(1)
  })
})

describe('snapshots', () => {
  it('replaces the snapshot on change', async () => {
    const s = store()
    const before = s.getSnapshot()
    let calls = 0
    s.subscribe(() => calls++)
    await s.init()
    expect(s.getSnapshot()).not.toBe(before)
    expect(calls).toBeGreaterThan(0)
  })

  it('keeps the send-state map when a decision arrives for a prompt this window never answered', async () => {
    // Every open conversation's view reads that map; a new one for nothing re-rendered them all.
    const s = store()
    await s.init()
    transport.emit('session/permission', SESSION, permission())
    const states = s.getSnapshot().permissionSendStates

    transport.emit('session/permission-resolved', SESSION, { sessionId: SESSION, requestId: 'perm_1' })

    expect(s.getSnapshot().permissionSendStates).toBe(states)
  })
})

// ── found in review ─────────────────────────────────────────────────────────────────────────

describe('a conversation removed while its transcript is read', () => {
  it('does not get its timeline back', async () => {
    const s = store()
    await s.init()
    let release!: (text: string) => void
    vi.spyOn(transport, 'readSessionTranscript').mockReturnValue(new Promise((r) => (release = r)))
    const restoring = s.restoreTimeline(SESSION)
    await s.remove(SESSION)
    release(line('turn_a', 'assistant', 'old answer'))
    await restoring
    expect(s.getSnapshot().timelines.has(SESSION)).toBe(false)
    expect(s.getSnapshot().olderState.has(SESSION)).toBe(false)
  })
})

describe('a timeline read that fails', () => {
  it('can be read again, unless the app said the conversation is gone', async () => {
    const s = store()
    const read = vi.spyOn(transport, 'readSessionTranscript').mockRejectedValueOnce(new RelayError('DISCONNECTED', 'restarting'))
    await expect(s.restoreTimeline(SESSION)).rejects.toThrow()

    read.mockResolvedValueOnce(line('turn_a', 'assistant', '돌아왔다'))
    await s.restoreTimeline(SESSION)

    expect(timeline(s).map((i) => i.text)).toEqual(['돌아왔다'])
    expect(s.getSnapshot().lost.has(SESSION)).toBe(false)
  })

  it('keeps a bubble sent while the transcript was being read', async () => {
    const s = store()
    await s.init()
    let release!: (text: string) => void
    vi.spyOn(transport, 'readSessionTranscript').mockReturnValue(new Promise((r) => (release = r)))
    const restoring = s.restoreTimeline(SESSION)

    await s.send(SESSION, '그 사이에 보낸 질문')
    release(line('turn_a', 'assistant', '예전 답'))
    await restoring

    expect(timeline(s).map((i) => i.text)).toEqual(['예전 답', '그 사이에 보낸 질문'])
  })
})

describe('a refused prompt on a full timeline', () => {
  it('still takes its bubble back, and the timeline stays at the cap with one marker', async () => {
    const s = store()
    await s.init()
    for (let i = 0; i < MAX_ITEMS + 5; i++) emit({ type: 'relay', channel: 'assistant', text: `${i}`, streamId: `s${i}` })
    expect(timeline(s)).toHaveLength(MAX_ITEMS)
    const marker = timeline(s).find((i) => i.kind === 'elided')!.key
    transport.failNext = new Error('refused')

    await expect(s.send(SESSION, '마지막 질문')).rejects.toThrow()

    expect(timeline(s).some((i) => i.kind === 'user')).toBe(false)
    expect(timeline(s).filter((i) => i.kind === 'elided').map((i) => i.key)).toEqual([marker])
    expect(timeline(s).length).toBeLessThanOrEqual(MAX_ITEMS)
  })
})
