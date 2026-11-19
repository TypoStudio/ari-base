// The notes' body editor in tests: the rich text editor (Lexical) under the textbox, read and
// written as Markdown the way the screen does it.
import { act, screen } from '@testing-library/react'
import { editorStateJSONToMarkdown, markdownToEditorStateJSON } from '@astryxdesign/richtext'
import { $getRoot, type LexicalEditor } from 'lexical'

export function lexical(label: string): LexicalEditor {
  const root = screen.getByRole('textbox', { name: label }) as HTMLElement & { __lexicalEditor?: LexicalEditor }
  return root.__lexicalEditor!
}

/** Types `text` at the end of the document's last text: an edit of that block, as a keystroke is. */
export function typeAtEnd(editor: LexicalEditor, text: string) {
  act(() =>
    editor.update(
      () => {
        const last = $getRoot().getAllTextNodes().at(-1)!
        last.spliceText(last.getTextContentSize(), 0, text)
      },
      { discrete: true },
    ),
  )
}

/** The editor's document as Markdown, and a setter that replaces it as one edit. */
export function bodyField(label = 'Body') {
  const editor = lexical(label)
  return {
    get value() {
      return editorStateJSONToMarkdown(JSON.stringify(editor.getEditorState().toJSON()))
    },
    set value(text: string) {
      act(() => editor.setEditorState(editor.parseEditorState(markdownToEditorStateJSON(text))))
    },
  }
}
