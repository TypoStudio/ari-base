// The note's body: Markdown edited as Markdown (CodeMirror 6 in source mode), with a preview. The
// editor's document is the text itself, so nothing is parsed and written back — what is stored is
// what was typed, construct for construct. Colours and type come from the theme's tokens, so the
// editor follows light and dark and a fork's theme.
//
// The preview draws the user's own Markdown with the design system's Markdown component: React
// elements, never HTML from a string, so nothing in a note runs. Links do not navigate (the window
// keeps its own page) and show their address; images are not fetched — the page's CSP allows none
// from elsewhere — and show as their description.
import { useEffect, useRef, useState } from 'react'
import { Markdown } from '@astryxdesign/core/Markdown'
import { SegmentedControl, SegmentedControlItem } from '@astryxdesign/core/SegmentedControl'
import { defaultKeymap, history, historyKeymap, indentWithTab } from '@codemirror/commands'
import { markdown } from '@codemirror/lang-markdown'
import { HighlightStyle, syntaxHighlighting } from '@codemirror/language'
import { EditorState } from '@codemirror/state'
import { EditorView, keymap, placeholder } from '@codemirror/view'
import { tags } from '@lezer/highlight'
import { useWords } from '../../ui'

const theme = EditorView.theme({
  '&': { color: 'var(--color-text-primary)', backgroundColor: 'transparent', height: '100%' },
  '&.cm-focused': { outline: 'none' },
  // The body's own type: notes are prose, and Hangul has no monospaced face to fall back on.
  '.cm-scroller': { fontFamily: 'var(--font-family-body)', fontSize: 'var(--text-body-size)', lineHeight: '1.7' },
  '.cm-content': { padding: 'var(--spacing-5) 0', caretColor: 'var(--color-text-primary)' },
  '.cm-line': { padding: '0 var(--spacing-6)' },
  '.cm-cursor': { borderLeftColor: 'var(--color-text-primary)' },
  '&.cm-focused .cm-selectionBackground, .cm-selectionBackground, ::selection': {
    backgroundColor: 'var(--color-accent-muted)',
  },
  '.cm-placeholder': { color: 'var(--color-text-secondary)' },
})

// Markdown's marks quieter than the text they mark; nothing but the theme's own colours.
const highlight = HighlightStyle.define([
  { tag: tags.heading, fontWeight: '600' },
  { tag: tags.heading1, fontSize: '1.25em' },
  { tag: tags.heading2, fontSize: '1.12em' },
  { tag: tags.strong, fontWeight: '600' },
  { tag: tags.emphasis, fontStyle: 'italic' },
  { tag: tags.strikethrough, textDecoration: 'line-through' },
  { tag: [tags.link, tags.url], color: 'var(--color-text-info)' },
  { tag: [tags.processingInstruction, tags.contentSeparator, tags.meta], color: 'var(--color-text-secondary)' },
  { tag: tags.monospace, fontFamily: 'var(--font-family-code)', color: 'var(--color-text-secondary)' },
  { tag: tags.quote, color: 'var(--color-text-secondary)' },
])

/** CodeMirror in a React component: made once, told about a new value from outside. */
function SourceEditor({ label, value, onChange }: { label: string; value: string; onChange: (v: string) => void }) {
  const w = useWords()
  const host = useRef<HTMLDivElement>(null)
  const view = useRef<EditorView | null>(null)
  const changed = useRef(onChange)
  changed.current = onChange
  useEffect(() => {
    const v = new EditorView({
      parent: host.current!,
      state: EditorState.create({
        doc: value,
        extensions: [
          history(),
          keymap.of([...defaultKeymap, ...historyKeymap, indentWithTab]),
          markdown(),
          syntaxHighlighting(highlight),
          EditorView.lineWrapping,
          theme,
          placeholder(w('마크다운으로 적으십시오…', 'Write in Markdown…')),
          EditorView.contentAttributes.of({ 'aria-label': label, 'aria-multiline': 'true' }),
          EditorView.updateListener.of((u) => u.docChanged && changed.current(u.state.doc.toString())),
        ],
      }),
    })
    view.current = v
    return () => v.destroy()
    // Made once per note (the screen keys it by id); later values arrive below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])
  // A value from outside (the stored note after a tool changed it) replaces the document. CodeMirror
  // keeps lines, not line endings: a CRLF text is the same document, and is not written back as LF
  // unless it is edited.
  useEffect(() => {
    const v = view.current
    if (v && value.replace(/\r\n?/g, '\n') !== v.state.doc.toString())
      v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: value } })
  }, [value])
  return <div ref={host} className="note-source" />
}

function Preview({ value }: { value: string }) {
  const w = useWords()
  return (
    <div className="note-preview">
      <Markdown
        contentWidth={720}
        components={{
          link: ({ href, children }) => (
            <span className="note-link" title={href}>
              {children}
            </span>
          ),
          image: ({ alt }) => <span className="note-image">[{alt || w('이미지', 'image')}]</span>,
        }}
      >
        {value}
      </Markdown>
    </div>
  )
}

export function MarkdownEditor({ label, value, onChange }: { label: string; value: string; onChange: (v: string) => void }) {
  const w = useWords()
  const [mode, setMode] = useState<'edit' | 'preview'>('edit')
  return (
    <div className="note-editor">
      <div className="note-editor-bar">
        <SegmentedControl label={w('보기', 'View')} value={mode} onChange={(v) => setMode(v as 'edit' | 'preview')} size="sm">
          <SegmentedControlItem value="edit" label={w('편집', 'Edit')} />
          <SegmentedControlItem value="preview" label={w('미리보기', 'Preview')} />
        </SegmentedControl>
      </div>
      {mode === 'edit' ? <SourceEditor label={label} value={value} onChange={onChange} /> : <Preview value={value} />}
    </div>
  )
}
