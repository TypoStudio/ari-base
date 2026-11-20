// The notes' editor keeps Markdown as it was written: every file of the corpus (test/notes/markdown — the
// constructs one at a time, and four realistic notes) is loaded into the rich text editor and read
// back unchanged without a write, and an edit in one paragraph changes that paragraph alone. The
// known limit: the edited paragraph itself comes back in the editor's canonical Markdown.
import { act, fireEvent, render, screen } from '@testing-library/react'
import { readdirSync, readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { $getRoot, type TextFormatType } from 'lexical'
import { describe, expect, it, vi } from 'vitest'
import { App } from '../../src/base/App'
import { createFakeNotes } from '../../src/notes/fake'
import { notesPage } from '../../src/notes/page'
import { MarkdownEditor } from '../../src/notes/MarkdownEditor'
import { SAVE_AFTER_MS } from '../../src/notes/useDraft'
import { bodyField, lexical } from './editor'
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: vi.fn() }))

const dir = resolve(import.meta.dirname, 'markdown')
const corpus = readdirSync(dir).filter((f) => f.endsWith('.md')).sort()

function load(source: string) {
  const onChange = vi.fn<(v: string) => void>()
  render(<MarkdownEditor label="Body" value={source} onChange={onChange} />)
  return { editor: lexical('Body'), body: bodyField('Body'), onChange }
}

describe('the Markdown round trip', () => {
  it('covers headings, nested lists, tasks, tables, fences, links, images, inline HTML and Korean', () => {
    expect(corpus.length).toBeGreaterThanOrEqual(40)
    const all = corpus.map((f) => readFileSync(resolve(dir, f), 'utf8')).join('\n')
    for (const construct of ['\n# ', '\n  - ', '- [ ]', '- [x]', ':--', '```ts', '~~~', '](http', '][', '![', '<kbd>', '<details>', '한글']) {
      expect(all, construct).toContain(construct)
    }
  })

  it.each(corpus)('%s comes back as it was', async (file) => {
    const source = readFileSync(resolve(dir, file), 'utf8')
    const { body, onChange } = load(source)
    await act(async () => {})
    expect(body.value).toBe(source)
    expect(onChange).not.toHaveBeenCalled()
  })

  it.each(corpus.filter((f) => f.startsWith('note-')))('%s: an edit changes that paragraph alone', async (file) => {
    const source = readFileSync(resolve(dir, file), 'utf8')
    const { editor, onChange } = load(source)
    const at = source.indexOf('EDITME') + 'EDITME'.length
    expect(at).toBeGreaterThan(5)
    // The loaded document is committed first, so the edit is an update of its own.
    await act(async () => {})
    act(() =>
      editor.update(
        () => {
          const node = $getRoot().getAllTextNodes().find((n) => n.getTextContent().includes('EDITME'))!
          node.spliceText(node.getTextContent().indexOf('EDITME') + 'EDITME'.length, 0, ' x')
        },
        { discrete: true },
      ),
    )
    // The edited block is written again in the editor's own Markdown — soft line breaks joined, a
    // literal `_` escaped, a reference-style link left as escaped text — and no other block is.
    const blocks = (text: string) => text.split(/\n{2,}/)
    const before = blocks(source)
    const after = blocks(onChange.mock.lastCall![0])
    const edited = before.findIndex((b) => b.includes('EDITME'))
    expect(after.length).toBe(before.length)
    expect(after.filter((_, i) => i !== edited)).toEqual(before.filter((_, i) => i !== edited))
    expect(after[edited]).toContain('EDITME x')
  })
})

describe('a note in the editor', () => {
  it('is drawn as formatted text, runs nothing, fetches no image and is not written by opening', async () => {
    const f = createFakeNotes({ lang: 'en', state: 'empty', stepMs: 0 })
    const body =
      '# Heading\n\n- [x] done\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n[site](https://example.com) <script>window.ran = 1</script> <img src=x onerror="window.ran = 2">\n\n![a cat](https://example.com/cat.png)\n'
    await f.notes.addNote({ title: 'Formatted', body })
    const notes = notesPage(f.notes)
    render(
      <App api={f.api} lang="en" astryx={notes.astryx}>
        {notes.render(f.api)}
      </App>,
    )
    await screen.findByRole('textbox', { name: 'Title' })
    const editor = await screen.findByRole('textbox', { name: 'Body' })
    expect(editor.querySelector('h1')?.textContent).toBe('Heading')
    expect(editor.querySelector('table')).toBeTruthy()
    expect(editor.querySelector('script, img, iframe, object')).toBeNull()
    expect((window as { ran?: number }).ran).toBeUndefined()
    expect(editor.textContent).toContain('<script>window.ran = 1</script>')
    expect(bodyField().value).toBe(body)
    // A click on the note's link stays in the note.
    const link = editor.querySelector('a[href]')!
    expect(link.textContent).toBe('site')
    expect(fireEvent.click(link)).toBe(false)
    // Past the autosave's pause, nothing was written.
    await new Promise((r) => setTimeout(r, SAVE_AFTER_MS + 200))
    expect(screen.getByText('Saved')).toBeTruthy()
    expect(f.calls.some((c) => c.name === 'updateNote')).toBe(false)
  })

  it('keeps only the formats Markdown can write', async () => {
    const { editor, body, onChange } = load('plain words\n')
    await act(async () => {})
    // As the toolbar, ⌘U or a paste would leave the text: with the format on it.
    const format = (type: TextFormatType) =>
      act(() => editor.update(() => void $getRoot().getAllTextNodes()[0]!.toggleFormat(type), { discrete: true }))
    format('underline')
    expect(editor.getEditorState().read(() => $getRoot().getAllTextNodes().some((n) => n.hasFormat('underline')))).toBe(false)
    expect(onChange).not.toHaveBeenCalled()
    format('bold')
    expect(body.value).toBe('**plain words**\n')
    expect(onChange).toHaveBeenLastCalledWith('**plain words**\n')
  })
})
