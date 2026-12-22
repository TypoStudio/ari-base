// The mapping from store state to view models (P5). Built on the real session store over the fake
// transport, so the states mapped are states the store really produces.
import { describe, expect, it } from 'vitest'
import { SessionStore, NotifyStore, normalizeEvent } from '@ari/agent-client'
import { FakeAgentTransport } from '@ari/agent-client/testing'
import { translator } from '../i18n/I18n'
import { en, ko } from '../i18n/messages'
import { TestTarget } from './testTarget'
import { rejectionText, toAccountView, toConversationView, toPermissionView, toRoleDefaults, toSessionSummaries, toTimelineItems, toToastViews } from './viewModels'

const t = translator('ko')

describe('timeline rows', () => {
  it('maps every item kind, keeping keys', () => {
    const items = [
      { kind: 'user' as const, key: 'a', text: '질문', attachments: [{ name: 'x.png' }] },
      { kind: 'tool' as const, key: 'b', text: 'ls', toolName: 'Bash', input: 'command: ls', result: 'ok', resultOk: true },
      { kind: 'result' as const, key: 'c', text: '', outcome: 'interrupted' as const },
      { kind: 'error' as const, key: 'd', text: 'moved', reason: 'rejected' as const, code: 'revision_conflict' },
      { kind: 'unverified' as const, key: 'e', text: '', resumable: true },
      { kind: 'elided' as const, key: 'f', text: '' },
      { kind: 'raw' as const, key: 'g', text: 'native_confirm_required: …' },
      { kind: 'assistant' as const, key: 'h', text: '답' },
      { kind: 'thinking' as const, key: 'i', text: '생각' },
      { kind: 'toolResult' as const, key: 'j', text: '앞 페이지의 결과', ok: true },
    ]
    expect(toTimelineItems(items, t)).toEqual([
      { kind: 'user', key: 'a', text: '질문', attachments: [{ name: 'x.png' }] },
      { kind: 'tool', key: 'b', name: 'Bash', input: 'command: ls', result: 'ok', resultOk: true },
      { kind: 'turnEnd', key: 'c', outcome: 'interrupted' },
      { kind: 'error', key: 'd', text: ko['reject.revision_conflict'] },
      { kind: 'unverified', key: 'e', resumable: true },
      { kind: 'elided', key: 'f' },
      { kind: 'notice', key: 'g', text: 'native_confirm_required: …' },
      { kind: 'assistant', key: 'h', text: '답' },
      { kind: 'thinking', key: 'i', text: '생각' },
      { kind: 'notice', key: 'j', text: '앞 페이지의 결과' },
    ])
  })

  it('maps a sub-agent with what it did, its children keyed apart from every other row', () => {
    const items = [
      {
        kind: 'tool' as const,
        key: 'a',
        text: '읽기',
        toolName: 'Agent',
        subagent: true,
        rawInput: { description: '읽기', prompt: 'p' },
        childrenDropped: 4,
        children: [
          { kind: 'tool' as const, key: 'r', text: 'a.txt', toolName: 'Read', parentToolUseId: 'A', rawInput: { file_path: 'a.txt' }, result: 'x', resultOk: true },
          { kind: 'assistant' as const, text: '보고', parentToolUseId: 'A' },
          { kind: 'tool' as const, text: '', toolName: 'Agent', subagent: true, key: 'in', children: [{ kind: 'assistant' as const, text: '안쪽' }] },
        ],
      },
    ]
    const [row] = toTimelineItems(items, t, true)
    expect(row).toMatchObject({ kind: 'tool', key: 'a', subagent: true, childrenDropped: 4 })
    const kids = (row as { children: { key: string; kind: string; children?: { key: string }[] }[] }).children
    expect(kids.map((c) => c.kind)).toEqual(['tool', 'assistant', 'tool'])
    // A row with no key of its own gets one that cannot meet a top-level row's.
    expect(kids[1]!.key).toBe('a/i1')
    expect(kids[2]!.children![0]!.key).toBe('in/i0')
    // Only the open turn's last text of the top level streams.
    expect(kids.some((c) => 'streaming' in c)).toBe(false)
    // A plain call carries none of the sub-agent's fields.
    expect(toTimelineItems([{ kind: 'tool', key: 'b', text: '', toolName: 'Bash' }], t)[0]).not.toHaveProperty('children')
  })

  it('marks the open turn’s last text row as streaming while the session runs, and nothing after a boundary', () => {
    const items = [
      { kind: 'assistant' as const, key: '1', text: 'a' },
      { kind: 'result' as const, key: '2', text: '' },
      { kind: 'assistant' as const, key: '3', text: 'b' },
    ]
    expect(toTimelineItems(items, t, true).map((i) => 'streaming' in i && i.streaming)).toEqual([false, false, true])
    expect(toTimelineItems(items.slice(0, 2), t, true).some((i) => 'streaming' in i)).toBe(false)
    expect(toTimelineItems(items, t, false).some((i) => 'streaming' in i)).toBe(false)
  })

  it('words a failed send with the refusal’s own sentence when it has a code', () => {
    const [row] = toTimelineItems([{ kind: 'error', key: 'x', text: 'detail', reason: 'sendFailed', code: 'paused' }], t)
    expect(row).toEqual({ kind: 'error', key: 'x', text: `보내지 못했습니다: ${ko['reject.paused']}` })
    const [plain] = toTimelineItems([{ kind: 'error', key: 'y', text: 'unknown-session', reason: 'sendFailed' }], t)
    expect(plain).toMatchObject({ text: '보내지 못했습니다: unknown-session' })
  })
})

// Revived from agent-client's `LocalRelayTransport.test.ts` (skipped by P3 until the dictionaries
// existed): each of these refusals has its own sentence, in both languages, rather than the generic one.
describe.each([['native_confirm_required'], ['native_denied'], ['secret_store_unavailable'], ['paused']])(
  'the refusal %s',
  (code) => {
    it('has its own message rather than one refusal for all', () => {
      expect(ko).toHaveProperty(`reject.${code}`)
      expect(en).toHaveProperty(`reject.${code}`)
      expect(rejectionText(t, code)).not.toContain(code)
      expect(rejectionText(translator('en'), code)).toBe(en[`reject.${code}` as keyof typeof en])
    })
  },
)

describe('rejectionText', () => {
  it('falls back to the generic sentence with the code for one it does not know', () => {
    expect(rejectionText(translator('en'), 'brand_new', 'why')).toBe('The app refused (brand_new): why')
  })
})

describe('permission prompts', () => {
  it('maps a relay prompt the way the box reads it', () => {
    const view = toPermissionView(
      {
        sessionId: 's',
        requestId: 'perm_1',
        params: {
          toolName: 'Bash',
          options: [
            { optionId: 'o1', name: 'Allow once' },
            { optionId: 'o2', name: 'Deny', kind: 'reject_once' },
          ],
          toolCall: { title: 'Bash', content: [{ type: 'content', content: { type: 'text', text: 'rm -rf build' } }], locations: [{ path: '/w/build' }] },
          native: true,
          expiresAtMs: 5,
        },
      },
      'sent',
    )
    expect(view).toEqual({
      id: '"perm_1"',
      toolName: 'Bash',
      title: 'Bash',
      text: 'rm -rf build',
      paths: ['/w/build'],
      options: [
        { id: 'o1', label: 'Allow once' },
        { id: 'o2', label: 'Deny', kind: 'reject_once' },
      ],
      native: true,
      expiresAtMs: 5,
      sendState: 'sent',
    })
  })

  it('turns an ACP diff block into a change', () => {
    const view = toPermissionView({
      sessionId: 's',
      requestId: 7,
      params: { toolCall: { content: [{ type: 'diff', path: 'a.ts', oldText: 'a', newText: 'b' }] } },
    })
    expect(view.id).toBe('7')
    // Keyed like the store, so a numeric id and the same digits as a string are two prompts.
    expect(toPermissionView({ sessionId: 's', requestId: '7', params: {} }).id).not.toBe(view.id)
    expect(view.change).toEqual({ kind: 'diff', path: 'a.ts', oldText: 'a', newText: 'b' })
  })

  // The blocks the relay transport makes of a request's `change` (permissionRequestOf).
  it('carries a whole-file write, a cut text, and a change left out', () => {
    const of = (block: Record<string, unknown>) =>
      toPermissionView({ sessionId: 's', requestId: 'p', params: { toolCall: { title: 'Write', content: [{ type: 'content', content: { type: 'text', text: 'b.ts' } }, block] } } })
    expect(of({ type: 'diff', path: 'b.ts', newText: 'x', wholeFile: true, truncated: true }).change).toEqual({ kind: 'diff', path: 'b.ts', newText: 'x', wholeFile: true, truncated: true })
    const binary = of({ type: 'diff', path: 'c.bin', omitted: 'binary' })
    expect(binary.change).toBeUndefined()
    expect(binary.changeOmitted).toBe('binary')
    expect(binary.text).toBe('b.ts')
    // A patch (S-48) is already a diff.
    expect(of({ type: 'diff', path: 'a.ts', unified: '@@ -1 +1 @@\n-a\n+b\n', truncated: true }).change).toEqual({
      kind: 'unified',
      path: 'a.ts',
      diff: '@@ -1 +1 @@\n-a\n+b\n',
      truncated: true,
    })
  })
})

describe('a tool row from the store', () => {
  it('passes the call’s arguments on as they came, so an Edit is drawn as its change', () => {
    const input = { file_path: '/w/a.ts', old_string: 'a', new_string: 'b' }
    const items = normalizeEvent({ type: 'relay', channel: 'tool-call', toolName: 'Edit', toolUseId: 'u1', input })
    expect(toTimelineItems(items, translator('ko'))[0]).toMatchObject({ kind: 'tool', name: 'Edit', input })
    // Trimmed by the app: only its readable lines, as before.
    const trimmed = normalizeEvent({ type: 'relay', channel: 'tool-call', toolName: 'Edit', toolUseId: 'u2', input, truncated: true })
    expect(typeof (toTimelineItems(trimmed, translator('ko'))[0] as { input?: unknown }).input).toBe('string')
  })
})

describe('sessions and conversations from the store', () => {
  async function loaded() {
    const transport = new FakeAgentTransport()
    transport.runners = [{ kind: 'cli', id: 'rnr_c', type: 'claude', name: 'Claude Code', binary: '', argsTemplate: [], stdinMode: 'stdin', models: ['opus'], cwdRequired: false }]
    transport.sessions = [
      { id: 'c1', runnerId: 'rnr_c', model: 'opus', status: 'running', createdAt: 2, lastActivityAt: 2, context: { kind: 'doc', id: '3', title: '문서' } },
      { id: 'c0', runnerId: 'rnr_c', model: '', status: 'exited', createdAt: 1, lastActivityAt: 1, nativeSessionId: 'n' },
    ]
    const store = new SessionStore(new TestTarget(transport))
    await store.init()
    transport.emit('session/permission', 'c1', { sessionId: 'c1', requestId: 'p1', params: { options: [] } })
    return { store, transport }
  }

  it('lists rows newest first, with the runner’s name and the prompts waiting', async () => {
    const { store } = await loaded()
    expect(toSessionSummaries(store.getSnapshot())).toEqual([
      { id: 'c1', context: { kind: 'doc', id: '3', title: '문서' }, status: 'running', createdAt: 2, lastActivityAt: 2, pendingPermissions: 1, runnerName: 'Claude Code', model: 'opus' },
      { id: 'c0', status: 'exited', createdAt: 1, lastActivityAt: 1, pendingPermissions: 0, runnerName: 'Claude Code', resumable: true },
    ])
  })

  it('gives null for a conversation the store does not know, and says when the app lost one', async () => {
    const { store, transport } = await loaded()
    expect(toConversationView(store.getSnapshot(), 'nope', t)).toBeNull()

    transport.failNext = Object.assign(new Error('gone'), { rejectionCode: 'no_conversation' })
    await store.send('c0', 'hi').catch(() => {})
    const view = toConversationView(store.getSnapshot(), 'c0', t)!
    expect(view.session.status).toBe('exited')
    expect(view.items.at(-1)).toEqual({ kind: 'notice', key: 'lost', text: ko['chat.lost'] })
  })

  it('carries the turn state the chat window shows', async () => {
    const { store, transport } = await loaded()
    await store.send('c1', 'go')
    transport.emit('session/event', 'c1', { sessionId: 'c1', event: { type: 'relay', channel: 'assistant', text: '하는 중', streamId: 't:assistant' } })
    const view = toConversationView(store.getSnapshot(), 'c1', t)!
    expect(view.session).toMatchObject({ id: 'c1', status: 'running', awaitingReply: false, runnerId: 'rnr_c', olderHistory: false })
    expect(view.items.map((i) => i.kind)).toEqual(['user', 'assistant'])
    expect(view.items[1]).toMatchObject({ streaming: true })
    expect(view.permissions.map((p) => p.id)).toEqual(['"p1"'])
  })
})

describe('toasts', () => {
  it('turns the action into a flag', () => {
    const n = new NotifyStore({ hasFocus: () => true, systemNotify: () => {} })
    n.agentAsks({ source: 'session', title: '승인 필요', visible: false, action: () => {} })
    expect(toToastViews(n.getSnapshot())).toEqual([{ id: 't1', source: 'session', title: '승인 필요', asks: true, hasAction: true }])
  })
})

it('normalizeEvent is the one the adapter reads (sanity)', () => {
  expect(normalizeEvent({ type: 'relay', channel: 'assistant', text: 'x' })[0]!.kind).toBe('assistant')
})

describe('accounts', () => {
  it('maps a masked runner with every P4 account field', () => {
    expect(
      toAccountView({
        kind: 'cli', id: 'rnr_a', type: 'claude', name: '업무용', binary: '', argsTemplate: [], stdinMode: 'stdin', models: ['opus'], cwdRequired: true,
        hasApiKey: false, envCount: 2, protocol: 'stream-json', billing: 'subscription', managed: true, signedIn: true, limited: false, tools: 'always', oneshot: 'restricted', ask: true,
      }),
    ).toEqual({
      id: 'rnr_a', provider: 'claude', kind: 'cli', label: '업무용', models: ['opus'], hasCredential: false, envCount: 2, protocol: 'stream-json',
      billing: 'subscription', managed: true, signedIn: true, limited: false, tools: 'always', oneshot: 'restricted', ask: true,
    })
  })

  it('leaves out what a P3 app does not send', () => {
    expect(toAccountView({ kind: 'http', id: 'rnr_b', type: 'ollama', name: 'O', baseUrl: '', models: [] })).toEqual({ id: 'rnr_b', provider: 'ollama', kind: 'http', label: 'O', models: [] })
  })

  it('maps role defaults to account ids', () => {
    expect(toRoleDefaults({ chat: { runnerId: 'rnr_a', model: 'opus' }, work: { runnerId: 'rnr_b' } })).toEqual({ chat: { accountId: 'rnr_a', model: 'opus' }, work: { accountId: 'rnr_b' } })
    expect(toRoleDefaults(undefined)).toEqual({})
  })
})
