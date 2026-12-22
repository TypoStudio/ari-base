// Ported from the source app's `relay-tool-rows.test.ts` (RLY-5-64) and the `normalizeEvent`
// half of `relay-tool-detail.test.ts` (RLY-5-66). Only the Pinia scaffolding is gone.

import { describe, expect, it } from 'vitest'

import { fold, MAX_CHILD_ITEMS, normalizeEvent, trimMiddle, MAX_ITEMS, type SessionItem } from './timeline'

function relay(channel: string, text: string, streamId?: string) {
  return normalizeEvent({ type: 'relay', channel, text, streamId })
}

// What the runner is doing, as rows rather than a paragraph (RLY-5-64).
describe('a tool call on the relay', () => {
  it('becomes a tool row, not the agent speaking', () => {
    const [item] = relay('tool', 'Bash · git status --short', 'turn_1:tool:4')

    expect(item!.kind).toBe('tool')
    expect(item!.toolName).toBe('Bash')
    // The argument that tells one call from the next, kept as the row's hint.
    expect(item!.text).toBe('git status --short')
  })

  it('keeps a call with no argument readable', () => {
    const [item] = relay('tool', 'Read')

    expect(item!.kind).toBe('tool')
    expect(item!.toolName).toBe('Read')
    expect(item!.text).toBe('')
  })

  it('gives each call its own stream id, so two do not merge into one row', () => {
    const first = relay('tool', 'Bash · cd /srv', 'turn_1:tool:4')[0]
    const second = relay('tool', 'Bash · ls -l', 'turn_1:tool:5')[0]

    expect(first!.streamId).not.toBe(second!.streamId)
  })

  it('still merges the agent’s own text, which arrives token by token', () => {
    const first = relay('assistant', '현재 폴더는 ', 'turn_1:assistant')[0]
    const second = relay('assistant', '/srv 입니다.', 'turn_1:assistant')[0]

    expect(first!.kind).toBe('assistant')
    expect(first!.streamId).toBe(second!.streamId)
  })
})

const call = {
  type: 'relay',
  channel: 'tool-call',
  toolUseId: 'toolu_1',
  toolName: 'Bash',
  input: { command: 'git status --short', description: '변경 확인' },
}
const result = {
  type: 'relay',
  channel: 'tool-result',
  toolUseId: 'toolu_1',
  ok: true,
  text: ' M web/src/stores/agentSessionStore.ts',
}

// The tool row shows what was run and what came back (RLY-5-66).
describe('a tool call arriving over the relay', () => {
  it('carries the arguments the expanded row shows', () => {
    const [item] = normalizeEvent(call)

    expect(item!.kind).toBe('tool')
    expect(item!.toolName).toBe('Bash')
    expect(item!.toolUseId).toBe('toolu_1')
    expect(item!.text).toBe('git status --short')
    expect(item!.input).toContain('command: git status --short')
    expect(item!.input).toContain('변경 확인')
  })

  it('keeps the arguments as they came, so an Edit can be drawn as its change', () => {
    const input = { file_path: '/w/a.ts', old_string: 'a', new_string: 'b' }
    const [item] = normalizeEvent({ type: 'relay', channel: 'tool-call', toolName: 'Edit', toolUseId: 'u1', input })
    expect(item!.rawInput).toEqual(input)
    // A trimmed call is not the call: only its readable lines are kept.
    const [trimmed] = normalizeEvent({ type: 'relay', channel: 'tool-call', toolName: 'Edit', toolUseId: 'u2', input, truncated: true })
    expect(trimmed!.rawInput).toBeUndefined()
  })

  it('becomes a result row that knows which call it answers', () => {
    const [item] = normalizeEvent(result)

    expect(item!.kind).toBe('toolResult')
    expect(item!.toolUseId).toBe('toolu_1')
    expect(item!.ok).toBe(true)
    expect(item!.text).toBe(' M web/src/stores/agentSessionStore.ts')
  })

  it('says a clipped argument or output is a beginning', () => {
    const [clipped] = normalizeEvent({ ...call, truncated: true })
    expect(clipped!.input!.endsWith('…')).toBe(true)

    const [whole] = normalizeEvent(call)
    expect(whole!.input!.endsWith('…')).toBe(false)

    const [cutResult] = normalizeEvent({ ...result, truncated: true })
    expect(cutResult!.text.endsWith('…')).toBe(true)
  })

  it('shows structured arguments and results as lines rather than JSON', () => {
    const [ask] = normalizeEvent({
      ...call,
      toolName: 'AskUserQuestion',
      input: {
        questions: [{ question: '어떻게 할까요?', options: [{ label: '버리고 삭제', description: '되돌릴 수\n없습니다.' }] }],
      },
    })
    expect(ask!.input).toBe(
      [
        'questions:',
        '  - question: 어떻게 할까요?',
        '    options:',
        '      - label: 버리고 삭제',
        '        description:',
        '          되돌릴 수',
        '          없습니다.',
      ].join('\n'),
    )

    const [json] = normalizeEvent({ ...result, text: '{"ok":true,"items":["a","b"]}' })
    expect(json!.text).toBe(['ok: true', 'items:', '  - a', '  - b'].join('\n'))
  })

  it('marks a failed call as failed', () => {
    const [item] = normalizeEvent({ ...result, ok: false, text: 'No such file or directory' })

    expect(item!.ok).toBe(false)
  })
})

// New in the port: the events the transport publishes besides `relay` lines.
describe('the other events the transport publishes', () => {
  it('ends a turn with its outcome', () => {
    expect(normalizeEvent({ type: 'result', is_error: false, subtype: 'completed', turnId: 't1' })).toEqual([
      { kind: 'result', text: '', outcome: 'completed', turnId: 't1' },
    ])
    expect(normalizeEvent({ type: 'result', is_error: true, subtype: 'failed' })[0]!.outcome).toBe('failed')
    // How long the answer took, when the transport knew its start; nonsense is dropped.
    expect(normalizeEvent({ type: 'result', subtype: 'completed', turnId: 't1', durationMs: 4_200 })[0]!.durationMs).toBe(4_200)
    expect(normalizeEvent({ type: 'result', subtype: 'completed', durationMs: -1 })[0]).not.toHaveProperty('durationMs')
    expect(normalizeEvent({ type: 'result', subtype: 'completed', durationMs: '9' })[0]).not.toHaveProperty('durationMs')
  })

  it('keeps a refusal’s code for the screen to word', () => {
    expect(normalizeEvent({ type: 'relay', channel: 'rejected', code: 'revision_conflict', text: 'moved' })).toEqual([
      { kind: 'error', reason: 'rejected', code: 'revision_conflict', text: 'moved' },
    ])
  })

  it('says a turn the app cannot account for, and whether it can be resumed', () => {
    expect(normalizeEvent({ type: 'unverified', turnId: 't1', nativeSessionFound: true })).toEqual([
      { kind: 'unverified', text: '', resumable: true },
    ])
  })

  it('ignores the old desktop shell’s CLI frames, which nothing sends any more', () => {
    expect(normalizeEvent({ type: 'assistant', message: { content: [{ type: 'text', text: 'hi' }] } })).toEqual([])
  })
})

// A sub-agent is one row holding what it did. Its events interleave with the main agent's, several
// run at once, and a child can arrive in a later turn than its call — so rows are grouped by the
// parent id, never by adjacency.
describe('a sub-agent', () => {
  const launch = (id: string, extra: Record<string, unknown> = {}) => ({
    type: 'relay',
    channel: 'tool-call',
    toolUseId: id,
    toolName: 'Agent',
    input: { description: `task ${id}`, prompt: `Do ${id}.\nSecond line.`, subagent_type: 'general-purpose' },
    subagent: true,
    ...extra,
  })
  const child = (id: string, parent: string, name = 'Read') => ({
    type: 'relay',
    channel: 'tool-call',
    toolUseId: id,
    toolName: name,
    input: { file_path: `${id}.txt` },
    parentToolUseId: parent,
  })
  const said = (text: string, parent?: string, turn = 't1') => ({
    type: 'relay',
    channel: 'assistant',
    text,
    streamId: parent ? `${turn}:assistant:${parent}` : `${turn}:assistant`,
    ...(parent ? { parentToolUseId: parent } : {}),
  })
  const done = (id: string, text = 'ok', ok = true) => ({ type: 'relay', channel: 'tool-result', toolUseId: id, ok, text })
  const counter = () => {
    let n = 0
    return () => `k${++n}`
  }
  const run = (events: Record<string, unknown>[], base: SessionItem[] = []) =>
    fold(base, events.flatMap(normalizeEvent), counter())

  it('reads the call: its label, and the marks of the contract', () => {
    const [row] = normalizeEvent(launch('A'))
    expect(row).toMatchObject({ kind: 'tool', subagent: true, toolUseId: 'A', text: 'task A' })
    // No description: the first line of the task stands in.
    const [bare] = normalizeEvent({ ...launch('B'), input: { prompt: 'Find the bug.\nThen fix it.' } })
    expect(bare!.text).toBe('Find the bug.')
    const [kid] = normalizeEvent(child('R1', 'A'))
    expect(kid!.parentToolUseId).toBe('A')
    expect(normalizeEvent(said('hi', 'A'))[0]!.parentToolUseId).toBe('A')
    expect(normalizeEvent({ ...said('hm', 'A'), channel: 'thought' })[0]).toMatchObject({ kind: 'thinking', parentToolUseId: 'A' })
  })

  it('holds its calls and text while the main agent’s text goes on around it', () => {
    const rows = run([
      launch('A'),
      child('R1', 'A'),
      done('R1', 'alpha'),
      said('The agent is working'),
      said('Both files', 'A'),
      said(' were read', 'A'),
      said(' in the background.'),
      done('A', 'Both files were read'),
    ])

    // The main agent's text is one row: the sub-agent's events between its tokens did not split it.
    expect(rows.map((r) => [r.kind, r.text])).toEqual([
      ['tool', 'task A'],
      ['assistant', 'The agent is working in the background.'],
    ])
    const a = rows[0]!
    expect(a.result).toBe('Both files were read')
    expect(a.children!.map((c) => [c.kind, c.text, c.result])).toEqual([
      ['tool', 'R1.txt', 'alpha'],
      ['assistant', 'Both files were read', undefined],
    ])
  })

  it('keeps two sub-agents running at once apart', () => {
    const rows = run([launch('A'), launch('B'), child('a1', 'A'), child('b1', 'B'), said('from a', 'A'), said('from b', 'B'), child('a2', 'A')])

    expect(rows).toHaveLength(2)
    expect(rows[0]!.children!.map((c) => c.toolUseId ?? c.text)).toEqual(['a1', 'from a', 'a2'])
    expect(rows[1]!.children!.map((c) => c.toolUseId ?? c.text)).toEqual(['b1', 'from b'])
  })

  it('takes a child that arrives after the turn ended, and the launcher’s late result', () => {
    const rows = run([
      launch('A'),
      { type: 'result', subtype: 'completed', turnId: 't1' },
      said('A new turn.', undefined, 't2'),
      child('late', 'A'),
      said('late words', 'A', 't2'),
      done('late', 'x'),
      done('A', 'report'),
    ])

    expect(rows.map((r) => r.kind)).toEqual(['tool', 'result', 'assistant'])
    expect(rows[0]!.children!.map((c) => c.kind)).toEqual(['tool', 'assistant'])
    expect(rows[0]!.children![0]!.result).toBe('x')
    expect(rows[0]!.result).toBe('report')
  })

  it('finds the result of a nested call, and nests a sub-agent started by a sub-agent', () => {
    const rows = run([
      launch('A'),
      launch('B', { parentToolUseId: 'A' }),
      child('deep', 'B'),
      said('deep text', 'B'),
      done('deep', 'found it'),
      done('B', 'inner report'),
    ])

    expect(rows).toHaveLength(1)
    const b = rows[0]!.children![0]!
    expect(b).toMatchObject({ subagent: true, toolUseId: 'B', result: 'inner report' })
    expect(b.children!.map((c) => c.kind)).toEqual(['tool', 'assistant'])
    expect(b.children![0]!.result).toBe('found it')
  })

  it('leaves an orphan call as a row of its own and drops an orphan’s text', () => {
    const rows = run([child('R1', 'gone'), said('lost words', 'gone'), said('main')])

    expect(rows.map((r) => [r.kind, r.toolUseId ?? r.text])).toEqual([
      ['tool', 'R1'],
      ['assistant', 'main'],
    ])
  })

  it('copies only the rows on the way to a change', () => {
    const before = run([launch('A'), child('a1', 'A'), launch('B'), child('b1', 'B'), said('main')])
    const after = fold(before, normalizeEvent(child('a2', 'A')), counter())

    expect(after[0]).not.toBe(before[0])
    expect(after[0]!.children![0]).toBe(before[0]!.children![0])
    expect(after[1]).toBe(before[1])
    expect(after[2]).toBe(before[2])
    // Keys survive the merge, so a row is not remounted as it grows.
    expect(after[0]!.key).toBe(before[0]!.key)
  })

  it('keeps the newest steps at the cap, and counts the ones it dropped', () => {
    const events: Record<string, unknown>[] = [launch('A')]
    for (let i = 0; i < MAX_CHILD_ITEMS + 30; i++) events.push(child(`c${i}`, 'A'))
    const [a] = run(events)

    expect(a!.children).toHaveLength(MAX_CHILD_ITEMS)
    expect(a!.childrenDropped).toBe(30)
    expect(a!.children![0]!.toolUseId).toBe('c30')
    expect(a!.children!.at(-1)!.toolUseId).toBe(`c${MAX_CHILD_ITEMS + 29}`)
  })

  it('counts only top-level rows against the timeline’s cap, and keeps what a kept row holds', () => {
    const rows = run([launch('A'), ...Array.from({ length: 150 }, (_, i) => child(`c${i}`, 'A'))])
    const filler: SessionItem[] = Array.from({ length: MAX_ITEMS }, (_, i) => ({ kind: 'assistant', text: `m${i}`, key: `f${i}` }))
    const trimmed = trimMiddle([...filler, ...rows], counter())

    expect(trimmed).toHaveLength(MAX_ITEMS)
    expect(trimmed.at(-1)!.children).toHaveLength(150)
  })

  it('attaches a re-folded orphan to its call once the call is in the timeline', () => {
    // An older page read later brings the call that an earlier page’s child was waiting for.
    const orphans = run([child('R1', 'A')])
    const older = run([launch('A')])
    const joined = fold([], [...older, ...orphans], counter())

    expect(joined).toHaveLength(1)
    expect(joined[0]!.children!.map((c) => c.toolUseId)).toEqual(['R1'])
  })
})
