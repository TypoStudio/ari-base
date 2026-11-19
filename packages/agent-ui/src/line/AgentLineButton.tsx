// The way into the agent from a text: hovering a line of it tints the line and shows a small button
// at its end. The host is told which line was asked about, and opens the small chat (AgentMiniChat)
// with it.
//
// Nothing is put into the text's own DOM (an editor owns it and would undo it): the tint and the
// button are drawn over the page at the line's place, and follow it when the text scrolls.
import { useCallback, useEffect, useRef, useState } from 'react'
import { Icon } from '@astryxdesign/core/Icon'
import { IconButton } from '@astryxdesign/core/IconButton'
import { useT } from '../i18n/I18n'
import { BotIcon } from '../icons'

/** A line the user pointed at. */
export interface AgentLine {
  /** Its text as shown, without the text of a list nested in it. */
  text: string
  element: HTMLElement
}

export interface AgentLineButtonProps {
  /** The text's root — the element whose children are its blocks. Hovering is followed inside it. */
  container: HTMLElement | null
  /**
   * What a line is, for the element under the pointer. Default: its list item or table row, else
   * the block of the container it is in (a paragraph, a heading, a quote, a code block).
   */
  lineOf?: (target: Element, container: HTMLElement) => HTMLElement | null
  /** The button's name. */
  label?: string
  /** `at` is the button's upper start corner in the viewport: a window for it opens beside the button, not over it. */
  onAsk: (line: AgentLine, at: { x: number; y: number }) => void
}

interface Box {
  top: number
  left: number
  width: number
  height: number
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

/** Where the line shows in the viewport: its first row for a list item holding a list, cut to what the scroller shows. */
function boxOf(line: HTMLElement, container: HTMLElement): Box | null {
  const r = line.getBoundingClientRect()
  const nested = line.querySelector(':scope > ul, :scope > ol')
  const bottom = nested ? Math.max(r.top, nested.getBoundingClientRect().top) : r.bottom
  const c = container.getBoundingClientRect()
  const clip = scrollerOf(container)?.getBoundingClientRect()
  const top = Math.max(r.top, clip?.top ?? -Infinity)
  const height = Math.min(bottom, clip?.bottom ?? Infinity) - top
  // Too little of it left to point at (scrolled out, or a layout that has not happened).
  if (height < Math.min(8, bottom - r.top)) return null
  return { top, left: c.left, width: c.width, height }
}

export function AgentLineButton({ container, lineOf = defaultLineOf, label, onAsk }: AgentLineButtonProps) {
  const t = useT()
  const [line, setLine] = useState<{ element: HTMLElement; box: Box } | null>(null)
  const current = useRef<HTMLElement | null>(null)
  const overlay = useRef<HTMLDivElement>(null)
  // Read when the pointer moves: a host's function made anew at each render changes nothing here.
  const pick = useRef(lineOf)
  pick.current = lineOf
  const button = useRef<HTMLSpanElement>(null)

  const show = useCallback(
    (element: HTMLElement | null) => {
      const box = element && container && element.isConnected ? boxOf(element, container) : null
      current.current = box ? element : null
      setLine(box && element ? { element, box } : null)
    },
    [container],
  )

  useEffect(() => {
    if (!container) return
    const over = (e: Event) => {
      const found = e.target instanceof Element ? pick.current(e.target, container) : null
      if (found !== current.current) show(found)
    }
    // Leaving for the button keeps the line: the button is drawn outside the text.
    const leave = (e: PointerEvent) => {
      if (!(e.relatedTarget instanceof Node && overlay.current?.contains(e.relatedTarget))) show(null)
    }
    // Typing changes the line under the tint: it comes back with the pointer's next move.
    const hide = () => show(null)
    // Only a scroll that moves the text: the page scrolls elsewhere too (a chat following its answer).
    const follow = (e: Event) => {
      if (current.current && (e.type === 'resize' || (e.target instanceof Node && e.target.contains(container)))) show(current.current)
    }
    container.addEventListener('pointermove', over)
    container.addEventListener('pointerleave', leave)
    container.addEventListener('keydown', hide)
    window.addEventListener('scroll', follow, true)
    window.addEventListener('resize', follow)
    return () => {
      container.removeEventListener('pointermove', over)
      container.removeEventListener('pointerleave', leave)
      container.removeEventListener('keydown', hide)
      window.removeEventListener('scroll', follow, true)
      window.removeEventListener('resize', follow)
      show(null)
    }
  }, [container, show])

  if (!line) return null
  const { box, element } = line
  const name = label ?? t('line.ask')
  return (
    <div
      ref={overlay}
      className="aui-line"
      data-testid="agent-line"
      style={{ top: box.top, left: box.left, width: box.width, height: box.height }}
      onPointerLeave={(e) => {
        if (!(e.relatedTarget instanceof Node && container?.contains(e.relatedTarget))) show(null)
      }}
    >
      <span
        ref={button}
        className="aui-line-button"
        // The text keeps its caret and selection: the press does not take the focus.
        onPointerDown={(e) => e.preventDefault()}
        onMouseDown={(e) => e.preventDefault()}
      >
        <IconButton
          label={name}
          tooltip={name}
          icon={<Icon icon={BotIcon} size="sm" />}
          size="sm"
          variant="secondary"
          onClick={() => {
            // The text changed under the tint without a key (an undo from the menu): that line is gone.
            if (!element.isConnected) return show(null)
            const r = button.current!.getBoundingClientRect()
            onAsk({ text: lineText(element), element }, { x: r.left, y: r.top })
          }}
        />
      </span>
    </div>
  )
}
