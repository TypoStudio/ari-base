import { describe, expect, test, vi } from 'vitest'
import { fireEvent, screen } from '@testing-library/react'
import { useState } from 'react'
import { renderUi } from '../../test/render'
import { AgentLineButton, lineText, type AgentLine } from './AgentLineButton'

const ASK = '이 줄을 에이전트에게 요청'

function Text({ onAsk }: { onAsk: (line: AgentLine) => void }) {
  const [root, setRoot] = useState<HTMLElement | null>(null)
  return (
    <>
      <div ref={setRoot} data-testid="text">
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
        </ul>
      </div>
      <AgentLineButton container={root} onAsk={onAsk} />
    </>
  )
}
const hover = (text: string) => fireEvent.pointerMove(screen.getByText(text))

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
    hover('line')
    expect(screen.getByTestId('agent-line')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: ASK }))

    expect(onAsk).toHaveBeenCalledTimes(1)
    expect(onAsk.mock.calls[0]![0]).toMatchObject({ text: 'First line' })
    expect(onAsk.mock.calls[0]![0].element.tagName).toBe('P')
  })

  test('a list item is a line of its own, without the list nested in it', () => {
    const onAsk = vi.fn()
    renderUi(<Text onAsk={onAsk} />)
    hover('Nested')
    fireEvent.click(screen.getByRole('button', { name: ASK }))
    hover('Two')
    fireEvent.click(screen.getByRole('button', { name: ASK }))
    fireEvent.pointerMove(screen.getByText('Nested').parentElement!.parentElement!)
    fireEvent.click(screen.getByRole('button', { name: ASK }))
    expect(onAsk.mock.calls.map((c) => c[0].text)).toEqual(['Nested', 'Two', 'One'])
  })

  test('the gap between the items of a list is no line', () => {
    renderUi(<Text onAsk={() => {}} />)
    hover('Two')
    fireEvent.pointerMove(screen.getByText('Two').parentElement!)
    expect(screen.queryByTestId('agent-line')).toBeNull()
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
