import { describe, expect, test } from 'vitest'
import type { Translate } from '../i18n/I18n'
import type { TimelineItem } from '../types'
import { suggestedMode } from './AgentChatWindow'
import { answerTime, buildRows, compactTokens, contextLevel, effortLevelsFor, elapsed, formatToolInput, HTTP_PERMISSION_MODES, lastActivity, PERMISSION_MODES, permissionModesFor, toolSubject } from './chatLogic'

const tool = (key: string, name: string, done = true, ok = true): TimelineItem => ({ kind: 'tool', key, name, input: {}, ...(done ? { result: 'r', resultOk: ok } : {}) })

describe('buildRows', () => {
  test('two or more finished calls in a row fold into one group keyed by the first call', () => {
    const rows = buildRows([tool('a', 'Read'), tool('b', 'Edit'), tool('c', 'Bash', true, false), { kind: 'assistant', key: 't', text: 'x' }, tool('d', 'Read')])
    expect(rows[0]).toMatchObject({ type: 'toolGroup', key: 'g:a', failed: 1, breakdown: [['edit', 1], ['run', 1], ['read', 1]] })
    expect(rows.slice(1).map((r) => (r.type === 'item' ? r.item.key : r.key))).toEqual(['t', 'd'])
  })
  test('a running call breaks the run and shows on its own', () => {
    const rows = buildRows([tool('a', 'Read'), tool('b', 'Bash', false), tool('c', 'Read')])
    expect(rows.map((r) => r.type)).toEqual(['item', 'item', 'item'])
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
