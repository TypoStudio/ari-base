// The ask store over `runners.ask`: what goes on the wire (no runner of its own choosing), what it
// tracks while a job runs, and `askJson` on top.

import { beforeEach, describe, expect, it } from 'vitest'

import { capabilitiesWith, FakeAgentTransport } from '../transport/fakeTransport'
import type { Runner } from '../transport/AgentTransport'
import { AskStore } from './askStore'
import { FakeTarget } from './fakeTarget'

const runner = (id: string): Runner => ({ kind: 'http', id, type: 'ollama', name: id, baseUrl: '', models: [] })

let transport: FakeAgentTransport

beforeEach(() => {
  transport = new FakeAgentTransport()
  transport.runners = [runner('rnr_first'), runner('rnr_second')]
})

describe('the ask store', () => {
  it('leaves the runner to the app when none is named, and answers the whole answer', async () => {
    const s = new AskStore(new FakeTarget(transport))
    transport.sessionSettings = { idleTimeoutMin: 0, connectMcp: false, defaultRunnerId: 'rnr_second' }
    transport.askAnswer = { text: '답', truncated: true, usage: { inputTokens: 10, outputTokens: 2 } }

    await expect(s.ask({ prompt: '질문' })).resolves.toEqual({ text: '답', truncated: true, usage: { inputTokens: 10, outputTokens: 2 } })
    // No runnerId: not the session default, not the first listed — the app resolves the role.
    expect(transport.asks[0]).toEqual({ prompt: '질문' })

    await s.ask({ prompt: '또', runnerId: 'rnr_first', model: 'm', effort: 'low', attachmentIds: [] })
    expect(transport.asks[1]).toEqual({ prompt: '또', runnerId: 'rnr_first', model: 'm', effort: 'low' })
  })

  it('passes the app’s runner_required through', async () => {
    transport.runners = []
    transport.askAnswer = Object.assign(new Error('runner_required'), { rejectionCode: 'runner_required' })
    const s = new AskStore(new FakeTarget(transport))
    await expect(s.ask({ prompt: '질문' })).rejects.toThrow('runner_required')
    expect(s.getSnapshot().error).toBe('runner_required')
  })

  it('refuses when the app cannot ask', async () => {
    const s = new AskStore(new FakeTarget(transport, capabilitiesWith({ runnerAsk: 'unsupported' })))
    await expect(s.ask({ prompt: '질문', runnerId: 'r' })).rejects.toThrow()
    expect(transport.asks).toEqual([])
  })

  it('counts jobs in flight and keeps the last failure until the next job', async () => {
    const s = new AskStore(new FakeTarget(transport))
    transport.askAnswer = new Error('model_error')
    const job = s.ask({ prompt: 'x' })
    expect(s.getSnapshot().pending).toBe(1)
    await expect(job).rejects.toThrow('model_error')
    expect(s.getSnapshot()).toEqual({ pending: 0, error: 'model_error' })

    transport.askAnswer = 'ok'
    const next = s.ask({ prompt: 'y' })
    expect(s.getSnapshot().error).toBeNull()
    await next
  })

  it('runs askJson with the same arguments for both attempts', async () => {
    const s = new AskStore(new FakeTarget(transport))
    const answers = ['{"n":"x"}', '{"n":1}']
    transport.ask = async (args) => {
      transport.asks.push(args)
      return { text: answers.shift()! }
    }

    const result = await s.askJson<{ n: number }>({
      prompt: '숫자',
      runnerId: 'rnr_first',
      schema: { type: 'object', additionalProperties: false, required: ['n'], properties: { n: { type: 'integer' } } },
    })

    expect(result).toEqual({ value: { n: 1 }, attempts: 2 })
    expect(transport.asks.map((a) => a.runnerId)).toEqual(['rnr_first', 'rnr_first'])
  })

  it('reads a transcript through the transport’s turn reads, without counting it as a job', async () => {
    transport.turnPages = [
      { turns: [{ turnId: 'turn_2', role: 'assistant', startedAtMs: 2, endedAtMs: 3, text: '답' }], before: { generation: 0, seq: 9 } },
      { turns: [{ turnId: 'turn_1', role: 'user', startedAtMs: 1, endedAtMs: 1, text: '질문' }], before: null },
    ]
    const s = new AskStore(new FakeTarget(transport))
    const seen: number[] = []
    s.subscribe(() => seen.push(s.getSnapshot().pending))

    const result = await s.transcript('conv_1', { maxTurns: 1 })

    expect(result).toEqual({ turns: [{ turnId: 'turn_2', role: 'assistant', startedAtMs: 2, endedAtMs: 3, text: '답', toolCalls: [] }], truncated: true })
    expect(transport.turnReads).toEqual([{ sessionId: 'conv_1' }, { sessionId: 'conv_1', before: { generation: 0, seq: 9 } }])
    expect(seen).toEqual([])
  })
})
