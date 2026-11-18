import { describe, expect, test } from 'vitest'
import { diffStats, diffTexts, parseUnifiedDiff } from './diff'

describe('parseUnifiedDiff (DiffLines.vue logic)', () => {
  const raw = [
    'diff --git a/x.ts b/x.ts',
    'index 1..2 100644',
    '--- a/x.ts',
    '+++ b/x.ts',
    '@@ -10,3 +10,4 @@ function f() {',
    ' keep',
    '-old',
    '+new',
    '+added',
    ' tail',
    '\\ No newline at end of file',
    '@@ -40 +41 @@',
    '-x',
    '+y',
    '',
  ].join('\n')
  const lines = parseUnifiedDiff(raw)

  test('file headers are skipped; numbers come from each hunk header', () => {
    expect(lines.map((l) => [l.kind, l.text, l.oldNo ?? '', l.newNo ?? ''])).toEqual([
      ['hunk', '@@ -10,3 +10,4 @@ function f() {', '', ''],
      ['ctx', 'keep', 10, 10],
      ['del', 'old', 11, ''],
      ['add', 'new', '', 11],
      ['add', 'added', '', 12],
      ['ctx', 'tail', 12, 13],
      ['meta', '\\ No newline at end of file', '', ''],
      ['hunk', '@@ -40 +41 @@', '', ''],
      ['del', 'x', 40, ''],
      ['add', 'y', '', 41],
    ])
  })
  test('trailing blank context is dropped; stats count lines', () => {
    expect(lines.at(-1)!.kind).toBe('add')
    expect(diffStats(lines)).toEqual({ additions: 3, deletions: 2 })
  })
})

describe('parseUnifiedDiff — content that looks like headers', () => {
  test('a removed `-- comment` and an added `++ x` inside a hunk are content, not file headers', () => {
    const lines = parseUnifiedDiff(['--- a/q.sql', '+++ b/q.sql', '@@ -1,2 +1,2 @@', '--- old comment', '+++ injected', ' select 1;', ''].join('\n'))
    expect(lines.map((l) => [l.kind, l.text, l.oldNo ?? '', l.newNo ?? ''])).toEqual([
      ['hunk', '@@ -1,2 +1,2 @@', '', ''],
      ['del', '-- old comment', 1, ''],
      ['add', '++ injected', '', 1],
      ['ctx', 'select 1;', 2, 2],
    ])
  })
  test('a second file in the same diff starts over with its own headers', () => {
    const lines = parseUnifiedDiff(['@@ -1 +1 @@', '-a', '+b', 'diff --git a/y b/y', '--- a/y', '+++ b/y', '@@ -5 +5 @@', '-c', '+d'].join('\n'))
    expect(lines.filter((l) => l.kind === 'hunk')).toHaveLength(2)
    expect(lines.find((l) => l.text === 'c')).toMatchObject({ kind: 'del', oldNo: 5 })
  })
})

describe('diffTexts', () => {
  test('a local change keeps context around it and numbers both sides', () => {
    const a = ['1', '2', '3', '4', '5', '6', '7', '8', '9'].join('\n')
    const b = ['1', '2', '3', '4', 'five', '6', '7', '8', '9'].join('\n')
    const lines = diffTexts(a, b, 2)
    expect(lines[0]).toEqual({ kind: 'hunk', text: '@@ -3,5 +3,5 @@' })
    expect(lines.slice(1).map((l) => `${l.kind}:${l.text}:${l.oldNo ?? ''}:${l.newNo ?? ''}`)).toEqual([
      'ctx:3:3:3',
      'ctx:4:4:4',
      'del:5:5:',
      'add:five::5',
      'ctx:6:6:6',
      'ctx:7:7:7',
    ])
  })
  test('a new file is all additions; identical texts have no lines', () => {
    expect(diffTexts('', 'a\nb').filter((l) => l.kind === 'add').map((l) => l.newNo)).toEqual([1, 2])
    expect(diffTexts('same', 'same')).toEqual([])
  })
  test('two distant changes make two hunks', () => {
    const a = Array.from({ length: 20 }, (_, i) => `l${i}`)
    const b = [...a]
    b[2] = 'X'
    b[17] = 'Y'
    expect(diffTexts(a.join('\n'), b.join('\n'), 1).filter((l) => l.kind === 'hunk')).toHaveLength(2)
  })
})

test('a long one-hunk change does not throw (a Write of a 200 000-line file)', () => {
  const content = Array.from({ length: 200_000 }, (_, i) => `x${i}`).join('\n')
  expect(() => diffTexts('', content)).not.toThrow()
})

test('a change of line endings only is a visible change', () => {
  expect(diffTexts('a\r\nb\r\n', 'a\nb\n')).toEqual([{ kind: 'meta', text: 'Line endings changed' }])
  expect(diffTexts('a\nb\n', 'a\nb\n')).toEqual([])
})
