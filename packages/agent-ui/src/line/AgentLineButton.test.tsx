import { describe, expect, test, vi } from 'vitest'
import { act, fireEvent, screen } from '@testing-library/react'
import { useCallback, useState } from 'react'
import { renderUi } from '../../test/render'
import { AgentLineButton, lineText, MAX_QUOTE_CHARS, type AgentLine } from './AgentLineButton'

const ASK = '이 줄을 에이전트에게 요청'

// The text has a 40px gutter (its start padding) for the button.
function Text({ onAsk }: { onAsk: (line: AgentLine) => void }) {
  const [root, setRoot] = useState<HTMLElement | null>(null)
  const ref = useCallback((el: HTMLElement | null) => setRoot(el && layOut(el)), [])
  return (
    <>
      <div ref={ref} data-testid="text" style={{ paddingLeft: '40px' }}>
        <p>
          First <strong>line</strong>
        </p>
        <h2>A heading</h2>
        <ul>
          <li>
            One
            <ul>
              <li>Nested</li>
            </ul>
          </li>
          <li>Two</li>
          {/* As Lexical nests a list: an item holding only the list. */}
          <li>
            <ul>
              <li>Deep</li>
            </ul>
          </li>
        </ul>
      </div>
      <AgentLineButton container={root} onAsk={onAsk} />
    </>
  )
}

// happy-dom lays nothing out: the rows each element would have, the text 600px wide from x 0.
const place = (el: Element, top: number, bottom: number, left: number) => {
  el.getBoundingClientRect = () => ({ top, bottom, left, right: 600, width: 600 - left, height: bottom - top, x: left, y: top, toJSON: () => ({}) })
}
function layOut(text: HTMLElement) {
  const [p, h2, outer, nested, held] = [...text.querySelectorAll('p, h2, ul')]
  const [one, inner, two, wrapper, deep] = [...text.querySelectorAll('li')]
  place(text, 0, 200, 0)
  place(p!, 0, 20, 40)
  place(text.querySelector('strong')!, 0, 20, 80)
  place(h2!, 20, 50, 40)
  // A list: each item's marker in its list's indent. Between "One" (with its nested list) and "Two" a
  // gap, and one above "Nested" in the nested list.
  place(outer!, 50, 150, 40)
  place(one!, 50, 100, 64)
  place(nested!, 75, 100, 64)
  place(inner!, 78, 100, 88)
  place(two!, 104, 120, 64)
  place(wrapper!, 124, 150, 64)
  place(held!, 124, 150, 64)
  place(deep!, 130, 150, 88)
  return text
}
const ROW = { 'First line': 10, 'A heading': 30, One: 60, Nested: 80, Two: 110, Deep: 140 }
/** The pointer at a line's height, over `over` (default: the text itself — its gutter). */
const hover = (line: keyof typeof ROW, over: Element = screen.getByTestId('text')) => fireEvent.pointerMove(over, { clientY: ROW[line] })
/** Where the button stands, from the text's left edge. */
const buttonX = () => parseFloat(screen.getByTestId('agent-line').style.left) + parseFloat(screen.getByRole('button', { name: ASK }).style.left)

describe('lineText', () => {
  const el = (html: string) => {
    const host = document.createElement('div')
    host.innerHTML = html
    return host.firstElementChild as HTMLElement
  }
  test('keeps the breaks inside a line, tells the cells of a row apart, and leaves a nested list out', () => {
    expect(lineText(el('<code>foo()<br>bar()</code>'))).toBe('foo()\nbar()')
    expect(lineText(el('<table><tbody><tr><td>a</td><td> b </td></tr></tbody></table>').querySelector('tr')!)).toBe('a | b')
    expect(lineText(el('<li>One <b>bold</b><ul><li>Nested</li></ul></li>'))).toBe('One bold')
  })
})

describe('AgentLineButton', () => {
  test('nothing shows until a line is hovered; then its button hands the line over', () => {
    const onAsk = vi.fn()
    renderUi(<Text onAsk={onAsk} />)
    expect(screen.queryByRole('button', { name: ASK })).toBeNull()

    // Inside the line's formatting: the line is the block, not the bold run.
    hover('First line', screen.getByText('line'))
    expect(screen.getByTestId('agent-line')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: ASK }))

    expect(onAsk).toHaveBeenCalledTimes(1)
    expect(onAsk.mock.calls[0]![0]).toMatchObject({ text: 'First line', selected: false })
    expect(onAsk.mock.calls[0]![0].element.tagName).toBe('P')
  })

  test('leaves the text as it is: nothing is written on its root', () => {
    renderUi(<Text onAsk={() => {}} />)
    const style = screen.getByTestId('text').getAttribute('style')
    hover('A heading')
    expect(screen.getByTestId('text').getAttribute('style')).toBe(style)
  })

  test('every button stands in the gutter, in one column; the tint is on the line’s own box', () => {
    renderUi(<Text onAsk={() => {}} />)
    // The middle of the 40px gutter: 8px in, for a paragraph and for a nested list item alike.
    hover('First line')
    expect(buttonX()).toBe(8)
    expect(screen.getByTestId('agent-line').style.left).toBe('40px')
    hover('Nested')
    expect(buttonX()).toBe(8)
    // From the nested item's marker, in its list's indent.
    expect(screen.getByTestId('agent-line').style.left).toBe('64px')
    expect(screen.getByTestId('agent-line').style.width).toBe('536px')
  })

  test('the height picks the line: in the gutter, in a list’s indent, over the text alike', () => {
    const onAsk = vi.fn()
    renderUi(<Text onAsk={onAsk} />)
    const [outer, nested] = [...screen.getByTestId('text').querySelectorAll('ul')]
    const ask = () => fireEvent.click(screen.getByRole('button', { name: ASK }))
    // In the gutter: the text itself is under the pointer.
    hover('A heading')
    ask()
    // In the outer list's indent, then the nested list's, then on the way back to the button.
    hover('Two', outer)
    ask()
    hover('Nested', nested)
    ask()
    hover('Nested', outer)
    hover('Nested')
    ask()
    expect(onAsk.mock.calls.map((c) => c[0].text)).toEqual(['A heading', 'Two', 'Nested', 'Nested'])
  })

  test('a list item is a line of its own, without the list nested in it', () => {
    const onAsk = vi.fn()
    renderUi(<Text onAsk={onAsk} />)
    for (const line of ['Nested', 'Two', 'One'] as const) {
      hover(line)
      fireEvent.click(screen.getByRole('button', { name: ASK }))
    }
    expect(onAsk.mock.calls.map((c) => c[0].text)).toEqual(['Nested', 'Two', 'One'])
  })

  test('the gap between the items of a list is no line, nested or not, and nor is the text past its last line', () => {
    renderUi(<Text onAsk={() => {}} />)
    // 102: between "One" and "Two". 76: above "Nested", in its list — not "One", whose rows end at 75.
    // 126: in the item that only holds a list, above "Deep" — no rows of its own. 180: below it all.
    for (const y of [102, 76, 126, 180]) {
      hover('Two')
      fireEvent.pointerMove(screen.getByTestId('text'), { clientY: y })
      expect(screen.queryByTestId('agent-line'), String(y)).toBeNull()
    }
    hover('Deep')
    expect(screen.getByTestId('agent-line')).toBeTruthy()
  })

  test('a scroll under a still pointer picks the line now under it', () => {
    const onAsk = vi.fn()
    renderUi(<Text onAsk={onAsk} />)
    hover('A heading')
    // The text scrolls up 25px under the pointer, at 30: the heading moves away, "One" comes under it.
    const text = screen.getByTestId('text')
    for (const el of [text, ...text.querySelectorAll('*')]) {
      const r = el.getBoundingClientRect()
      el.getBoundingClientRect = () => ({ ...r, top: r.top - 25, bottom: r.bottom - 25, y: r.top - 25, toJSON: () => ({}) })
    }
    act(() => void text.dispatchEvent(new Event('scroll')))
    fireEvent.click(screen.getByRole('button', { name: ASK }))
    expect(onAsk.mock.calls[0]![0].text).toBe('One')
  })

  test('leaving the text takes the button away, leaving for the button does not', () => {
    renderUi(<Text onAsk={() => {}} />)
    const text = screen.getByTestId('text')
    hover('A heading')
    fireEvent.pointerLeave(text, { relatedTarget: screen.getByRole('button', { name: ASK }) })
    expect(screen.getByRole('button', { name: ASK })).toBeTruthy()
    fireEvent.pointerLeave(text, { relatedTarget: document.body })
    expect(screen.queryByRole('button', { name: ASK })).toBeNull()
  })

  test('a line that is gone from the text is not handed over', () => {
    const onAsk = vi.fn()
    renderUi(<Text onAsk={onAsk} />)
    hover('A heading')
    screen.getByText('A heading').remove()
    fireEvent.click(screen.getByRole('button', { name: ASK }))
    expect(onAsk).not.toHaveBeenCalled()
    expect(screen.queryByTestId('agent-line')).toBeNull()
  })

  describe('with some of the text selected', () => {
    const SELECTED = '선택한 글을 에이전트에게 요청'
    // The DOM tells of a changed selection by itself in some engines and not in others: told here either way.
    const select = (from: Node, to: Node) =>
      act(() => {
        const range = document.createRange()
        range.setStart(from, 0)
        range.setEnd(to, to.childNodes.length || (to.textContent?.length ?? 0))
        const selection = document.getSelection()!
        selection.removeAllRanges()
        selection.addRange(range)
        document.dispatchEvent(new Event('selectionchange'))
      })
    const unselect = () =>
      act(() => {
        document.getSelection()!.removeAllRanges()
        document.dispatchEvent(new Event('selectionchange'))
      })

    test('the button stands by the selection and hands the selected text over, across lines', () => {
      const onAsk = vi.fn()
      renderUi(<Text onAsk={onAsk} />)
      select(screen.getByText('A heading'), screen.getByText('Two'))
      fireEvent.click(screen.getByRole('button', { name: SELECTED }))
      expect(onAsk).toHaveBeenCalledTimes(1)
      const asked = onAsk.mock.calls[0]![0] as AgentLine
      expect(asked.selected).toBe(true)
      expect(asked.text).toContain('A heading')
      expect(asked.text).toContain('Two')
      // The line it begins in.
      expect(asked.element.tagName).toBe('H2')
      unselect()
    })

    test('a selection keeps the button from the hovered line and from a pointer that leaves; without it the line has it again', () => {
      renderUi(<Text onAsk={() => {}} />)
      select(screen.getByText('A heading'), screen.getByText('A heading'))
      expect(screen.getByTestId('agent-line').dataset.selection).toBe('true')
      hover('Two')
      fireEvent.pointerLeave(screen.getByTestId('text'), { relatedTarget: document.body })
      expect(screen.getByRole('button', { name: SELECTED })).toBeTruthy()
      unselect()
      expect(screen.queryByTestId('agent-line')).toBeNull()
      hover('Two')
      expect(screen.getByRole('button', { name: ASK })).toBeTruthy()
    })

    test('a selection outside the text is not this text’s', () => {
      const outside = document.createElement('p')
      outside.textContent = 'elsewhere'
      document.body.append(outside)
      renderUi(<Text onAsk={() => {}} />)
      select(outside, outside)
      expect(screen.queryByTestId('agent-line')).toBeNull()
      unselect()
      outside.remove()
    })

    test('a long selection is cut: it says where, and the agent reads the rest', () => {
      const onAsk = vi.fn()
      renderUi(<Text onAsk={onAsk} />)
      const heading = screen.getByText('A heading')
      heading.textContent = 'x'.repeat(MAX_QUOTE_CHARS + 50)
      select(heading, heading)
      fireEvent.click(screen.getByRole('button', { name: SELECTED }))
      expect((onAsk.mock.calls[0]![0] as AgentLine).text).toBe(`${'x'.repeat(MAX_QUOTE_CHARS)}…`)
      // By characters: an emoji is not cut in half.
      heading.textContent = '😀'.repeat(MAX_QUOTE_CHARS + 1)
      select(heading, heading)
      fireEvent.click(screen.getByRole('button', { name: SELECTED }))
      expect((onAsk.mock.calls[1]![0] as AgentLine).text).toBe(`${'😀'.repeat(MAX_QUOTE_CHARS)}…`)
      unselect()
    })
  })

  test('typing takes the tint off the line being typed in', () => {
    renderUi(<Text onAsk={() => {}} />)
    hover('A heading')
    fireEvent.keyDown(screen.getByText('A heading'), { key: 'x' })
    expect(screen.queryByTestId('agent-line')).toBeNull()
    hover('A heading')
    expect(screen.getByTestId('agent-line')).toBeTruthy()
  })

  test('pressing the button does not take the focus from the text', () => {
    renderUi(<Text onAsk={() => {}} />)
    hover('A heading')
    const down = new MouseEvent('mousedown', { bubbles: true, cancelable: true })
    screen.getByRole('button', { name: ASK }).dispatchEvent(down)
    expect(down.defaultPrevented).toBe(true)
  })
})
