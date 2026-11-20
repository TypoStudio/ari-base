// `transcript` and its fold (P4 plan §4.3, §8.2): paging backwards, a turn split by a page boundary
// joined, `truncated`, and what a turn carries — never a tool result's text.

import { readFileSync } from 'node:fs'

import { describe, expect, it, vi } from 'vitest'

import type { ConversationTurn, HistoryCursor } from '../relay/protocol'
import { reduceTranscript, transcript, type TurnPage } from './transcript'

const turn = (n: number, more: Partial<ConversationTurn> = {}): ConversationTurn => ({
  turnId: `turn_${n}`,
  role: n % 2 ? 'user' : 'assistant',
  startedAtMs: n * 10,
  endedAtMs: n * 10 + 5,
  text: `t${n}`,
  ...more,
})

const at = (seq: number): HistoryCursor => ({ generation: 1, seq })

/** `pages[0]` is the snapshot's; each page's `before` names the next one. */
function reader(pages: TurnPage[]) {
  return vi.fn(async (before?: HistoryCursor) => {
    if (!before) return pages[0]!
    const i = pages.findIndex((p) => p.before?.seq === before.seq)
    return pages[i + 1]!
  })
}

describe('reduceTranscript', () => {
  it('keeps text and the calls in order, with ok only where a result was recorded', () => {
    const [t] = reduceTranscript([
      turn(2, {
        text: '항목을 남겼습니다.',
        parts: [
          { kind: 'text', text: '항목을 ' },
          { kind: 'toolCall', toolUseId: 'tool_1', name: 'save_item', input: { title: '회의' }, ok: true },
          { kind: 'toolCall', toolUseId: 'tool_2', name: 'list_items', input: {}, inputTruncated: true },
          { kind: 'text', text: '남겼습니다.' },
        ],
      }),
    ])
    expect(t).toEqual({
      turnId: 'turn_2',
      role: 'assistant',
      startedAtMs: 20,
      endedAtMs: 25,
      text: '항목을 남겼습니다.',
      toolCalls: [
        { name: 'save_item', input: { title: '회의' }, ok: true },
        { name: 'list_items', input: {}, inputTruncated: true },
      ],
    })
  })

  it('leaves endedAtMs out of a running turn', () => {
    expect(reduceTranscript([turn(1, { endedAtMs: null })])[0]).not.toHaveProperty('endedAtMs')
  })

  it('joins the two halves of a turn a page boundary split', () => {
    const older = turn(4, { endedAtMs: null, text: '앞', parts: [{ kind: 'toolCall', toolUseId: 'a', name: 'x', input: 1, ok: true }] })
    const newer = turn(4, { startedAtMs: 99, text: '뒤', parts: [{ kind: 'toolCall', toolUseId: 'b', name: 'y', input: 2 }] })
    expect(reduceTranscript([turn(3), older, newer])).toEqual([
      expect.objectContaining({ turnId: 'turn_3' }),
      {
        turnId: 'turn_4',
        role: 'assistant',
        startedAtMs: 40,
        endedAtMs: 45,
        text: '앞뒤',
        toolCalls: [
          { name: 'x', input: 1, ok: true },
          { name: 'y', input: 2 },
        ],
      },
    ])
  })

  // The fixture `variants/conversation.snapshot.parts.json`: a host tool's call says so, and an
  // ended turn says how it ended; a running one says neither.
  it('carries a call’s source and a turn’s outcome from the snapshot', () => {
    const { inner } = JSON.parse(
      readFileSync(new URL('../../../../protocol/fixtures/variants/conversation.snapshot.parts.json', import.meta.url), 'utf8'),
    ) as { inner: { turns: ConversationTurn[] } }
    const [, ended, , running] = reduceTranscript(inner.turns)
    // The app's own tool in the fixture, whichever it is.
    const host = inner.turns.flatMap((t) => t.parts ?? []).find((p) => p.kind === 'toolCall' && p.source === 'host')
    const name = host?.kind === 'toolCall' ? host.name : ''

    expect(ended).toMatchObject({ outcome: 'completed', toolCalls: [{ name, ok: true, source: 'host' }] })
    expect(running).not.toHaveProperty('outcome')
    expect(running!.toolCalls).toEqual([
      { name, input: { title: '우유' }, source: 'host' },
      { name: 'Read', input: { file_path: 'README.md' } },
    ])
  })

  it('leaves out a source or an outcome the contract does not name, and takes the end’s outcome when a turn was split', () => {
    const odd = turn(2, {
      outcome: 'exploded' as never,
      parts: [{ kind: 'toolCall', toolUseId: 'a', name: 'x', input: 1, source: 'runner' as never }],
    })
    const [t] = reduceTranscript([odd])
    expect(t).not.toHaveProperty('outcome')
    expect(t!.toolCalls[0]).not.toHaveProperty('source')

    const older = turn(4, { endedAtMs: null, text: '앞' })
    const newer = turn(4, { text: '뒤', outcome: 'interrupted' })
    expect(reduceTranscript([older, newer])[0]).toMatchObject({ endedAtMs: 45, outcome: 'interrupted' })
  })
})

describe('transcript', () => {
  it('pages back to the start and answers every turn, oldest first', async () => {
    const read = reader([
      { turns: [turn(5), turn(6)], before: at(40) },
      { turns: [turn(3), turn(4)], before: at(20) },
      { turns: [turn(1), turn(2)], before: null },
    ])

    const result = await transcript(read)

    expect(result.truncated).toBe(false)
    expect(result.turns.map((t) => t.turnId)).toEqual(['turn_1', 'turn_2', 'turn_3', 'turn_4', 'turn_5', 'turn_6'])
    expect(read.mock.calls).toEqual([[], [at(40)], [at(20)]])
  })

  it('stops once it has more than maxTurns, keeps the newest, and says so', async () => {
    const read = reader([
      { turns: [turn(5), turn(6)], before: at(40) },
      { turns: [turn(3), turn(4)], before: at(20) },
      { turns: [turn(1), turn(2)], before: null },
    ])

    const result = await transcript(read, { maxTurns: 3 })

    expect(result).toMatchObject({ truncated: true })
    expect(result.turns.map((t) => t.turnId)).toEqual(['turn_4', 'turn_5', 'turn_6'])
    // Two pages were enough to know there is more than three.
    expect(read).toHaveBeenCalledTimes(2)
  })

  it('never answers half a turn: the oldest kept turn is whole', async () => {
    // turn_3 is split: its older half is on the page that is read only when more turns are needed.
    const read = reader([
      { turns: [turn(3, { text: '뒤' }), turn(4), turn(5)], before: at(40) },
      { turns: [turn(2), turn(3, { text: '앞' })], before: null },
    ])

    const result = await transcript(read, { maxTurns: 3 })

    expect(result.turns.map((t) => [t.turnId, t.text])).toEqual([
      ['turn_3', '앞뒤'],
      ['turn_4', 't4'],
      ['turn_5', 't5'],
    ])
    expect(result.truncated).toBe(true)
  })

  it('is truncated when the app’s retention cut the start, even with every page read', async () => {
    const result = await transcript(reader([{ turns: [turn(7)], before: null, cut: true }]))
    expect(result).toMatchObject({ truncated: true, turns: [expect.objectContaining({ turnId: 'turn_7' })] })
  })

  it('says truncated when a later page could not be read, and stops on a cursor that does not move back', async () => {
    const unpageable = await transcript(reader([{ turns: [turn(5)], before: at(40) }, { turns: [], before: null, cut: true }]))
    expect(unpageable.truncated).toBe(true)

    const stuck = vi.fn(async (before?: HistoryCursor): Promise<TurnPage> => (before ? { turns: [], before: at(40) } : { turns: [turn(5)], before: at(40) }))
    await expect(transcript(stuck)).resolves.toMatchObject({ truncated: true })
    expect(stuck).toHaveBeenCalledTimes(2)
  })

  it('takes a maxTurns that is not a positive whole number as the default or as 1', async () => {
    const pages = () => reader([{ turns: [turn(1), turn(2)], before: null }])
    expect((await transcript(pages(), { maxTurns: Number.NaN })).turns).toHaveLength(2)
    expect((await transcript(pages(), { maxTurns: 0 })).turns.map((t) => t.turnId)).toEqual(['turn_2'])
  })

  it('answers an empty conversation as no turns', async () => {
    await expect(transcript(reader([{ turns: [], before: null }]))).resolves.toEqual({ turns: [], truncated: false })
  })

  it('passes a read failure through', async () => {
    const read = vi.fn(async () => {
      throw Object.assign(new Error('not found'), { code: 'NOT_FOUND' })
    })
    await expect(transcript(read)).rejects.toThrow('not found')
  })
})
