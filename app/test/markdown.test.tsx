// The notes' Markdown editor stores what was typed: every file of the corpus (test/markdown — the
// constructs one at a time, and four realistic notes) is loaded into the editor and read back
// unchanged, and an edit in one paragraph changes that paragraph alone. One known limit: CodeMirror
// keeps lines, not line endings, so CRLF comes back as LF (the content is otherwise the same).
import { act, fireEvent, render, screen } from '@testing-library/react'
import { readdirSync, readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { EditorView } from '@codemirror/view'
import { describe, expect, it, vi } from 'vitest'
import { App } from '../src/App'
import { createFakeApi } from '../src/platform/fake'
import { MarkdownEditor } from '../src/screens/notes/MarkdownEditor'
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: vi.fn() }))

const dir = resolve(import.meta.dirname, 'markdown')
const corpus = readdirSync(dir).filter((f) => f.endsWith('.md')).sort()

function load(source: string) {
  const onChange = vi.fn<(v: string) => void>()
  render(<MarkdownEditor label="Body" value={source} onChange={onChange} />)
  const view = EditorView.findFromDOM(screen.getByRole('textbox', { name: 'Body' }))!
  return { view, onChange }
}

describe('the Markdown round trip', () => {
  it('covers headings, nested lists, tasks, tables, fences, links, images, inline HTML and Korean', () => {
    expect(corpus.length).toBeGreaterThanOrEqual(40)
    const all = corpus.map((f) => readFileSync(resolve(dir, f), 'utf8')).join('\n')
    for (const construct of ['\n# ', '\n  - ', '- [ ]', '- [x]', ':--', '```ts', '~~~', '](http', '][', '![', '<kbd>', '<details>', '한글']) {
      expect(all, construct).toContain(construct)
    }
  })

  it.each(corpus)('%s comes back as it was', (file) => {
    const source = readFileSync(resolve(dir, file), 'utf8')
    const { view, onChange } = load(source)
    const expected = file === 'crlf.md' ? source.replaceAll('\r\n', '\n') : source
    expect(view.state.doc.toString()).toBe(expected)
    expect(onChange).not.toHaveBeenCalled()
  })

  it.each(corpus.filter((f) => f.startsWith('note-')))('%s: an edit changes that paragraph alone', (file) => {
    const source = readFileSync(resolve(dir, file), 'utf8')
    const { view, onChange } = load(source)
    const at = source.indexOf('EDITME') + 'EDITME'.length
    expect(at).toBeGreaterThan(5)
    act(() => view.dispatch({ changes: { from: at, insert: ' x' } }))
    expect(onChange).toHaveBeenLastCalledWith(source.slice(0, at) + ' x' + source.slice(at))
  })
})

describe('the preview', () => {
  it('draws the Markdown, runs nothing, follows no link and fetches no image', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const note = await f.api.addNote({
      title: 'Preview',
      body: '# Heading\n\n- [x] done\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n[site](https://example.com) <script>window.ran = 1</script> <img src=x onerror="window.ran = 2">\n\n![a cat](https://example.com/cat.png)\n',
    })
    render(<App api={f.api} lang="en" screen="notes" />)
    await screen.findByRole('textbox', { name: 'Title' })
    expect(note.id).toBeTruthy()
    fireEvent.click(await screen.findByRole('radio', { name: 'Preview' }))
    await screen.findByRole('heading', { name: 'Heading' })
    expect(screen.getByRole('table')).toBeTruthy()
    expect(document.querySelector('.note-preview script, .note-preview img, .note-preview a[href]')).toBeNull()
    expect((window as { ran?: number }).ran).toBeUndefined()
    expect(screen.getByText('site').closest('[title]')?.getAttribute('title')).toBe('https://example.com')
    expect(screen.getByText('[a cat]')).toBeTruthy()
    fireEvent.click(screen.getByRole('radio', { name: 'Edit' }))
    expect(EditorView.findFromDOM(screen.getByRole('textbox', { name: 'Body (Markdown)' }))!.state.doc.toString()).toContain('<script>')
  })
})
