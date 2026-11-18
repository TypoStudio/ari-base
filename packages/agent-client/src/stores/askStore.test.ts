// The ask store over `runners.ask`: the runner it picks while the wire still needs one, what it
// tracks while a job runs, and `askJson` wired to the same runner for both attempts.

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
  it('asks the session default runner, else the first one', async () => {
    const s = new AskStore(new FakeTarget(transport))
    transport.askAnswer = '답'

    await expect(s.ask({ prompt: '질문' })).resolves.toBe('답')
    expect(transport.asks[0]).toEqual({ runnerId: 'rnr_first', prompt: '질문' })

    transport.sessionSettings = { idleTimeoutMin: 0, connectMcp: false, defaultRunnerId: 'rnr_second' }
    await s.ask({ prompt: '또' })
    expect(transport.asks[1]!.runnerId).toBe('rnr_second')
  })

  it('says runner_required when there is none', async () => {
    transport.runners = []
    const s = new AskStore(new FakeTarget(transport))
    await expect(s.ask({ prompt: '질문' })).rejects.toThrow('runner_required')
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

  it('runs askJson on one runner for both attempts', async () => {
    const s = new AskStore(new FakeTarget(transport))
    const answers = ['{"n":"x"}', '{"n":1}']
    transport.askRunner = async (args) => {
      transport.asks.push(args)
      return answers.shift()!
    }

    const result = await s.askJson<{ n: number }>({
      prompt: '숫자',
      schema: { type: 'object', additionalProperties: false, required: ['n'], properties: { n: { type: 'integer' } } },
    })

    expect(result).toEqual({ value: { n: 1 }, attempts: 2 })
    expect(transport.asks.map((a) => a.runnerId)).toEqual(['rnr_first', 'rnr_first'])
  })

  it('leaves transcript as a marked seam', async () => {
    await expect(new AskStore(new FakeTarget(transport)).transcript('conv_1')).rejects.toThrow()
  })
})
