// The way into the agent from a text. Hovering a line of it tints the line and shows a small
// button in the text's gutter, level with the line; selecting some of it shows the same button
// level with the selection's first row. The host is told what was asked about — the line, or the
// selected text — and opens the small chat (AgentMiniChat, in the app's chat window) with it as the
// quote.
//
// The gutter is the host's: the start padding of `container` (`padding-inline-start`, at least the
// button's 24px — 40px gives it air). Every button stands in that one column, centred in it,
// whatever the line's own indent; a list item's is no further in than a paragraph's. A text with no
// gutter has its button just outside its left edge. Put the room in the container's own padding,
// not around it: the pointer is followed over the container, so the gutter (and any end padding)
// must be part of it.
//
// What picks a line is the pointer's height alone: anywhere across the container's width — in the
// gutter, in a list's indent, past the end of a short line — the line is the one at that height:
// `lineOf` of the innermost element whose box spans it, taken only when that line's own rows span
// the height too (a list item's own rows, not its nested list's). Between two list items, nested or
// not, there is none. So the pointer keeps its line all the way to the button.
//
// Nothing is put into the text's own DOM (an editor owns it and would undo it), and the text is not
// moved: the tint and the button are drawn over the page at the line's place. When the text scrolls
// under a still pointer, the line is picked again at the pointer's height. The tint covers the
// line's own box (a list item's from its marker).
import { useCallback, useEffect, useRef, useState } from 'react'
import { useT } from '../i18n/I18n'
import { BotIcon } from '../icons'

/** What the user pointed at: a line, or a selection. */
export interface AgentLine {
  /**
   * The line's text as shown (without the text of a list nested in it) — or, when the user selected
   * some text, that text. At most `MAX_QUOTE_CHARS` characters (code points), cut with an ellipsis.
   */
  text: string
  /** The line; for a selection, the line it begins in (the text's root when it begins in none). */
  element: HTMLElement
  /** Whether the user selected the text rather than pointed at its line. */
  selected: boolean
}

export interface AgentLineButtonProps {
  /** The text's root — the element whose children are its blocks. Hovering and selecting are followed inside it. */
  container: HTMLElement | null
  /**
   * What a line is, for the innermost element at the pointer's height (or where a selection
   * begins). Default: its list item or table row, else the block of the container it is in (a
   * paragraph, a heading, a quote, a code block).
   */
  lineOf?: (target: Element, container: HTMLElement) => HTMLElement | null
  /** The button's name. Default: "ask about this line", or "about the selected text" over a selection. */
  label?: string
  onAsk: (line: AgentLine) => void
}

/** The longest text handed over: it says where the user means, and the agent reads the rest itself. */
export const MAX_QUOTE_CHARS = 2000
// By code points: a cut between the halves of a surrogate pair would leave text no JSON reader takes.
const cut = (text: string) => {
  const chars = [...text]
  return chars.length > MAX_QUOTE_CHARS ? `${chars.slice(0, MAX_QUOTE_CHARS).join('')}…` : text
}

/** The button's size, square. */
const BUTTON = 24

interface Box {
  /** The line's own box, cut to what shows: where the tint goes. */
  top: number
  left: number
  width: number
  height: number
  /** Where the button stands — the middle of the gutter — from the box's start. */
  button: number
}

export function defaultLineOf(target: Element, container: HTMLElement): HTMLElement | null {
  const item = target.closest('li, tr')
  if (item instanceof HTMLElement && item !== container && container.contains(item)) return item
  let el: Element | null = target
  while (el && el.parentElement !== container) el = el.parentElement
  // Between the items of a list or the rows of a table there is no line: the whole of it is not one.
  return el instanceof HTMLElement && !/^(UL|OL|TABLE)$/.test(el.tagName) ? el : null
}

/**
 * A line's own text, as one reads it: a list item's nested list is other lines, the cells of a table
 * row are told apart, and a break inside the line (a code block's lines) stays a break.
 */
export function lineText(line: HTMLElement): string {
  const read = (node: Node, top: boolean): string => {
    if (!(node instanceof HTMLElement)) return node.textContent ?? ''
    if (node.tagName === 'BR') return '\n'
    if (top && /^(UL|OL)$/.test(node.tagName)) return ''
    return [...node.childNodes].map((n) => read(n, false)).join(node.tagName === 'TR' ? ' | ' : '')
  }
  const text = line.tagName === 'TR' ? read(line, false) : [...line.childNodes].map((n) => read(n, true)).join('')
  return text
    .split('\n')
    .map((l) => l.replace(/\s+/g, ' ').trim())
    .join('\n')
    .trim()
}

/** The nearest ancestor that scrolls: what clips the line on screen. */
function scrollerOf(el: HTMLElement): HTMLElement | null {
  for (let p = el.parentElement; p; p = p.parentElement) if (/(auto|scroll)/.test(getComputedStyle(p).overflowY)) return p
  return null
}

/** The innermost element of the text whose box spans the height `y`; the text itself when none does. */
function atHeight(container: HTMLElement, y: number): Element {
  let at: Element = container
  for (;;) {
    const next = [...at.children].find((child) => {
      const r = child.getBoundingClientRect()
      return r.height > 0 && y >= r.top && y < r.bottom
    })
    if (!next) return at
    at = next
  }
}

/** What a line spans across. A list item spans from its list's edge: its marker stands before its own box. */
function acrossOf(line: HTMLElement, container: HTMLElement): HTMLElement {
  return line.tagName === 'LI' && line.parentElement && line.parentElement !== container ? line.parentElement : line
}

/**
 * A stretch of the text in the viewport — its rows, and the line it is of — cut to what the
 * scroller shows; null when too little of it shows to point at.
 */
function boxOf(container: HTMLElement, line: HTMLElement, rowTop: number, rowBottom: number): Box | null {
  const c = container.getBoundingClientRect()
  const clip = scrollerOf(container)?.getBoundingClientRect()
  const top = Math.max(rowTop, clip?.top ?? -Infinity)
  const height = Math.min(rowBottom, clip?.bottom ?? Infinity) - top
  // Scrolled out, or a layout that has not happened.
  if (height < Math.min(8, rowBottom - rowTop)) return null
  const across = (line === container ? container : acrossOf(line, container)).getBoundingClientRect()
  // The middle of the gutter (the container's start padding); without one, just outside the text.
  const gutter = parseFloat(getComputedStyle(container).paddingLeft) || 0
  const button = c.left + (gutter >= BUTTON ? (gutter - BUTTON) / 2 : -BUTTON)
  return { top, left: across.left, width: across.width, height, button: button - across.left }
}

/** A line's own rows, top and bottom: for a list item holding a list, the rows above that list. */
function rowsOf(line: HTMLElement): [number, number] {
  const r = line.getBoundingClientRect()
  const nested = line.querySelector(':scope > ul, :scope > ol')
  return [r.top, nested ? Math.max(r.top, nested.getBoundingClientRect().top) : r.bottom]
}

/** Where a line shows; null for one with no rows of its own (an item that only holds a list). */
function lineBox(line: HTMLElement, container: HTMLElement): Box | null {
  const [top, bottom] = rowsOf(line)
  return bottom > top ? boxOf(container, line, top, bottom) : null
}

/** The selection inside the text, when some of it is selected. */
function selectionIn(container: HTMLElement): { text: string; range: Range } | null {
  const selection = document.getSelection()
  if (!selection || selection.isCollapsed || !selection.rangeCount) return null
  const range = selection.getRangeAt(0)
  if (!container.contains(range.commonAncestorContainer)) return null
  const text = selection.toString().replace(/\n{3,}/g, '\n\n').trim()
  return text ? { text, range } : null
}

/** Where a selection begins: its first row, in the line `line`. */
function selectionBox(range: Range, line: HTMLElement, container: HTMLElement): Box | null {
  const r = range.getClientRects?.()[0] ?? range.getBoundingClientRect?.()
  return boxOf(container, line, r?.top ?? 0, r?.bottom ?? 0)
}

type Mark = { element: HTMLElement; box: Box; selected?: string }

export function AgentLineButton({ container, lineOf = defaultLineOf, label, onAsk }: AgentLineButtonProps) {
  const t = useT()
  const [mark, setMark] = useState<Mark | null>(null)
  // What the button stands by now: a hovered line, or (`selecting`) the selection.
  const current = useRef<HTMLElement | null>(null)
  const selecting = useRef(false)
  const overlay = useRef<HTMLDivElement>(null)
  // Read when the pointer moves: a host's function made anew at each render changes nothing here.
  const pick = useRef(lineOf)
  pick.current = lineOf

  const show = useCallback(
    (element: HTMLElement | null) => {
      const box = element && container && element.isConnected ? lineBox(element, container) : null
      current.current = box ? element : null
      setMark(box && element ? { element, box } : null)
    },
    [container],
  )
  /** The button by the selection, if there is one; a selection takes the button from the hovered line. */
  const showSelection = useCallback(() => {
    const found = container ? selectionIn(container) : null
    const start = found?.range.startContainer
    const from = start instanceof Element ? start : start?.parentElement
    const element = container && ((from && pick.current(from, container)) || container)
    const box = found && element && container ? selectionBox(found.range, element, container) : null
    const was = selecting.current
    selecting.current = !!(found && box)
    if (found && box && element) {
      current.current = null
      setMark({ element, box, selected: found.text })
    } else if (was) setMark(null)
  }, [container])

  useEffect(() => {
    if (!container) return
    // Where the pointer last was over the text, for a scroll that moves the text under it.
    let pointerY: number | null = null
    // By height alone: on the way to the button, across the gutter and a list's indent, the line
    // stays. A line whose own rows are elsewhere (the item around a gap in its nested list) is not it.
    const lineAt = (y: number) => {
      const line = pick.current(atHeight(container, y), container)
      if (!line) return null
      const [top, bottom] = rowsOf(line)
      return y >= top && y < bottom ? line : null
    }
    const over = (e: PointerEvent) => {
      if (selecting.current) return
      pointerY = e.clientY
      const found = lineAt(e.clientY)
      if (found !== current.current) show(found)
    }
    // Leaving for the button keeps the line: the button is not in the text's DOM. A selection keeps
    // its button wherever the pointer goes.
    const leave = (e: PointerEvent) => {
      if (!selecting.current && !(e.relatedTarget instanceof Node && overlay.current?.contains(e.relatedTarget))) {
        pointerY = null
        show(null)
      }
    }
    // Typing changes the line under the tint: it comes back with the pointer's next move.
    const hide = () => !selecting.current && show(null)
    // Only a scroll that moves the text: the page scrolls elsewhere too (a chat following its answer).
    const follow = (e: Event) => {
      if (!(e.type === 'resize' || (e.target instanceof Node && e.target.contains(container)))) return
      if (selecting.current) showSelection()
      // A wheel moves no pointer: the line under it now is another one.
      else if (current.current) show(pointerY === null ? current.current : lineAt(pointerY))
    }
    container.addEventListener('pointermove', over)
    container.addEventListener('pointerleave', leave)
    container.addEventListener('keydown', hide)
    document.addEventListener('selectionchange', showSelection)
    window.addEventListener('scroll', follow, true)
    window.addEventListener('resize', follow)
    return () => {
      container.removeEventListener('pointermove', over)
      container.removeEventListener('pointerleave', leave)
      container.removeEventListener('keydown', hide)
      document.removeEventListener('selectionchange', showSelection)
      window.removeEventListener('scroll', follow, true)
      window.removeEventListener('resize', follow)
      selecting.current = false
      show(null)
    }
  }, [container, show, showSelection])

  if (!mark) return null
  const { box, element, selected } = mark
  const name = label ?? t(selected === undefined ? 'line.ask' : 'line.askSelection')
  return (
    <div
      ref={overlay}
      className="aui-line"
      data-testid="agent-line"
      // A selection shows by itself: only a hovered line is tinted.
      data-selection={selected === undefined ? undefined : true}
      style={{ top: box.top, left: box.left, width: box.width, height: box.height }}
      onPointerLeave={(e) => {
        if (!selecting.current && !(e.relatedTarget instanceof Node && container?.contains(e.relatedTarget))) show(null)
      }}
    >
      <button
        type="button"
        className="aui-line-button"
        style={{ left: box.button }}
        aria-label={name}
        title={name}
        // The text keeps its caret and selection: the press does not take the focus.
        onPointerDown={(e) => e.preventDefault()}
        onMouseDown={(e) => e.preventDefault()}
        onClick={() => {
          if (selected !== undefined) return onAsk({ text: cut(selected), element, selected: true })
          // The text changed under the tint without a key (an undo from the menu): that line is gone.
          if (!element.isConnected) return show(null)
          onAsk({ text: cut(lineText(element)), element, selected: false })
        }}
      >
        <BotIcon width={16} height={16} />
      </button>
    </div>
  )
}
