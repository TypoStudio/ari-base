// The note's body: Markdown, edited as formatted text in the design system's rich text editor
// (Lexical). What is stored stays Markdown: the editor's document is made from the note's Markdown
// and read back as Markdown at every change. A note that is opened and not edited is not written,
// and an edit rewrites only the blocks it touched — the editor keeps the source of the others.
//
// Nothing in a note runs: the editor builds its own nodes from Markdown, and shows raw HTML as the
// text it is. (A paste is parsed from the clipboard's HTML into an inert document and becomes the
// same nodes.) Links do not navigate (the window keeps its own page), and images are not fetched —
// they show as their source, and the page's CSP allows none from elsewhere.
import { useEffect, useRef, useState, type MouseEvent } from 'react'
import { useLexicalComposerContext } from '@lexical/react/LexicalComposerContext'
import { TextNode, type TextFormatType } from 'lexical'
import {
  RichTextEditor,
  RichTextEditorToolbar,
  markdownToEditorStateJSON,
  type RichTextEditorRef,
} from '@astryxdesign/richtext'
import { useWords } from '../base/ui'

// Formats Markdown cannot write. Text keeps none of them, however it got one (the toolbar, ⌘U, a
// paste): it would show here and be gone at the next opening.
const NOT_MARKDOWN: TextFormatType[] = ['underline', 'subscript', 'superscript', 'highlight']
function MarkdownFormatsOnly() {
  const [editor] = useLexicalComposerContext()
  useEffect(
    () =>
      editor.registerNodeTransform(TextNode, (node) => {
        for (const format of NOT_MARKDOWN) if (node.hasFormat(format)) node.toggleFormat(format)
      }),
    [editor],
  )
  return null
}

/** Tells the screen which element holds the text's blocks — where the agent's line button follows the pointer. */
function TextRoot({ onRoot }: { onRoot: (root: HTMLElement | null) => void }) {
  const [editor] = useLexicalComposerContext()
  useEffect(() => editor.registerRootListener(onRoot), [editor, onRoot])
  return null
}

/** A click on a link in the note stays in the note. */
const stay = (e: MouseEvent) => {
  if ((e.target as Element).closest?.('a[href]')) e.preventDefault()
}

/**
 * The editor holds its own document, made once from `value`: the screen gives it a new `key` to
 * show another text (another note, or this one after a tool changed it).
 */
export function MarkdownEditor({
  label,
  value,
  onChange,
  onRoot,
  isReadOnly,
}: {
  label: string
  value: string
  onChange: (v: string) => void
  /** The element holding the text's blocks, and null when it goes. A stable function. */
  onRoot?: (root: HTMLElement | null) => void
  /** Shown but not edited: the agent is rewriting it. */
  isReadOnly?: boolean
}) {
  const w = useWords()
  const editor = useRef<RichTextEditorRef>(null)
  // The Markdown the document stands for: what it was made from, then what it last reported.
  const shown = useRef(value)
  const [state] = useState(() => markdownToEditorStateJSON(value))
  return (
    <div className="note-editor" onClick={stay} onAuxClick={stay}>
      <RichTextEditor
        ref={editor}
        label={label}
        isLabelHidden
        defaultValue={state}
        placeholder={w('내용을 적으십시오…', 'Write here…')}
        toolbar={<RichTextEditorToolbar hasNewTabLinks={false} />}
        plugins={
          <>
            <MarkdownFormatsOnly />
            {onRoot && <TextRoot onRoot={onRoot} />}
          </>
        }
        width="100%"
        isReadOnly={isReadOnly}
        onChange={() => {
          const text = editor.current?.getMarkdown()
          if (text === undefined || text === shown.current) return
          shown.current = text
          onChange(text)
        }}
      />
    </div>
  )
}
