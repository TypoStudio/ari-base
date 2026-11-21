// `createStoreAgent`: the AgentSide the web app and the app's own screens use, over the real stores
// and the fake transport.
import { describe, expect, it, vi } from 'vitest'
import { AskStore, SessionStore } from '@ari/agent-client'
import { FakeAgentTransport } from '@ari/agent-client/testing'
import { TestTarget } from '../adapter/testTarget'
import { createStoreAgent, runnerStatuses } from './storeAgent'

function agentOver(transport = new FakeAgentTransport()) {
  transport.runners = [
    { kind: 'cli', id: 'rnr_claude', type: 'claude', name: 'Claude Code', binary: '', argsTemplate: [], stdinMode: 'stdin', models: ['opus'], cwdRequired: false },
    { kind: 'http', id: 'rnr_ollama', type: 'ollama', name: 'Ollama', baseUrl: '', models: ['qwen'] },
  ]
  const target = new TestTarget(transport)
  const sessions = new SessionStore(target)
  const agent = createStoreAgent({ target, sessions, ask: new AskStore(target), lang: 'ko' })
  return { agent, transport, sessions, target }
}

const settle = () => new Promise((r) => setTimeout(r, 0))

describe('createStoreAgent', () => {
  it('starts a conversation with context and instructions on the default runner, and sends the first prompt', async () => {
    const { agent, transport } = agentOver()
    const start = vi.spyOn(transport, 'startSession')

    const id = await agent.start({ context: { kind: 'doc', id: '7', title: '장보기' }, instructions: 'doc 7 을 read_doc 로 읽어라', prompt: '시작' })

    expect(start).toHaveBeenCalledWith({ runnerId: 'rnr_claude', context: { kind: 'doc', id: '7', title: '장보기' }, instructions: 'doc 7 을 read_doc 로 읽어라' })
    expect(transport.prompts).toEqual([{ sessionId: id, text: '시작' }])
    expect(agent.sessions.getSnapshot().map((s) => s.id)).toEqual([id])
  })

  it('starts under the id the caller keeps, and answers the conversation the app already has under it rather than a second one', async () => {
    const { agent, transport } = agentOver()
    const start = vi.spyOn(transport, 'startSession')
    const id = await agent.start({ conversationId: 'conv_kept', context: { kind: 'doc', id: '7', title: '장보기' } })
    expect(id).toBe('conv_kept')
    expect(start).toHaveBeenCalledWith({ conversationId: 'conv_kept', runnerId: 'rnr_claude', context: { kind: 'doc', id: '7', title: '장보기' } })

    // Another window started this one; the app refuses the id, and this window had not listed it.
    transport.sessions.push({ id: 'conv_elsewhere', runnerId: 'rnr_claude', model: '', status: 'running', createdAt: 2, lastActivityAt: 2 })
    start.mockRejectedValueOnce(Object.assign(new Error('scope'), { rejectionCode: 'scope' }))
    expect(await agent.start({ conversationId: 'conv_elsewhere' })).toBe('conv_elsewhere')
    expect(agent.sessions.getSnapshot().find((s) => s.id === 'conv_elsewhere')?.status).toBe('running')
    // A refusal for an id the app does not have either is the caller's to hear.
    start.mockRejectedValueOnce(Object.assign(new Error('scope'), { rejectionCode: 'scope' }))
    await expect(agent.start({ conversationId: 'conv_nowhere' })).rejects.toThrow('scope')
  })

  it('reads the list again when the window takes the keyboard: a conversation started in another window is known, with its state', async () => {
    const { agent, transport } = agentOver()
    await settle()
    expect(agent.sessions.getSnapshot()).toEqual([])
    transport.sessions.push({ id: 'conv_other_window', runnerId: 'rnr_claude', model: '', status: 'running', createdAt: 3, lastActivityAt: 3 })

    window.dispatchEvent(new Event('focus'))
    await settle()
    await settle()

    expect(agent.sessions.getSnapshot().find((s) => s.id === 'conv_other_window')?.status).toBe('running')
    agent.dispose()
  })

  it('hands out one store per id, null until the conversation is known, then filled', async () => {
    const { agent, transport } = agentOver()
    const store = agent.conversation('conv_1')
    expect(agent.conversation('conv_1')).toBe(store)
    expect(store.getSnapshot()).toBeNull()
    const read = vi.spyOn(transport, 'readSessionTranscript').mockResolvedValue(JSON.stringify({ type: 'relay', channel: 'assistant', text: '예전 답' }))
    store.subscribe(() => {})
    // Boot: the agent side refreshes the target and starts the session store on its own.
    await settle()

    transport.emit('session/update', 'conv_1', { id: 'conv_1', runnerId: 'rnr_claude', model: '', status: 'exited', createdAt: 1, lastActivityAt: 1 })
    await settle()
    await settle()

    // Opened after a reload: the transcript is read once, and the same snapshot object comes back until something changes.
    expect(read).toHaveBeenCalledTimes(1)
    expect(store.getSnapshot()?.items.map((i) => ('text' in i ? i.text : i.kind))).toEqual(['예전 답'])
    // An unrelated change leaves this conversation's view as it was.
    const view = store.getSnapshot()
    transport.emit('session/event', 'conv_other', { sessionId: 'conv_other', event: { type: 'relay', channel: 'assistant', text: 'x' } })
    expect(store.getSnapshot()).toBe(view)
  })

  it('answers a prompt by the id the box gives back', async () => {
    const { agent, transport, sessions } = agentOver()
    await sessions.init()
    transport.emit('session/permission', 'c', { sessionId: 'c', requestId: 'perm_9', params: {} })

    const shown = agent.conversation('c').getSnapshot()
    await agent.respond('c', '"perm_9"', 'allow', { q: 'a' })
    expect(shown).toBeNull() // 'c' was never listed; the answer is addressed by the id alone

    expect(transport.answered).toEqual([{ sessionId: 'c', requestId: 'perm_9', optionId: 'allow', answers: { q: 'a' } }])
    await expect(agent.respond('c', 'perm_x', 'allow')).rejects.toThrow('permission_not_found')
  })

  it('sends staged files with the prompt and shows them on the bubble', async () => {
    const { agent, transport, sessions } = agentOver()
    const stage = vi.spyOn(transport, 'stageDroppedFile').mockResolvedValue('att_1')
    const id = await agent.start({})

    const handle = await agent.stageFile(id, new File(['hi'], 'a.txt', { type: 'text/plain' }))
    await agent.send(id, '봐 줘', { ids: [handle], shown: [{ name: 'a.txt' }] })

    expect(stage).toHaveBeenCalledWith('a.txt', 'aGk=', expect.objectContaining({ mime: 'text/plain', conversationId: id }))
    expect(sessions.timelineOf(id)[0]).toMatchObject({ kind: 'user', attachments: [{ name: 'a.txt' }] })
  })

  it('switches mode in place for ACP and by resuming for the others', async () => {
    const { agent, transport, sessions } = agentOver()
    await sessions.init()
    const resume = vi.spyOn(transport, 'resumeSession')
    transport.emit('session/update', 'x', { id: 'x', runnerId: 'r', model: '', status: 'idle', createdAt: 1, lastActivityAt: 1, protocol: 'acp' })
    const id = await agent.start({})
    await agent.setMode('x', 'plan')
    await agent.setMode(id, 'plan').catch(() => {})
    expect(transport.modeChanges).toEqual([{ sessionId: 'x', modeId: 'plan' }])
    expect(resume).toHaveBeenCalledWith(id, 'plan')
  })

  it('calls onToolDone for the host’s tool by its own name — not a runner’s tool, not a prefixed name', async () => {
    const { agent, transport, sessions } = agentOver()
    await sessions.init()
    const done: unknown[] = []
    const off = agent.onToolDone('save_item', (e) => done.push(e))
    const emit = (event: Record<string, unknown>) => transport.emit('session/event', 'c', { sessionId: 'c', event })
    const call = (id: string, toolName: string, source?: 'host') => {
      emit({ type: 'relay', channel: 'tool-call', toolUseId: id, toolName, input: {}, ...(source ? { source } : {}) })
      emit({ type: 'relay', channel: 'tool-result', toolUseId: id, ok: true, text: '{"id":3}' })
    }

    call('t1', 'save_item', 'host')
    call('t2', 'save_item') // a runner's own tool that happens to share the name
    call('t3', 'mcp__ari__save_item') // the suffix rule is gone: names are the host's own
    call('t4', 'list_items', 'host')
    off()
    call('t5', 'save_item', 'host')

    expect(done).toEqual([{ sessionId: 'c', name: 'save_item', source: 'host', ok: true, result: 'id: 3' }])
  })

  it('probes runners: ready with the version, missing, then an error', async () => {
    const { agent, transport } = agentOver()
    await settle()
    transport.candidates = [{ kind: 'cli', type: 'claude', displayName: 'Claude Code', binaryPath: '/x', versionOutput: '2.1.325 (Claude Code)\nmore' }]

    const probing = agent.probeRunners()
    expect(agent.runners.getSnapshot().every((r) => r.state === 'probing')).toBe(true)
    await probing

    expect(agent.runners.getSnapshot()).toEqual([
      { id: 'rnr_claude', name: 'Claude Code', kind: 'cli', provider: 'claude', models: ['opus'], protocol: null, state: 'ready', version: '2.1.325 (Claude Code)' },
      { id: 'rnr_ollama', name: 'Ollama', kind: 'http', provider: 'ollama', models: ['qwen'], protocol: null, state: 'missing' },
    ])

    vi.spyOn(transport, 'probeRunners').mockRejectedValue(new Error('probe failed'))
    await expect(agent.probeRunners()).rejects.toThrow()
    expect(agent.runners.getSnapshot()[0]).toMatchObject({ state: 'error', detail: 'probe failed' })
  })

  it('asks with no runner of its own choosing, and answers the whole answer', async () => {
    const { agent, transport } = agentOver()
    transport.askAnswer = { text: '답', usage: { outputTokens: 3 } }
    await expect(agent.ask({ prompt: 'p' })).resolves.toEqual({ text: '답', usage: { outputTokens: 3 } })
    expect(transport.asks).toEqual([{ prompt: 'p' }])
  })

  it('reads a transcript over the transport’s turn reads', async () => {
    const { agent, transport } = agentOver()
    transport.turnPages = [{ turns: [{ turnId: 'turn_1', role: 'user', startedAtMs: 1, endedAtMs: 1, text: '질문' }], before: null }]
    await expect(agent.transcript('conv_1')).resolves.toEqual({
      turns: [{ turnId: 'turn_1', role: 'user', startedAtMs: 1, endedAtMs: 1, text: '질문', toolCalls: [] }],
      truncated: false,
    })
    expect(transport.turnReads).toEqual([{ sessionId: 'conv_1' }])
  })

  it('runs askJson to a value, and refuses openSettings without a command for it', async () => {
    const { agent, transport } = agentOver()
    transport.askAnswer = '{"summary":"s","tags":["a"]}'
    await expect(
      agent.askJson({ prompt: 'p', schema: { type: 'object', additionalProperties: false, properties: { summary: { type: 'string' }, tags: { type: 'array', items: { type: 'string' } } } } }),
    ).resolves.toEqual({ summary: 's', tags: ['a'] })
    await expect(agent.openSettings()).rejects.toThrow('settings_unavailable')
  })

  it('reports the target and reconnects through it', async () => {
    const { agent, target } = agentOver()
    expect(agent.target.getSnapshot()).toEqual({ status: 'direct', metrics: null, inApp: true })
    await agent.reconnect()
    expect(target.reattached).toBe(1)
  })
})

describe('found in review', () => {
  it('reads again, once the app is back, a conversation whose transcript could not be read', async () => {
    const { agent, transport, target } = agentOver()
    await settle()
    transport.emit('session/update', 'c', { id: 'c', runnerId: 'rnr_claude', model: '', status: 'exited', createdAt: 1, lastActivityAt: 1 })
    const read = vi.spyOn(transport, 'readSessionTranscript').mockRejectedValueOnce(Object.assign(new Error('restarting'), { code: 'DISCONNECTED' }))
    const store = agent.conversation('c')
    store.subscribe(() => {})
    await settle()
    expect(read).toHaveBeenCalledTimes(1)

    // The app goes away and comes back.
    read.mockResolvedValueOnce(JSON.stringify({ type: 'relay', channel: 'assistant', text: '돌아왔다' }))
    target.state = { ...target.state, status: 'disconnected' }
    target.change({})
    target.state = { ...target.state, status: 'direct' }
    target.change({})
    await settle()
    await settle()

    expect(read).toHaveBeenCalledTimes(2)
    expect(store.getSnapshot()?.items.map((i) => ('text' in i ? i.text : i.kind))).toEqual(['돌아왔다'])
  })

  it('picks up conversations started elsewhere when the app becomes reachable', async () => {
    const { agent, transport, target } = agentOver()
    await settle()
    transport.sessions = [{ id: 'elsewhere', runnerId: 'rnr_claude', model: '', status: 'idle', createdAt: 5, lastActivityAt: 5 }]
    target.state = { ...target.state, status: 'disconnected' }
    target.change({})
    target.state = { ...target.state, status: 'direct' }
    target.change({})
    await settle()

    expect(agent.sessions.getSnapshot().map((s) => s.id)).toContain('elsewhere')
  })

  it('answers the new conversation’s id even when its first prompt does not land', async () => {
    const { agent, transport, sessions } = agentOver()
    vi.spyOn(transport, 'sendPrompt').mockRejectedValueOnce(new Error('preempted'))

    const id = await agent.start({ prompt: '시작' })

    expect(sessions.timelineOf(id).at(-1)).toMatchObject({ kind: 'error', reason: 'sendFailed' })
  })
})

describe('helpers', () => {
  it('says every runner is probing while a probe runs', () => {
    expect(runnerStatuses([], [], { state: 'probing' })).toEqual([])
  })
})
