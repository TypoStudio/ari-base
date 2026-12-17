// Ported from the source app's `relay-tool-rows.test.ts` (RLY-5-64) and the `normalizeEvent`
// half of `relay-tool-detail.test.ts` (RLY-5-66). Only the Pinia scaffolding is gone.

import { describe, expect, it } from 'vitest'

import { normalizeEvent } from './timeline'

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
