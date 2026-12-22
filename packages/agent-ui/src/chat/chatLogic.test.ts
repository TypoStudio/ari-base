import { describe, expect, test } from 'vitest'
import type { Translate } from '../i18n/I18n'
import type { TimelineItem } from '../types'
import { suggestedMode } from './AgentChatWindow'
import { answerTime, buildBlocks, toolsSummary, type ChatBlock, compactTokens, contextLevel, effortLevelsFor, elapsed, formatToolInput, HTTP_PERMISSION_MODES, lastActivity, PERMISSION_MODES, permissionModesFor, subagentNow, subagentSubject, subagentToolCount, toolStatus, toolSubject } from './chatLogic'

const tool = (key: string, name: string, done = true, ok = true): TimelineItem => ({ kind: 'tool', key, name, input: {}, ...(done ? { result: 'r', resultOk: ok } : {}) })

describe('buildBlocks', () => {
  test('everything the agent does between two messages of the person is one turn, keyed by its first row', () => {
    const blocks = buildBlocks([
      { kind: 'user', key: 'u1', text: 'q' },
      { kind: 'thinking', key: 'th', text: '…' },
      tool('a', 'Read'),
      tool('b', 'Bash', false),
      { kind: 'assistant', key: 't', text: 'x' },
      tool('d', 'Read'),
      { kind: 'turnEnd', key: 'e', outcome: 'completed', durationMs: 10 },
      { kind: 'user', key: 'u2', text: 'q2' },
    ])
    expect(blocks.map((b) => `${b.type}:${b.key}`)).toEqual(['user:u1', 'agent:a:th', 'user:u2'])
    const turn = blocks[1] as Extract<ChatBlock, { type: 'agent' }>
    // A run of calls is one list, running ones included, keyed by its first call.
    expect(turn.parts.map((p) => (p.type === 'tools' ? `${p.key}=${p.calls.map((c) => c.key).join('')}` : p.type === 'item' ? p.item.key : p.key))).toEqual(['th', 'g:a=ab', 't', 'g:d=d'])
    expect(turn.end?.key).toBe('e')
  })
  test('a turn that ended with nothing said is a turn of its own, and a notice stands between turns', () => {
    const blocks = buildBlocks([{ kind: 'turnEnd', key: 'e1', outcome: 'interrupted' }, { kind: 'notice', key: 'n', text: 'x' }, { kind: 'assistant', key: 't', text: 'y' }])
    expect(blocks.map((b) => `${b.type}:${b.key}`)).toEqual(['agent:a:e1', 'line:n', 'agent:a:t'])
  })
  test('a run of calls in numbers', () => {
    expect(toolsSummary([tool('a', 'Read'), tool('b', 'Edit'), tool('c', 'Bash', true, false)] as never)).toEqual({ failed: 1, breakdown: [['edit', 1], ['run', 1], ['read', 1]] })
  })
})

const sub = (key: string, extra: Partial<Extract<TimelineItem, { kind: 'tool' }>> = {}): Extract<TimelineItem, { kind: 'tool' }> => ({
  kind: 'tool',
  key,
  name: 'Agent',
  subagent: true,
  input: { description: '파일 두 개 읽기', prompt: 'a.txt 와 b.txt 를 읽고\n알려 주세요.' },
  ...extra,
})

describe('a sub-agent in the blocks', () => {
  test('is a part of its own: it breaks a run of calls and is never folded into a list', () => {
    const [turn] = buildBlocks([tool('a', 'Read'), tool('b', 'Read'), sub('s'), tool('c', 'Bash'), sub('s2'), sub('s3')]) as Extract<ChatBlock, { type: 'agent' }>[]
    expect(turn!.parts.map((p) => (p.type === 'tools' ? `${p.key}=${p.calls.map((c) => c.key).join('')}` : p.type === 'subagent' ? p.key : p.item.key))).toEqual(['g:a=ab', 's:s', 'g:c=c', 's:s2', 's:s3'])
  })
  test('the subject is its description, else the first line of its task', () => {
    expect(subagentSubject(sub('s'))).toBe('파일 두 개 읽기')
    expect(subagentSubject(sub('s', { input: { prompt: '\n  a.txt 읽기\n그리고' } }))).toBe('a.txt 읽기')
    expect(subagentSubject(sub('s', { input: undefined }))).toBe('')
  })
  test('counts the calls it made, those of a sub-agent it started included, not the sub-agents themselves', () => {
    const inner = sub('in', { children: [tool('x', 'Read'), tool('y', 'Read')] })
    expect(subagentToolCount(sub('s', { children: [tool('a', 'Read'), { kind: 'assistant', key: 't', text: 'hi' }, inner] }))).toBe(3)
    expect(subagentToolCount(sub('s'))).toBe(0)
  })
  test('what it is doing now: its newest call, else the last line of its newest text', () => {
    const call: TimelineItem = { kind: 'tool', key: 'r', name: 'Read', input: { file_path: 'b.txt' } }
    expect(subagentNow(sub('s', { children: [{ kind: 'assistant', key: 't', text: 'x' }, call] }), '하위')).toBe('Read · b.txt')
    expect(subagentNow(sub('s', { children: [call, { kind: 'assistant', key: 't', text: '첫 줄\n\n둘째 줄\n' }] }), '하위')).toBe('둘째 줄')
    expect(subagentNow(sub('s', { children: [call, sub('in')] }), '하위')).toBe('하위 · 파일 두 개 읽기')
    expect(subagentNow(sub('s'), '하위')).toBeNull()
  })
  test('is running until its own result arrives — the end of a turn after it changes nothing', () => {
    const rows: TimelineItem[] = [sub('s'), { kind: 'turnEnd', key: 'e', outcome: 'completed' }]
    expect(toolStatus(rows[0] as never)).toBe('running')
    expect(toolStatus(sub('s', { result: 'report', resultOk: true }))).toBe('complete')
    expect(toolStatus(sub('s', { result: 'boom', resultOk: false }))).toBe('error')
  })
  test('last activity looks into a running sub-agent for its call', () => {
    expect(lastActivity([sub('s', { children: [tool('a', 'Read', false)] })])).toEqual({ kind: 'tool', name: 'Read' })
    expect(lastActivity([sub('s', { children: [tool('a', 'Read')] })])).toEqual({ kind: 'tool', name: 'Agent' })
    expect(lastActivity([sub('s', { result: 'r' })])).toBeNull()
  })
})

describe('tool text', () => {
  test('the subject is the most telling argument, one line, clipped', () => {
    expect(toolSubject({ description: 'd', command: 'yarn  test\n--watch' })).toBe('yarn test --watch')
    expect(toolSubject({ file_path: 'a.ts', pattern: 'x' })).toBe('a.ts')
    expect(toolSubject({ query: 'q'.repeat(200) })).toHaveLength(121)
    expect(toolSubject(undefined)).toBe('')
  })
  test('arguments print as key: value lines, nested and multi-line values indented', () => {
    expect(formatToolInput({ command: 'ls', opts: { all: true }, body: 'a\nb' })).toBe('command: ls\nopts:\n  all: true\nbody: |\n  a\n  b')
    expect(formatToolInput('x'.repeat(30), 10)).toBe(`${'x'.repeat(10)}…`)
  })
})

describe('status helpers', () => {
  test('effort levels by protocol', () => {
    expect(effortLevelsFor('stream-json')).toContain('max')
    expect(effortLevelsFor('app-server')).not.toContain('max')
    expect(effortLevelsFor('acp')).toEqual([])
  })
  test('token and time formats, context level thresholds', () => {
    expect([950, 123_400, 1_250_000, 12_000_000].map(compactTokens)).toEqual(['950', '123k', '1.3M', '12M'])
    expect([contextLevel(100, 200), contextLevel(150, 200), contextLevel(190, 200), contextLevel(190)]).toEqual(['low', 'warn', 'high', 'low'])
    expect([elapsed(5_000), elapsed(65_000), elapsed(3_725_000)]).toEqual(['0:05', '1:05', '1:02:05'])
    const t = (key: string, vars?: Record<string, string | number>) => `${key}:${Object.values(vars ?? {}).join(',')}`
    expect([400, 9_960, 10_400, 59_600, 60_000, 3_599_000, 3_725_000].map((ms) => answerTime(ms, t as Translate))).toEqual([
      'chat.time.s:0.4',
      'chat.time.s:10',
      'chat.time.s:10',
      'chat.time.ms:1,0',
      'chat.time.ms:1,0',
      'chat.time.ms:59,59',
      'chat.time.hm:1,2',
    ])
  })
  test('last activity: the newest unfinished tool, else thinking', () => {
    expect(lastActivity([tool('a', 'Bash', false)])).toEqual({ kind: 'tool', name: 'Bash' })
    expect(lastActivity([{ kind: 'thinking', key: 't', text: '' }])).toEqual({ kind: 'thinking' })
    expect(lastActivity([tool('a', 'Bash')])).toBeNull()
  })
  test('suggested mode after denials', () => {
    expect(suggestedMode(['Edit', 'Write'], '')).toBe('acceptEdits')
    expect(suggestedMode(['Bash'], '')).toBe('auto')
    expect(suggestedMode(['Bash'], 'auto')).toBe('bypassPermissions')
  })
})

describe('permissionModesFor', () => {
  test('an HTTP runner gets the four modes the tool gate tells apart; any other runner every launch mode', () => {
    expect(permissionModesFor('http')).toEqual(['', 'plan', 'acceptEdits', 'bypassPermissions'])
    expect(permissionModesFor('http')).toBe(HTTP_PERMISSION_MODES)
    expect(permissionModesFor('cli')).toBe(PERMISSION_MODES)
    expect(permissionModesFor(undefined)).toBe(PERMISSION_MODES)
  })
})
