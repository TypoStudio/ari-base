import { describe, expect, test } from 'vitest'
import type { TimelineItem } from '../types'
import { isDocumentPath, localDocuments, newestArtifacts } from './localDocuments'

const call = (key: string, name: string, input: unknown, over: Partial<Extract<TimelineItem, { kind: 'tool' }>> = {}): TimelineItem => ({ kind: 'tool', key, name, input, result: 'ok', resultOk: true, ...over })

describe('localDocuments', () => {
  test('a finished file-tool call that writes a Markdown or text file is a document, under the call that wrote it', () => {
    const found = localDocuments([
      call('r', 'Read', { file_path: 'docs/a.md' }),
      call('w1', 'Write', { file_path: '/w/docs/a.md', content: '# A' }),
      call('w2', 'write_file', { path: 'plain.txt', content: 'as typed' }),
      call('w3', 'Write', { file_path: 'src/a.ts', content: 'code' }),
      { kind: 'assistant', key: 't', text: 'x' },
    ])
    expect(found).toEqual([
      { id: '/w/docs/a.md', callKey: 'w1', title: 'a.md', path: '/w/docs/a.md', format: 'markdown', text: '# A', partial: undefined },
      { id: 'plain.txt', callKey: 'w2', title: 'plain.txt', path: 'plain.txt', format: 'text', text: 'as typed', partial: undefined },
    ])
  })

  test('sees a file a sub-agent wrote, however deep, under the call that wrote it', () => {
    const inner: TimelineItem = { kind: 'tool', key: 'in', name: 'Agent', subagent: true, children: [call('w2', 'Write', { file_path: 'deep.md', content: '# D' })] }
    const outer: TimelineItem = { kind: 'tool', key: 'out', name: 'Agent', subagent: true, children: [call('w1', 'Write', { file_path: 'a.md', content: '# A' }), inner] }
    expect(localDocuments([outer]).map((a) => [a.id, a.callKey])).toEqual([['a.md', 'w1'], ['deep.md', 'w2']])
  })

  test('a call still running, a failed one, and one whose arguments are not an object make nothing', () => {
    expect(localDocuments([call('a', 'Write', { file_path: 'a.md', content: 'x' }, { result: undefined, resultOk: undefined }), call('b', 'Write', { file_path: 'a.md', content: 'x' }, { resultOk: false }), call('c', 'Write', 'file_path: a.md')])).toEqual([])
  })

  test('a long argument the app cut makes a partial text', () => {
    expect(localDocuments([call('a', 'Write', { file_path: 'a.md', content: 'start' }, { inputTruncated: true })])[0]).toMatchObject({ text: 'start', partial: true })
  })

  test('an edit is followed on a text known whole — one replacement, every occurrence, or a list — and is a newer state of the same document', () => {
    const found = localDocuments([
      call('w', 'Write', { file_path: 'a.md', content: 'one two two' }),
      call('e1', 'Edit', { file_path: 'a.md', old_string: 'two', new_string: '2' }),
      call('e2', 'edit_file', { path: 'a.md', old_text: 'two', new_text: '$&', replace_all: true }),
      call('e3', 'MultiEdit', { file_path: 'a.md', edits: [{ old_string: 'one', new_string: '1' }, { old_string: '2', new_string: 'II' }] }),
    ])
    expect(found.map((a) => [a.id, a.callKey, a.text])).toEqual([
      ['a.md', 'w', 'one two two'],
      ['a.md', 'e1', 'one 2 two'],
      ['a.md', 'e2', 'one 2 $&'],
      ['a.md', 'e3', '1 II $&'],
    ])
    expect(newestArtifacts(found).map((a) => a.callKey)).toEqual(['e3'])
  })

  test('an edit of a text not known whole has no text: a wrong document is worse than none', () => {
    const unknown = localDocuments([call('e', 'Edit', { file_path: 'a.md', old_string: 'x', new_string: 'y' })])
    expect(unknown).toHaveLength(1)
    expect(unknown[0]!.text).toBeUndefined()
    const cut = localDocuments([call('w', 'Write', { file_path: 'a.md', content: 'x…' }, { inputTruncated: true }), call('e', 'Edit', { file_path: 'a.md', old_string: 'x', new_string: 'y' })])
    expect(cut[1]!.text).toBeUndefined()
    const missed = localDocuments([call('w', 'Write', { file_path: 'a.md', content: 'abc' }), call('e', 'Edit', { file_path: 'a.md', old_string: 'zzz', new_string: 'y' })])
    expect(missed[1]!.text).toBeUndefined()
  })

  test('the host chooses which files are documents', () => {
    expect(isDocumentPath('a/b/READme.MD') && isDocumentPath('x.markdown') && isDocumentPath('x.txt')).toBe(true)
    expect(isDocumentPath('x.md.bak') || isDocumentPath('x.json')).toBe(false)
    expect(localDocuments([call('w', 'Write', { file_path: 'data.csv', content: 'a,b' })], (p) => p.endsWith('.csv'))).toHaveLength(1)
  })
})

test('newestArtifacts keeps the newest state of each, in the order each was last made', () => {
  const a = (id: string, callKey: string) => ({ id, callKey, title: id })
  expect(newestArtifacts([a('x', '1'), a('y', '2'), a('x', '3')]).map((v) => v.callKey)).toEqual(['2', '3'])
})
