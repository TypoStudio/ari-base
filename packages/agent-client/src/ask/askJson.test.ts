// `askJson` as a pure unit (P4 plan §8.2's list): valid first time; invalid then valid = 2 asks;
// invalid twice = error with both; JSON inside prose is invalid; a transport error is not retried.

import { describe, expect, it, vi } from 'vitest'

import type { AskAnswer } from '../transport/AgentTransport'
import { AskJsonError, askJson, parseAnswer } from './askJson'

const schema = {
  type: 'object',
  additionalProperties: false,
  required: ['summary', 'tags'],
  properties: { summary: { type: 'string' }, tags: { type: 'array', items: { type: 'string' } } },
}

function asker(...answers: Array<string | AskAnswer | Error>) {
  return vi.fn(async (_prompt: string): Promise<AskAnswer> => {
    const next = answers.shift()
    if (next === undefined) throw new Error('asked once too often')
    if (next instanceof Error) throw next
    return typeof next === 'string' ? { text: next } : next
  })
}

describe('askJson', () => {
  it('answers a valid first answer, asking once with the schema in the prompt', async () => {
    const ask = asker('{"summary":"짧다","tags":["a"]}')

    await expect(askJson(ask, { prompt: '요약해', schema })).resolves.toEqual({
      value: { summary: '짧다', tags: ['a'] },
      attempts: 1,
    })
    expect(ask).toHaveBeenCalledTimes(1)
    expect(ask.mock.calls[0]![0]).toContain('요약해')
    expect(ask.mock.calls[0]![0]).toContain(JSON.stringify(schema))
  })

  it('reads one fenced block that is the whole answer', async () => {
    const ask = asker('```json\n{"summary":"s","tags":[]}\n```')
    await expect(askJson(ask, { prompt: 'p', schema })).resolves.toMatchObject({ attempts: 1 })
  })

  it('asks again once, quoting the rejected answer and the error', async () => {
    const ask = asker('{"summary":"s"}', '{"summary":"s","tags":[]}')

    await expect(askJson(ask, { prompt: '요약해', schema })).resolves.toMatchObject({ attempts: 2 })

    const retry = ask.mock.calls[1]![0]
    expect(retry).toContain('요약해')
    expect(retry).toContain('{"summary":"s"}')
    expect(retry).toContain('answer.tags is required')
  })

  it('adds up what both attempts spent, and leaves usage out when no attempt reported any', async () => {
    const ask = asker(
      { text: '{"summary":"s"}', usage: { inputTokens: 100, outputTokens: 10, costUsd: 0.5, contextTokens: 900 } },
      { text: '{"summary":"s","tags":[]}', usage: { inputTokens: 150, outputTokens: 20, cacheReadTokens: 7 } },
    )
    await expect(askJson(ask, { prompt: 'p', schema })).resolves.toEqual({
      value: { summary: 's', tags: [] },
      attempts: 2,
      usage: { inputTokens: 250, outputTokens: 30, costUsd: 0.5, cacheReadTokens: 7 },
    })

    const quiet = await askJson(asker('{"summary":"s","tags":[]}'), { prompt: 'p', schema })
    expect(quiet).not.toHaveProperty('usage')
  })

  it('rejects after two invalid answers, with both errors and the last answer', async () => {
    const ask = asker('not json', '{"summary":1,"tags":[]}')

    const error = await askJson(ask, { prompt: 'p', schema }).catch((e: unknown) => e)

    expect(error).toBeInstanceOf(AskJsonError)
    expect((error as AskJsonError).kind).toBe('invalid')
    expect((error as AskJsonError).errors).toEqual(['the answer is not JSON', 'answer.summary must be a string'])
    expect((error as AskJsonError).raw).toBe('{"summary":1,"tags":[]}')
    expect(ask).toHaveBeenCalledTimes(2)
  })

  it('reads a fenced block with CRLF, a spaced tag, or ``` inside a string value', () => {
    expect(parseAnswer('```json \r\n{"a":1}\r\n```')).toEqual({ ok: true, value: { a: 1 } })
    expect(parseAnswer('```json\n{"md":"use ```js``` here"}\n```')).toEqual({ ok: true, value: { md: 'use ```js``` here' } })
  })

  it('does not search for JSON inside prose', async () => {
    expect(parseAnswer('Here you go: {"summary":"s","tags":[]}').ok).toBe(false)
    expect(parseAnswer('```json\n{"a":1}\n```\n```json\n{"a":2}\n```').ok).toBe(false)
  })

  it('does not retry a transport error', async () => {
    const ask = asker(Object.assign(new Error('ask_busy'), { rejectionCode: 'ask_busy' }))

    await expect(askJson(ask, { prompt: 'p', schema })).rejects.toThrow('ask_busy')
    expect(ask).toHaveBeenCalledTimes(1)
  })

  it('sends nothing for a schema outside the subset', async () => {
    const ask = asker('{}')

    const error = await askJson(ask, { prompt: 'p', schema: { type: 'string', pattern: 'x' } }).catch((e: unknown) => e)

    expect((error as AskJsonError).kind).toBe('schema')
    expect(ask).not.toHaveBeenCalled()
  })

  it('cuts a long rejected answer at 4 KiB on a character boundary', async () => {
    const ask = asker('가'.repeat(3000), '{"summary":"s","tags":[]}')
    await askJson(ask, { prompt: 'p', schema })
    const quoted = /Answer: (.*)\n/.exec(ask.mock.calls[1]![0])![1]!
    expect(new TextEncoder().encode(quoted).length).toBeLessThanOrEqual(4096)
    expect(quoted).not.toContain('�')
  })
})
