import { describe, expect, test, vi } from 'vitest'
import { act, fireEvent, waitFor } from '@testing-library/react'
import { useState } from 'react'
import { renderUi } from '../../test/render'
import { AgentComposer, type AgentComposerProps } from './AgentComposer'
import { composerMode } from './chatLogic'

describe('composerMode', () => {
  const base = { draft: 'hi', canPrompt: true, offline: false, sending: false, running: false }
  test('sends a non-blank draft to a session that takes prompts', () => expect(composerMode(base)).toEqual({ canSend: true, stopMode: false }))
  test.each([
    ['blank', { draft: '  \n ' }],
    ['offline', { offline: true }],
    ['sending', { sending: true }],
    ['ended session', { canPrompt: false }],
  ])('no send when %s', (_, over) => expect(composerMode({ ...base, ...over }).canSend).toBe(false))
  test('sending while a turn runs is allowed (the CLI queues it)', () => expect(composerMode({ ...base, running: true }).canSend).toBe(true))
  test('the button is a stop button while running with an empty draft, and a send button once typing starts', () => {
    expect(composerMode({ ...base, draft: '', running: true }).stopMode).toBe(true)
    expect(composerMode({ ...base, draft: 'x', running: true }).stopMode).toBe(false)
  })
})

function Harness(props: Partial<AgentComposerProps> & { initial?: string; onDraft?: (d: string) => void }) {
  const [draft, setDraft] = useState(props.initial ?? '')
  return (
    <AgentComposer
      canPrompt
      offline={false}
      running={false}
      onSend={() => {}}
      {...props}
      draft={draft}
      onDraftChange={(d) => {
        setDraft(d)
        props.onDraft?.(d)
      }}
    />
  )
}

const editor = (c: HTMLElement) => c.querySelector<HTMLElement>('[contenteditable="true"]')!

describe('AgentComposer', () => {
  // Astryx's input already ignores these keydowns and so does our own guard; this checks the composed
  // behaviour the user gets, whichever layer stops them.
  test('Enter that commits an IME composition does not send; the Enter after it does', async () => {
    const onSend = vi.fn()
    const { container } = renderUi(<Harness initial="안녕하세요" onSend={onSend} />)
    const el = editor(container)
    await waitFor(() => expect(el.textContent).toBe('안녕하세요'))
    fireEvent.keyDown(el, { key: 'Enter', isComposing: true })
    fireEvent.keyDown(el, { key: 'Enter', keyCode: 229 }) // WebKit: composing keydown without isComposing
    expect(onSend).not.toHaveBeenCalled()
    expect(el.textContent).toBe('안녕하세요')
    fireEvent.keyDown(el, { key: 'Enter' })
    await waitFor(() => expect(onSend).toHaveBeenCalledWith('안녕하세요'))
  })

  test('Shift+Enter does not send', () => {
    const onSend = vi.fn()
    const { container } = renderUi(<Harness initial="첫 줄" onSend={onSend} />)
    fireEvent.keyDown(editor(container), { key: 'Enter', shiftKey: true })
    expect(onSend).not.toHaveBeenCalled()
  })

  test('offline: Enter keeps the draft and sends nothing', async () => {
    const onSend = vi.fn()
    const { container } = renderUi(<Harness initial="보낼 말" offline onSend={onSend} />)
    const el = editor(container)
    await waitFor(() => expect(el.textContent).toBe('보낼 말'))
    fireEvent.keyDown(el, { key: 'Enter' })
    await act(() => Promise.resolve())
    expect(onSend).not.toHaveBeenCalled()
    expect(el.textContent).toBe('보낼 말')
  })

  test('a failed send puts the draft back and says why', async () => {
    const onSend = vi.fn().mockRejectedValue(new Error('대상 컴퓨터에 닿지 못했습니다'))
    const drafts: string[] = []
    const { container, findByText } = renderUi(<Harness initial="다시 보낼 말" onSend={onSend} onDraft={(d) => drafts.push(d)} />)
    const el = editor(container)
    await waitFor(() => expect(el.textContent).toBe('다시 보낼 말'))
    fireEvent.keyDown(el, { key: 'Enter' })
    expect(await findByText(/보내지 못했습니다: 대상 컴퓨터에 닿지 못했습니다/)).toBeTruthy()
    await waitFor(() => expect(el.textContent).toBe('다시 보낼 말'))
    // Cleared when the send started (Astryx reports the clear more than once), restored when it failed.
    expect(drafts).toContain('')
    expect(drafts.at(-1)).toBe('다시 보낼 말')
  })

  test('a send in flight blocks a second one', async () => {
    let release!: () => void
    const onSend = vi.fn(() => new Promise<void>((r) => (release = r)))
    const { container } = renderUi(<Harness initial="한 번" onSend={onSend} />)
    const el = editor(container)
    await waitFor(() => expect(el.textContent).toBe('한 번'))
    fireEvent.keyDown(el, { key: 'Enter' })
    await waitFor(() => expect(onSend).toHaveBeenCalledTimes(1))
    el.textContent = '두 번'
    fireEvent.input(el)
    fireEvent.keyDown(el, { key: 'Enter' })
    await act(() => Promise.resolve())
    expect(onSend).toHaveBeenCalledTimes(1)
    await act(async () => release())
    expect(el.textContent).toBe('두 번')
  })

  test('a failed send does not overwrite what was typed while it was in flight', async () => {
    let fail!: (e: Error) => void
    const onSend = vi.fn(() => new Promise<void>((_, rej) => (fail = rej)))
    const drafts: string[] = []
    const { container } = renderUi(<Harness initial="첫 메시지" onSend={onSend} onDraft={(d) => drafts.push(d)} />)
    const el = editor(container)
    await waitFor(() => expect(el.textContent).toBe('첫 메시지'))
    fireEvent.keyDown(el, { key: 'Enter' })
    await waitFor(() => expect(onSend).toHaveBeenCalled())
    el.textContent = '새로 쓴 말'
    fireEvent.input(el)
    await act(async () => fail(new Error('x')))
    expect(drafts.at(-1)).toBe('새로 쓴 말')
  })

  test('pasted files go to the host; a text paste does not', () => {
    const onAddFiles = vi.fn()
    const { container } = renderUi(<Harness canAttach onAddFiles={onAddFiles} />)
    const file = new File(['x'], 'shot.png', { type: 'image/png' })
    fireEvent.paste(container.querySelector('.aui-composer')!, { clipboardData: { files: [file], types: ['Files'] } })
    expect(onAddFiles).toHaveBeenCalledWith([file])
    fireEvent.paste(container.querySelector('.aui-composer')!, { clipboardData: { files: [], types: ['text/plain'] } })
    expect(onAddFiles).toHaveBeenCalledTimes(1)
  })
})

test('a paragraph the editor would make (WebKit: Return through the input method) becomes a line break', () => {
  const exec = vi.fn(() => true)
  const had = Object.getOwnPropertyDescriptor(document, 'execCommand')
  Object.defineProperty(document, 'execCommand', { configurable: true, value: exec })
  try {
    const { container } = renderUi(<Harness />)
    const editable = container.querySelector('[contenteditable]')!
    const paragraph = new InputEvent('beforeinput', { inputType: 'insertParagraph', cancelable: true, bubbles: true })
    editable.dispatchEvent(paragraph)
    expect(paragraph.defaultPrevented).toBe(true)
    expect(exec).toHaveBeenCalledWith('insertLineBreak')
    const text = new InputEvent('beforeinput', { inputType: 'insertText', data: 'a', cancelable: true, bubbles: true })
    editable.dispatchEvent(text)
    expect(text.defaultPrevented).toBe(false)
    expect(exec).toHaveBeenCalledTimes(1)
  } finally {
    if (had) Object.defineProperty(document, 'execCommand', had)
    else Reflect.deleteProperty(document, 'execCommand')
  }
})
