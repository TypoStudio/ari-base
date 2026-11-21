// The chat window's page: what the app hands it reaches the conversation, and the page asks the app
// for the window's height through its one command.
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { App } from '../../src/base/App'
import { createFakeApi } from '../../src/base/platform/fake'
import { createTauriApi, type Invoke } from '../../src/base/platform/tauri'

vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: vi.fn() }))

const ID = 'conv_AAAAAAAAAAAAAAAAAAAAAA'

describe('the chat window', () => {
  it('starts a new conversation for the same subject and keeps its work folder', async () => {
    window.__APP_CHAT__ = { id: ID, title: 'Trip to Busan', workspaceId: 'wks_example', context: { kind: 'doc', id: 'doc_4', title: 'Trip to Busan' }, quote: 'Old quote' }
    const f = createFakeApi({ lang: 'en', state: 'ready', stepMs: 0 })
    let stored = ID
    f.api.subjectChat = vi.fn(async (_subject, update) => {
      expect(_subject).toEqual({ kind: 'doc', id: 'doc_4' })
      if (update) {
        expect(update.expectedChatId).toBe(ID)
        expect(update.workspaceKey).toBe('docs/doc_4')
        stored = update.chatId
      }
      return { chatId: stored, title: 'Trip to Busan', workspaceKey: 'docs/doc_4', instructions: 'Help with the document' }
    })
    const start = vi.spyOn(f.api.agent, 'start')
    render(<App api={f.api} lang="en" screen="chat" />)
    fireEvent.click(screen.getByRole('button', { name: 'New conversation' }))
    await waitFor(() => expect(stored).not.toBe(ID))
    await waitFor(() => expect(screen.queryByTestId('mini-quote')).toBeNull())
    const box = within(screen.getByTestId('agent-mini-chat')).getByRole('textbox')
    box.textContent = 'Hello again'
    fireEvent.input(box)
    fireEvent.click(screen.getByRole('button', { name: 'Send' }))
    await waitFor(() => expect(start).toHaveBeenCalledWith(expect.objectContaining({ conversationId: stored, workspaceId: 'wks_example' })))
    delete window.__APP_CHAT__
  })

  it('starts the conversation in the work folder the app handed over, and shows that folder', async () => {
    window.__APP_CHAT__ = { id: ID, title: 'Trip to Busan', workspaceId: 'wks_example', context: { kind: 'doc', id: 'doc_4' } }
    const f = createFakeApi({ lang: 'en', state: 'ready', stepMs: 0 })
    const start = vi.spyOn(f.api.agent, 'start')
    render(<App api={f.api} lang="en" screen="chat" />)
    await screen.findByRole('combobox', { name: 'Work folder: example' })
    const box = within(screen.getByTestId('agent-mini-chat')).getByRole('textbox')
    box.textContent = 'Hello'
    fireEvent.input(box)
    fireEvent.click(await screen.findByRole('button', { name: 'Send' }))
    await waitFor(() => expect(start).toHaveBeenCalled())
    expect(start.mock.calls[0]![0]).toMatchObject({ conversationId: ID, workspaceId: 'wks_example' })
    delete window.__APP_CHAT__
  })

  it('takes a retarget only for the subject it shows, keeping its quote; with no window a retarget opens nothing', async () => {
    const subject = (id: string, conv: string, more: Record<string, unknown> = {}) => ({ id: conv, title: 'Trip to Busan', context: { kind: 'doc', id }, ...more })
    const f = createFakeApi({ lang: 'en', state: 'ready', stepMs: 0 })
    delete window.__APP_CHAT__
    await f.api.openChat(subject('doc_4', ID), true)
    expect(window.__APP_CHAT__).toBeUndefined()
    expect(f.calls.filter((c) => c.name === 'openChat').map((c) => c.args)).toEqual([{ ...subject('doc_4', ID), retarget: true }])

    await f.api.openChat(subject('doc_4', ID, { quote: 'Hotel' }))
    const start = vi.spyOn(f.api.agent, 'start')
    render(<App api={f.api} lang="en" screen="chat" />)
    expect((await screen.findByTestId('mini-quote')).textContent).toBe('Hotel')
    // Another subject's retarget is not this window's.
    await act(() => f.api.openChat(subject('doc_5', 'conv_CCCCCCCCCCCCCCCCCCCCCC', { workspaceId: 'wks_example' }), true))
    // This subject's: its new conversation and folder, and the quote stays.
    await act(() => f.api.openChat(subject('doc_4', 'conv_BBBBBBBBBBBBBBBBBBBBBB', { workspaceId: 'wks_example' }), true))
    await screen.findByRole('combobox', { name: 'Work folder: example' })
    expect(screen.getByTestId('mini-quote').textContent).toBe('Hotel')
    const box = within(screen.getByTestId('agent-mini-chat')).getByRole('textbox')
    box.textContent = 'Hello'
    fireEvent.input(box)
    fireEvent.click(await screen.findByRole('button', { name: 'Send' }))
    await waitFor(() => expect(start).toHaveBeenCalled())
    expect(start.mock.calls[0]![0]).toMatchObject({ conversationId: 'conv_BBBBBBBBBBBBBBBBBBBBBB', workspaceId: 'wks_example' })
    delete window.__APP_CHAT__
  })

  it('hands retarget to the app with the call, and nothing for an ordinary one', async () => {
    const f = createFakeApi()
    const ipc = vi.fn<Invoke>().mockResolvedValue(undefined)
    const api = createTauriApi(f.api.agent, f.api, ipc as Invoke)
    const chat = { id: ID, title: 't' }
    await api.openChat(chat)
    await api.openChat(chat, true)
    expect(ipc.mock.calls).toEqual([
      ['open_chat_window', { chat, retarget: false }],
      ['open_chat_window', { chat, retarget: true }],
    ])
  })

  it('asks the app to grow its window by a number, and the fake app does nothing', async () => {
    const f = createFakeApi()
    const ipc = vi.fn<Invoke>().mockResolvedValue(undefined)
    await createTauriApi(f.api.agent, f.api, ipc as Invoke).growChatWindow(22)
    expect(ipc.mock.calls).toEqual([['chat_window_grow', { extra: 22 }]])
    await f.api.growChatWindow(22)
    expect(f.calls.some((c) => c.name === 'growChatWindow')).toBe(false)
  })
})
