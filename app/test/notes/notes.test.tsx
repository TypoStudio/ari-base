// The notes sample, the window navigation, the runner guide window and the two window signals
// (`app-focus-conversation`, `app-show-accounts`), over the fake API.
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { App, type ScreenName } from '../../src/base/App'
import type { FakeState } from '../../src/base/platform/fake'
import { createTauriApi, type Invoke } from '../../src/base/platform/tauri'
import { setModules } from '../base/modules'
import { createFakeNotes } from '../../src/notes/fake'
import { notesPage } from '../../src/notes/page'
import { createTauriNotes } from '../../src/notes/tauri'
import { bodyField, lexical, typeAtEnd } from './editor'
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: vi.fn() }))

type Fake = ReturnType<typeof createFakeNotes>
/** The notes window, or one of the base's, over the sample's fake (the base's, with the notes). */
function show(page: ScreenName | 'notes', state: FakeState = 'ready', lang: 'ko' | 'en' = 'en') {
  const fake = createFakeNotes({ lang, state, stepMs: 0 })
  render(<NotesApp fake={fake} lang={lang} page={page} />)
  return fake
}
function NotesApp({ fake, lang, page }: { fake: Fake; lang: 'ko' | 'en'; page: ScreenName | 'notes' }) {
  if (page !== 'notes') return <App api={fake.api} lang={lang} screen={page} />
  const notes = notesPage(fake.notes)
  return (
    <App api={fake.api} lang={lang} astryx={notes.astryx}>
      {notes.render(fake.api)}
    </App>
  )
}
const click = async (name: string) => fireEvent.click(await screen.findByRole('button', { name }))
const opened = (f: Fake) => f.calls.filter((c) => c.name === 'openWindow').map((c) => c.args)
const row = async (title: string) => (await screen.findByRole('button', { name: new RegExp(`^(Pinned )?${title}`) })) as HTMLElement
const rowTitles = () =>
  [...document.querySelectorAll('.note-row .note-row-title')].map((e) => e.textContent ?? '')
const titleField = () => screen.getByRole('textbox', { name: 'Title' }) as HTMLInputElement
const updates = (f: Fake) => f.calls.filter((c) => c.name === 'updateNote').map((c) => c.args)
const type = (field: HTMLInputElement | { value: string }, value: string) =>
  field instanceof HTMLElement ? fireEvent.change(field, { target: { value } }) : act(() => void (field.value = value))

describe('notes window', () => {
  it('lists pinned notes first, then the last edited, and opens the first', async () => {
    show('notes')
    await row('Groceries')
    expect(rowTitles()).toEqual(['Reading list', 'Prepare next week’s talk', 'Groceries', 'Trip to Busan'])
    await waitFor(() => expect(titleField().value).toBe('Reading list'))
    expect(screen.getByLabelText('Pinned')).toBeTruthy()
  })

  it('detects a deleted file on focus and recreates it only when requested', async () => {
    const f = show('notes')
    await waitFor(() => expect(titleField().value).toBe('Reading list'))
    f.removeFile('note_3')
    act(() => window.dispatchEvent(new Event('focus')))
    await screen.findByText('The note file was deleted')
    expect(screen.getByRole('button', { name: 'Open conversation' }).getAttribute('aria-disabled')).toBe('true')
    expect(screen.queryByRole('textbox', { name: 'Body' })).toBeNull()
    expect(f.calls.some((c) => c.name === 'restoreNote')).toBe(false)
    fireEvent.change(screen.getByRole('textbox', { name: 'Content to recreate' }), { target: { value: 'New content' } })
    fireEvent.click(await row('Groceries'))
    await screen.findByText(/Check the content, then recreate the file/)
    expect((screen.getByRole('textbox', { name: 'Content to recreate' }) as HTMLTextAreaElement).value).toBe('New content')
    await click('Recreate file')
    await waitFor(() => expect(bodyField().value).toBe('New content'))
    expect(f.calls).toContainEqual({ name: 'restoreNote', args: { id: 'note_3', body: 'New content' } })
  })

  it('keeps unsaved text when the file disappears and allows deleting the note', async () => {
    const f = show('notes')
    await waitFor(() => expect(titleField().value).toBe('Reading list'))
    type(bodyField(), 'Unsaved text')
    f.removeFile('note_3')
    act(() => window.dispatchEvent(new Event('focus')))
    const recovery = await screen.findByRole('textbox', { name: 'Content to recreate' }) as HTMLTextAreaElement
    expect(recovery.value).toBe('Unsaved text')
    expect(f.calls.some((c) => c.name === 'restoreNote')).toBe(false)
    await click('Delete')
    fireEvent.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Delete' }))
    await waitFor(() => expect(rowTitles()).not.toContain('Reading list'))
  })

  it('keeps an unsaved title and body after explicitly recreating a missing file', async () => {
    const f = show('notes')
    await waitFor(() => expect(titleField().value).toBe('Reading list'))
    type(titleField(), 'Unsaved title')
    type(bodyField(), 'Unsaved body')
    f.removeFile('note_3')
    act(() => window.dispatchEvent(new Event('focus')))
    const recovery = await screen.findByRole('textbox', { name: 'Content to recreate' }) as HTMLTextAreaElement
    expect(recovery.value).toBe('Unsaved body')
    await click('Recreate file')
    await waitFor(async () => expect(await f.notes.getNote('note_3')).toMatchObject({ title: 'Unsaved title', body: 'Unsaved body', fileMissing: false }), { timeout: 3000 })
  })

  it('reads external changes on focus without replacing unsaved text', async () => {
    const f = show('notes')
    await waitFor(() => expect(titleField().value).toBe('Reading list'))
    await f.notes.updateNote('note_3', { body: 'Changed elsewhere' })
    act(() => window.dispatchEvent(new Event('focus')))
    await waitFor(() => expect(bodyField().value).toBe('Changed elsewhere'))
    type(bodyField(), 'My unsaved text')
    await f.notes.updateNote('note_3', { body: 'Another external change' })
    act(() => window.dispatchEvent(new Event('focus')))
    await act(async () => {})
    expect(bodyField().value).toBe('My unsaved text')
  })

  it('shows the current note information and opens its conversation without a quote', async () => {
    const f = show('notes')
    await waitFor(() => expect(titleField().value).toBe('Reading list'))
    const note = await f.notes.getNote('note_3')
    expect(screen.getByText(`Created ${new Date(note.createdAt).toLocaleDateString('en')}`)).toBeTruthy()
    expect(screen.getByText(`Size ${new TextEncoder().encode(note.body).length} B`)).toBeTruthy()
    type(bodyField(), '한글')
    expect(screen.getByText('Size 6 B')).toBeTruthy()
    await click('Open conversation')
    await waitFor(() => expect(f.calls.some((c) => c.name === 'openChat')).toBe(true))
    const call = f.calls.find((c) => c.name === 'openChat')?.args as { quote?: string }
    expect(call.quote).toBeUndefined()
    expect(updates(f).at(-1)).toMatchObject({ id: note.id, body: '한글' })
  })

  it('makes a note, names it and writes its Markdown body after a pause in typing', async () => {
    const f = show('notes')
    await row('Groceries')
    await click('New note')
    await waitFor(() => expect(titleField().value).toBe('Untitled'))
    type(titleField(), 'Call the plumber')
    type(bodyField(), '- [ ] kitchen tap\n- [ ] **bathroom**\n')
    expect(screen.getByText('Edited')).toBeTruthy()
    await waitFor(() => expect(screen.getByText('Saved')).toBeTruthy(), { timeout: 3000 })
    const last = updates(f).at(-1) as { title?: string; body?: string }
    expect(last).toMatchObject({ title: 'Call the plumber', body: '- [ ] kitchen tap\n- [ ] **bathroom**\n' })
    await waitFor(() => expect(rowTitles()[1]).toBe('Call the plumber'), { timeout: 3000 })
  })

  it('brings Markdown files in as notes — the file’s name the title, its text the body — and opens the last', async () => {
    const f = show('notes')
    await row('Groceries')
    const input = screen.getByTestId('import-input') as HTMLInputElement
    expect(screen.getByRole('button', { name: 'Import Markdown files' })).toBeTruthy()
    const file = (name: string, text: string) => new File([text], name, { type: 'text/markdown' })
    fireEvent.change(input, { target: { files: [file('Plan.md', '\uFEFF# Plan\r\n\r\n- one\r\n'), file('notes.for.later.markdown', 'Later')] } })
    await waitFor(() => expect(titleField().value).toBe('notes.for.later'))
    await waitFor(() => expect(rowTitles()).toContain('Plan'))
    const rows = (await f.notes.listNotes()).filter((n) => ['Plan', 'notes.for.later'].includes(n.title))
    const stored = await Promise.all(rows.map((n) => f.notes.getNote(n.id)))
    expect(stored.map((n) => [n.title, n.body]).sort()).toEqual([['Plan', '# Plan\n\n- one\n'], ['notes.for.later', 'Later']])
    expect(bodyField().value).toContain('Later')
  })

  it('refuses a file longer than a note holds, and says which', async () => {
    const f = show('notes')
    await row('Groceries')
    fireEvent.change(screen.getByTestId('import-input'), { target: { files: [new File(['x'.repeat(100_001)], 'Big.md')] } })
    expect(await screen.findByText(/Big\.md/)).toBeTruthy()
    expect(await f.notes.listNotes()).toHaveLength(4)
  })

  it('keeps the last keystrokes when another note is opened at once', async () => {
    const f = show('notes')
    await waitFor(() => expect(titleField().value).toBe('Reading list'))
    type(bodyField(), 'first')
    type(bodyField(), 'first, then the last keystroke')
    fireEvent.click(await row('Groceries'))
    await waitFor(() => expect(titleField().value).toBe('Groceries'))
    expect(updates(f)).toEqual([{ id: 'note_3', body: 'first, then the last keystroke' }])
    fireEvent.click(await row('Reading list'))
    await waitFor(() => expect(bodyField().value).toBe('first, then the last keystroke'))
  })

  it('writes at once when the window is hidden or closed, not after the pause', async () => {
    const f = show('notes')
    await waitFor(() => expect(titleField().value).toBe('Reading list'))
    type(bodyField(), 'typed just before closing')
    act(() => void window.dispatchEvent(new Event('blur')))
    await waitFor(() => expect(updates(f)).toEqual([{ id: 'note_3', body: 'typed just before closing' }]))
    type(bodyField(), 'and before hiding')
    act(() => void window.dispatchEvent(new Event('pagehide')))
    await waitFor(() => expect(updates(f)).toHaveLength(2))
  })

  it('does not write a blank title, and writes the body beside it', async () => {
    const f = show('notes')
    await waitFor(() => expect(titleField().value).toBe('Reading list'))
    type(titleField(), '   ')
    type(bodyField(), 'body only')
    act(() => void window.dispatchEvent(new Event('blur')))
    await waitFor(() => expect(updates(f)).toEqual([{ id: 'note_3', body: 'body only' }]))
  })

  it('pins and unpins: a pinned note goes first, and pinning is not an edit', async () => {
    const f = show('notes')
    fireEvent.click(await row('Trip to Busan'))
    await waitFor(() => expect(titleField().value).toBe('Trip to Busan'))
    const pin = () => screen.getByRole('button', { name: 'Pin' })
    expect(pin().getAttribute('aria-pressed')).toBe('false')
    await click('Pin')
    await waitFor(() => expect(rowTitles().slice(0, 2)).toEqual(['Reading list', 'Trip to Busan']))
    expect(updates(f)).toEqual([{ id: 'note_4', pinned: true }])
    // The same button, pressed: it unpins.
    await waitFor(() => expect(pin().getAttribute('aria-pressed')).toBe('true'))
    await click('Pin')
    await waitFor(() => expect(rowTitles().at(-1)).toBe('Trip to Busan'))
    expect(pin().getAttribute('aria-pressed')).toBe('false')
  })

  it('puts note information, conversation, and tools above the title', async () => {
    show('notes')
    await waitFor(() => expect(titleField().value).toBe('Reading list'))
    const head = titleField().closest('header')!
    const actions = head.querySelector('.note-tools')!
    expect(within(actions as HTMLElement).getAllByRole('button').map((b) => b.getAttribute('aria-label'))).toEqual([
      'Pin',
      'Choose a work folder',
      'Delete',
    ])
    const toolbar = head.querySelector('.note-toolbar')!
    expect(within(toolbar.querySelector('.note-info') as HTMLElement).getByRole('status').textContent).toBe('Saved')
    expect(within(toolbar as HTMLElement).getByRole('button', { name: 'Open conversation' })).toBeTruthy()
    expect(toolbar.nextElementSibling?.querySelector('input')).toBe(titleField())
    expect(titleField().closest('.note-title-fit')?.getAttribute('data-text')).toBe('Reading list')
  })

  it('deletes a note only after the confirmation', async () => {
    const f = show('notes')
    fireEvent.click(await row('Groceries'))
    await waitFor(() => expect(titleField().value).toBe('Groceries'))
    await click('Delete')
    fireEvent.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Cancel' }))
    expect(f.calls.some((c) => c.name === 'deleteNote')).toBe(false)
    await click('Delete')
    fireEvent.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Delete' }))
    await waitFor(() => expect(rowTitles()).not.toContain('Groceries'))
    expect(f.calls).toContainEqual({ name: 'deleteNote', args: 'note_1' })
    // The list's first note opens in its place.
    await waitFor(() => expect(titleField().value).toBe('Reading list'))
  })

  it('searches titles and bodies, and says when nothing matches', async () => {
    show('notes')
    await row('Groceries')
    const search = screen.getByRole('searchbox', { name: 'Search notes' })
    fireEvent.change(search, { target: { value: 'EGGS' } })
    await waitFor(() => expect(rowTitles()).toEqual(['Groceries']))
    fireEvent.change(search, { target: { value: 'nothing like this' } })
    await screen.findByText('No matching notes')
    fireEvent.change(search, { target: { value: '' } })
    await waitFor(() => expect(rowTitles()).toHaveLength(4))
  })

  it('searches in Korean', async () => {
    show('notes', 'ready', 'ko')
    await screen.findByRole('button', { name: /장 볼 것/ })
    fireEvent.change(screen.getByRole('searchbox', { name: '메모 검색' }), { target: { value: '숙소' } })
    await waitFor(() => expect(rowTitles()).toEqual(['여행 계획']))
  })

  it('says there are no notes yet, and that the note opens on the right', async () => {
    show('notes', 'empty')
    await screen.findByText('No notes yet')
    expect(screen.getByText('Your note opens here')).toBeTruthy()
  })

  it('reads the list again when the agent adds a note in any conversation', async () => {
    const f = show('notes')
    await row('Groceries')
    const id = await f.api.agent.start({ context: { kind: 'note', id: 'note_1', title: 'Groceries' } })
    await act(() => f.api.agent.send(id, 'add a note'))
    await waitFor(() => expect(f.api.agent.conversation(id).getSnapshot()?.permissions).toHaveLength(1))
    const request = f.api.agent.conversation(id).getSnapshot()!.permissions[0]!
    await act(() => f.api.agent.respond(id, request.id, 'allow_once'))
    await waitFor(() => expect(rowTitles().some((t) => t.startsWith('Follow-up'))).toBe(true))
  })

  it('keeps the editor, its text and the caret through typing and the autosave', async () => {
    const f = show('notes')
    await waitFor(() => expect(titleField().value).toBe('Reading list'))
    const editor = lexical('Body')
    const root = editor.getRootElement()
    const before = bodyField().value
    act(() => editor.focus())
    typeAtEnd(editor, ' typed')
    expect(screen.getByText('Edited')).toBeTruthy()
    typeAtEnd(editor, ' more')
    await waitFor(() => expect(screen.getByText('Saved')).toBeTruthy(), { timeout: 3000 })
    const stored = (updates(f).at(-1) as { body: string }).body
    expect(stored).toContain(' typed more')
    expect(stored).toContain('A Philosophy of Software Design typed more')
    expect(stored.split('\n')[0]).toBe(before.split('\n')[0])
    // The same editor, not one made again from what was saved.
    expect(lexical('Body')).toBe(editor)
    expect(editor.getRootElement()).toBe(root)
    expect(root?.isConnected).toBe(true)
    expect(bodyField().value).toBe(stored)
  })

  it('keeps what is typed while a changed note is being read', async () => {
    const f = show('notes')
    await waitFor(() => expect(titleField().value).toBe('Reading list'))
    const editor = lexical('Body')
    const read = f.notes.getNote
    let arrive = () => {}
    f.notes.getNote = (id) => new Promise((done) => (arrive = () => done(read(id))))
    await f.notes.updateNote('note_3', { body: 'changed by a tool' })
    act(() => void window.dispatchEvent(new Event('app-notes-changed')))
    typeAtEnd(editor, ' mine')
    await act(async () => arrive())
    expect(lexical('Body')).toBe(editor)
    expect(bodyField().value).toContain(' mine')
    await waitFor(() => expect(screen.getByText('Saved')).toBeTruthy(), { timeout: 3000 })
    expect((updates(f).at(-1) as { body: string }).body).toContain(' mine')
  })

  it('takes a changed open note as it is, unless it has edits of its own', async () => {
    const f = show('notes')
    await waitFor(() => expect(titleField().value).toBe('Reading list'))
    await f.notes.updateNote('note_3', { body: 'changed by a tool' })
    act(() => void window.dispatchEvent(new Event('app-notes-changed')))
    await waitFor(() => expect(bodyField().value).toBe('changed by a tool'))
    type(bodyField(), 'mine')
    await f.notes.updateNote('note_3', { body: 'changed again' })
    act(() => void window.dispatchEvent(new Event('app-notes-changed')))
    await act(async () => {})
    expect(bodyField().value).toBe('mine')
  })
})

describe('another memo tab', () => {
  it('leaves an open note that was deleted elsewhere, and keeps one that only failed to read', async () => {
    const f = show('notes')
    await waitFor(() => expect(titleField().value).toBe('Reading list'))
    // A read that fails for another reason changes nothing on screen.
    const read = f.notes.getNote
    f.notes.getNote = () => Promise.reject(new Error('unavailable: storage'))
    act(() => void window.dispatchEvent(new Event('app-notes-changed')))
    await act(async () => {})
    expect(titleField().value).toBe('Reading list')
    f.notes.getNote = read
    // Deleted in another tab: the pane lets go of it, so nothing is typed into a note that is gone.
    await f.notes.deleteNote('note_3')
    act(() => void window.dispatchEvent(new Event('app-notes-changed')))
    await screen.findByText('Choose a note')
    expect(screen.queryByDisplayValue('Reading list')).toBeNull()
  })
})

// happy-dom lays nothing out: the line's elements get a row of their own (a new one at each hover),
// and the pointer goes to its height — the line button picks a line by height.
let rowAt = 0
const hoverLine = (text: string) => {
  const root = lexical('Body').getRootElement()!
  const top = (rowAt += 100)
  for (let el: HTMLElement | null = within(root).getByText(text); el && el !== root; el = el.parentElement)
    el.getBoundingClientRect = () => ({ top, bottom: top + 20, left: 40, right: 600, width: 560, height: 20, x: 40, y: top, toJSON: () => ({}) })
  fireEvent.pointerMove(root, { clientY: top + 10 })
}

const guideHeading = { name: 'Set up a runner to start talking' }
const runnerWords = /runner|러너|에이전트|Claude Code|Ollama|OpenAI-compatible/i

describe('asking the agent from a line of the note', () => {
  const ASK = 'Ask the agent about this line'
  const openNote = async (title: string) => {
    fireEvent.click(await row(title))
    await waitFor(() => expect(titleField().value).toBe(title))
  }
  const askFrom = (text: string) => {
    hoverLine(text)
    fireEvent.click(screen.getByRole('button', { name: ASK }))
  }
  const chats = (f: Fake) =>
    f.calls.filter((c) => c.name === 'openChat').map((c) => c.args as { id: string; title: string; context: unknown; instructions: string; quote?: string; workspaceId?: string })
  const say = async (chat: HTMLElement, text: string) => {
    const box = within(chat).getByRole('textbox')
    box.textContent = text
    fireEvent.input(box)
    fireEvent.click(await within(chat).findByRole('button', { name: 'Send' }))
  }
  /** The memo window and the chat window side by side, as the app shows them: two pages on one app. */
  const withChatWindow = (f: Fake) => {
    // A window opened before any call: nothing was handed to its page.
    delete window.__APP_CHAT__
    const host = document.createElement('div')
    document.body.append(host)
    render(<App api={f.api} lang="en" screen="chat" />, { container: host })
    return host
  }

  it('chooses a folder from the small chat, updates the note, and keeps the unsent draft', async () => {
    const f = show('notes')
    const chat = withChatWindow(f)
    const start = vi.spyOn(f.api.agent, 'start')
    await openNote('Groceries')
    askFrom('Eggs')
    const box = await within(chat).findByRole('textbox')
    box.textContent = 'Keep this draft'
    fireEvent.input(box)
    fireEvent.click(await within(chat).findByRole('combobox', { name: 'Work folder: Default work folder' }))
    fireEvent.click(await screen.findByRole('option', { name: 'Choose folder…' }))
    await waitFor(async () => expect((await f.notes.getNote('note_1')).workspaceKey).toMatch(/^notes\/note_1\/conv_/))
    await waitFor(() => expect(within(chat).getByRole('textbox').textContent).toBe('Keep this draft'))
    expect(within(chat).getByTestId('mini-quote').textContent).toBe('Eggs')
    await waitFor(() => expect(screen.getByRole('button', { name: /^notes\/note_1\/conv_/ })).toBeTruthy())
    const key = (await f.notes.getNote('note_1')).workspaceKey
    const folder = (await f.api.agent.listWorkspaces()).find((item) => item.key === key)!
    fireEvent.click(within(chat).getByRole('button', { name: 'Send' }))
    await waitFor(() => expect(start).toHaveBeenCalledWith(expect.objectContaining({ workspaceId: folder.id })))
    chat.remove()
  })

  it('gives the hovered line its button, which opens the chat window on the note’s conversation with that line', async () => {
    const f = show('notes')
    await openNote('Groceries')
    expect(screen.queryByRole('button', { name: ASK })).toBeNull()

    askFrom('Eggs')

    await waitFor(() => expect(chats(f)).toHaveLength(1))
    const call = chats(f)[0]!
    expect(call).toMatchObject({ title: 'Groceries', context: { kind: 'note', id: 'note_1', title: 'Groceries' }, quote: 'Eggs' })
    expect(call.id).toMatch(/^conv_[A-Za-z0-9_-]{22}$/)
    // The agent is told which note by its id; the note's text is not in its instructions.
    expect(call.instructions).toContain('note_1')
    expect(call.instructions).not.toMatch(/Eggs|Milk/)
    // Nothing of the conversation is drawn in the memo window.
    expect(screen.queryByTestId('agent-mini-chat')).toBeNull()
  })

  it('makes the conversation’s id once and keeps it with the note: every later call names the same one', async () => {
    const f = show('notes')
    await openNote('Groceries')
    askFrom('Eggs')
    await waitFor(() => expect(chats(f)).toHaveLength(1))
    const id = chats(f)[0]!.id
    expect(f.calls.filter((c) => c.name === 'setNoteChat').map((c) => c.args)).toEqual([{ id: 'note_1', chatId: id }])

    askFrom('Milk')
    await waitFor(() => expect(chats(f)).toHaveLength(2))
    // Away and back: the note read from the store still has it.
    await openNote('Reading list')
    await openNote('Groceries')
    askFrom('Apples')
    await waitFor(() => expect(chats(f)).toHaveLength(3))

    expect(chats(f).map((c) => [c.id, c.quote])).toEqual([[id, 'Eggs'], [id, 'Milk'], [id, 'Apples']])
    expect(f.calls.filter((c) => c.name === 'setNoteChat')).toHaveLength(1)
    // Keeping it is not an edit of the note.
    expect(updates(f)).toEqual([])
    // Another note has a conversation of its own.
    await openNote('Reading list')
    askFrom('The Pragmatic Programmer')
    await waitFor(() => expect(chats(f)).toHaveLength(4))
    expect(chats(f)[3]!.id).not.toBe(id)
  })

  it('stores what was typed before the chat window opens, and opens nothing when it cannot be stored', async () => {
    const f = show('notes')
    await openNote('Groceries')
    typeAtEnd(lexical('Body'), ' and bread')
    askFrom('Eggs')
    await waitFor(() => expect(chats(f)).toHaveLength(1))
    const order = f.calls.map((c) => c.name).filter((n) => n === 'updateNote' || n === 'openChat')
    expect(order).toEqual(['updateNote', 'openChat'])
    expect(updates(f)).toEqual([{ id: 'note_1', body: '- Milk\n- Eggs\n- Apples and bread\n' }])

    f.notes.updateNote = () => Promise.reject(new Error('storage_locked'))
    typeAtEnd(lexical('Body'), ' and jam')
    askFrom('Milk')
    await screen.findByText(/storage_locked/)
    expect(chats(f)).toHaveLength(1)
  })

  it('the chat window starts the conversation with the first message, and the memo window shows the note as the agent rewrote it after the approval', async () => {
    const f = show('notes')
    const chat = withChatWindow(f)
    await openNote('Groceries')
    askFrom('Eggs')
    await within(chat).findByText('Groceries')
    expect(within(chat).getByTestId('mini-quote').textContent).toBe('Eggs')
    const id = chats(f)[0]!.id
    // Opening the window started nothing.
    expect(f.api.agent.sessions.getSnapshot().some((s) => s.id === id)).toBe(false)

    await say(chat, 'Please fix this line')

    await waitFor(() => expect(f.api.agent.sessions.getSnapshot().some((s) => s.id === id)).toBe(true))
    // The line went in the user's own message, as a quote.
    await waitFor(() => expect(chat.querySelector('.aui-msg-user blockquote')?.textContent).toContain('Eggs'))
    fireEvent.click(await within(chat).findByRole('button', { name: 'Allow once' }))

    await waitFor(() => expect(bodyField().value).toBe('- Milk\n- **Eggs**\n- Apples\n'))
    await within(chat).findByText('The note is changed.')
    // The same conversation takes the next line, after what was said before.
    askFrom('Milk')
    await waitFor(() => expect(within(chat).getByTestId('mini-quote').textContent).toBe('Milk'))
    await say(chat, 'What about this one?')
    await waitFor(() => expect(chat.querySelectorAll('.aui-msg-user')).toHaveLength(2))
    expect(f.api.agent.sessions.getSnapshot().filter((s) => s.context?.id === 'note_1')).toHaveLength(1)
    chat.remove()
  })

  it('holds the note still while the agent works on it, and gives it back afterwards', async () => {
    const f = show('notes')
    const chat = withChatWindow(f)
    await openNote('Groceries')
    const editable = () => lexical('Body').isEditable()
    expect(editable()).toBe(true)
    askFrom('Eggs')
    await within(chat).findByText('Groceries')
    await say(chat, 'Please fix this line')
    // The approval waits: nothing can be typed under the body the agent is about to replace.
    await within(chat).findByRole('button', { name: 'Allow once' })
    await waitFor(() => expect(editable()).toBe(false))
    expect(titleField().readOnly).toBe(true)
    expect(screen.getByText(/The agent is working on this note/)).toBeTruthy()
    // Another note is not held.
    await openNote('Reading list')
    expect(editable()).toBe(true)
    await openNote('Groceries')
    expect(editable()).toBe(false)

    fireEvent.click(within(chat).getByRole('button', { name: 'Allow once' }))

    await waitFor(() => expect(bodyField().value).toBe('- Milk\n- **Eggs**\n- Apples\n'))
    await waitFor(() => expect(editable()).toBe(true))
    expect(titleField().readOnly).toBe(false)
    chat.remove()
  })

  it('leaves the note as it was when the change is refused', async () => {
    const f = show('notes')
    const chat = withChatWindow(f)
    await openNote('Groceries')
    askFrom('Milk')
    await within(chat).findByText('Groceries')
    await say(chat, 'Please fix this line')
    fireEvent.click(await within(chat).findByRole('button', { name: 'Reject' }))
    await within(chat).findByText('I did not change the note.')
    expect(bodyField().value).toBe('- Milk\n- Eggs\n- Apples\n')
    chat.remove()
  })
})

  it('changes a note-linked full conversation folder through a new linked draft', async () => {
    const f = createFakeNotes({ lang: 'en', state: 'ready', stepMs: 0 })
    const id = 'conv_AAAAAAAAAAAAAAAAAAAAAA'
    await f.notes.setNoteChat('note_1', id)
    await f.api.agent.start({ conversationId: id, context: { kind: 'note', id: 'note_1', title: 'Groceries' } })
    const start = vi.spyOn(f.api.agent, 'start')
    render(<App api={f.api} screen="agent" lang="en" />)
    fireEvent.click(await screen.findByTestId(`session-${id}`))
    fireEvent.click(await screen.findByRole('combobox', { name: /^Work folder:/ }))
    fireEvent.click(await screen.findByRole('option', { name: 'Choose folder…' }))
    fireEvent.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Continue' }))
    await waitFor(async () => expect((await f.notes.getNote('note_1')).chatId).not.toBe(id))
    const note = await f.notes.getNote('note_1')
    const folder = (await f.api.agent.listWorkspaces()).find((w) => w.key === note.workspaceKey)!
    await screen.findByText(/Your first message starts the conversation/)
    const composer = await screen.findByRole('textbox')
    composer.textContent = 'Continue in this folder'
    fireEvent.input(composer)
    await click('Send')
    await waitFor(() => expect(start).toHaveBeenCalledWith(expect.objectContaining({ conversationId: note.chatId, workspaceId: folder.id })))
    expect(f.api.agent.sessions.getSnapshot().some((s) => s.id === id)).toBe(true)
  })

describe('a note’s work folder', () => {
  const FOLDER = 'Choose a work folder'
  type Topic = { id: string; instructions: string; workspaceId?: string; quote?: string; context?: unknown }
  const openNote = async (title: string) => {
    fireEvent.click(await row(title))
    await waitFor(() => expect(titleField().value).toBe(title))
  }
  /** The memo window over the fake, with its calls of `openChat` watched: the asks, and the turns (`retarget`). */
  const memo = async () => {
    const f = show('notes')
    const openChat = vi.spyOn(f.api, 'openChat')
    const calls = (retarget: boolean) =>
      openChat.mock.calls.filter((c) => !!(c as unknown[])[1] === retarget).map((c) => c[0] as Topic)
    await openNote('Groceries')
    return { f, asks: () => calls(false), turns: () => calls(true) }
  }
  const askNow = async (asks: () => Topic[]) => {
    hoverLine('Milk')
    const before = asks().length
    fireEvent.click(screen.getByRole('button', { name: 'Ask the agent about this line' }))
    await waitFor(() => expect(asks()).toHaveLength(before + 1))
    return asks().at(-1)!
  }
  const chatIds = (f: Fake) =>
    f.calls.filter((c) => c.name === 'setNoteChat').map((c) => c.args as { chatId: string; replace?: boolean })
  const started = (f: Fake, id: string) =>
    act(() => f.api.agent.start({ conversationId: id, context: { kind: 'note', id: 'note_1', title: 'Groceries' } }).then(() => {}))
  const startOver = async () => fireEvent.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Start over' }))

  it('is chosen in the app’s folder dialog, shows by name, and goes to the chat window with the note', async () => {
    const { f, asks, turns } = await memo()
    // No folder yet, and no conversation id: choosing one asks nothing and turns no chat window.
    await click(FOLDER)
    await screen.findByRole('button', { name: /^notes\/note_1\/conv_/ })
    expect(f.calls).toContainEqual({ name: 'registerFolder', args: { origin: 'app://bundled', key: expect.stringMatching(/^notes\/note_1\/conv_/) } })
    expect(screen.queryByRole('alertdialog')).toBeNull()
    expect(turns()).toEqual([])
    const call = await askNow(asks)
    const [folder] = (await f.api.agent.listWorkspaces()).filter((w) => w.key === (f.calls.find((c) => c.name === 'registerFolder')?.args as { key: string }).key)
    expect(call.workspaceId).toBe(folder!.id)
    expect(call.instructions).toMatch(/folder the user chose for this note/)
    // Another note has no folder of its own.
    await openNote('Reading list')
    expect(screen.getByRole('button', { name: FOLDER })).toBeTruthy()
  })

  it('gives a note with a conversation id a new one, though this window has not seen the conversation start', async () => {
    const { f, asks, turns } = await memo()
    const first = await askNow(asks)
    expect(first.workspaceId).toBeUndefined()
    // Started in the chat window, not yet in this window's list: no question, but a new id all the same.
    await click(FOLDER)
    await screen.findByRole('button', { name: /^notes\/note_1\/conv_/ })
    expect(screen.queryByRole('alertdialog')).toBeNull()
    await waitFor(() => expect(chatIds(f)).toHaveLength(2))
    expect(chatIds(f)[1]).toMatchObject({ replace: true })
    expect(chatIds(f)[1]!.chatId).not.toBe(first.id)
    // An open chat window on the note turns to it, with its folder, and no quote.
    await waitFor(() => expect(turns()).toHaveLength(1))
    expect(turns()[0]).toMatchObject({ id: chatIds(f)[1]!.chatId, context: { kind: 'note', id: 'note_1' }, workspaceId: expect.stringMatching(/^wks_/) })
    expect(turns()[0]!.quote).toBeUndefined()
  })

  it('starts the note’s conversation over, after the question, once the conversation had started', async () => {
    const { f, asks, turns } = await memo()
    const first = (await askNow(asks)).id
    await started(f, first)
    const register = vi.spyOn(f.api, 'registerFolder')

    await click(FOLDER)
    const question = await screen.findByRole('alertdialog')
    expect(question.textContent).toMatch(/in the folder you choose.*stays in the conversation window’s list, and can be continued there as before/)
    fireEvent.click(within(question).getByRole('button', { name: 'Cancel' }))
    expect(register).not.toHaveBeenCalled()

    await click(FOLDER)
    await startOver()
    await screen.findByRole('button', { name: /^notes\/note_1\/conv_/ })
    await waitFor(() => expect(chatIds(f)).toHaveLength(2))
    const second = chatIds(f)[1]!
    expect(second).toMatchObject({ replace: true })
    expect(second.chatId).not.toBe(first)
    const call = await askNow(asks)
    expect(call.id).toBe(second.chatId)
    expect(call.workspaceId).toMatch(/^wks_/)

    // Cleared, from the folder's menu: the question says the old conversation goes on in its own
    // folder (its registration stays); once more a new conversation, without a folder, and the chat
    // window turns to it.
    await started(f, call.id)
    const remove = vi.spyOn(f.api, 'removeFolder')
    fireEvent.click(await screen.findByRole('button', { name: /^notes\/note_1\/conv_/ }))
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Clear folder' }))
    expect((await screen.findByRole('alertdialog')).textContent).toMatch(/without a folder.*can be continued there in its own folder/)
    await startOver()
    await screen.findByRole('button', { name: FOLDER })
    expect(remove).not.toHaveBeenCalled()
    expect((await f.api.agent.listWorkspaces()).some((w) => w.id === call.workspaceId)).toBe(true)
    await waitFor(() => expect(chatIds(f)).toHaveLength(3))
    await waitFor(() => expect(turns().at(-1)?.id).toBe(chatIds(f)[2]!.chatId))
    expect(turns().at(-1)!.workspaceId).toBeUndefined()
    const third = await askNow(asks)
    expect(third.id).toBe(chatIds(f)[2]!.chatId)
    expect(third.workspaceId).toBeUndefined()
  })

  it('cannot be changed while the agent works on the note', async () => {
    const { f, asks } = await memo()
    const chat = document.createElement('div')
    document.body.append(chat)
    delete window.__APP_CHAT__
    render(<App api={f.api} lang="en" screen="chat" />, { container: chat })
    await askNow(asks)
    const box = await within(chat).findByRole('textbox')
    box.textContent = 'Please fix this line'
    fireEvent.input(box)
    fireEvent.click(await within(chat).findByRole('button', { name: 'Send' }))
    // Waiting for the approval: the folder stays as it is.
    await within(chat).findByRole('button', { name: 'Allow once' })
    const off = () => {
      const b = screen.getByRole('button', { name: FOLDER }) as HTMLButtonElement
      return b.disabled || b.getAttribute('aria-disabled') === 'true'
    }
    await waitFor(() => expect(off()).toBe(true))
    const register = vi.spyOn(f.api, 'registerFolder')
    fireEvent.click(screen.getByRole('button', { name: FOLDER }))
    await act(async () => {})
    expect(register).not.toHaveBeenCalled()
    fireEvent.click(within(chat).getByRole('button', { name: 'Reject' }))
    await waitFor(() => expect(off()).toBe(false))
    chat.remove()
  })

  it('a tab with unsaved edits asks on the conversation another tab gave the note', async () => {
    const { f, asks } = await memo()
    await askNow(asks)
    // Another tab started the note over: this one heard nothing, and has typing of its own.
    const other = 'conv_BBBBBBBBBBBBBBBBBBBBBB'
    await f.notes.setNoteChat('note_1', other, true)
    typeAtEnd(lexical('Body'), ' and bread')
    expect((await askNow(asks)).id).toBe(other)
  })

  it('changes nothing, and says nothing, when the folder dialog is cancelled — and leaves no empty workspace', async () => {
    const { f } = await memo()
    // The app makes the workspace's row before its dialog: a cancelled first choice leaves it without a folder.
    let rows: Array<{ id: string; key: string; hasRoot: boolean }> = []
    vi.spyOn(f.api.agent, 'listWorkspaces').mockImplementation(async () => [...rows])
    const remove = vi.spyOn(f.api, 'removeFolder').mockImplementation(async (id) => void (rows = rows.filter((r) => r.id !== id)))
    f.api.registerFolder = (key) => { rows = [{ id: 'wks_empty', key, hasRoot: false }]; return Promise.reject(Object.assign(new Error('cancelled'), { rejectionCode: 'native_confirm_required' })) }
    await click(FOLDER)
    await waitFor(() => expect(remove).toHaveBeenCalledWith('wks_empty'))
    expect(screen.getByRole('button', { name: FOLDER })).toBeTruthy()
    expect(screen.queryByText('Could not finish')).toBeNull()
  })

  it('goes with its note when the note is deleted, an empty row too', async () => {
    const { f } = await memo()
    await click(FOLDER)
    await screen.findByRole('button', { name: /^notes\/note_1\/conv_/ })
    const remove = vi.spyOn(f.api, 'removeFolder')
    await click('Delete')
    fireEvent.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Delete' }))
    await waitFor(() => expect(remove).toHaveBeenCalledTimes(1))
    expect((await f.api.agent.listWorkspaces()).some((w) => w.key.startsWith('notes/note_1/'))).toBe(false)
    // A note whose row has no folder: still removed, by its key.
    fireEvent.click(await row('Trip to Busan'))
    await waitFor(() => expect(titleField().value).toBe('Trip to Busan'))
    const rows = [{ id: 'wks_empty4', key: 'notes/note_4', hasRoot: false }]
    vi.spyOn(f.api.agent, 'listWorkspaces').mockImplementation(async () => [...rows])
    await click('Delete')
    fireEvent.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Delete' }))
    await waitFor(() => expect(remove).toHaveBeenCalledWith('wks_empty4'))
  })

  it('takes every folder it ever had when the note is deleted, and no other note’s', async () => {
    const { f, turns } = await memo()
    const keys = async () => (await f.api.agent.listWorkspaces()).map((w) => w.key)
    const before = await keys()
    // Not this note's: another note's folders, and those of a note whose id begins with this one's.
    const others = ['notes/note_12', 'notes/note_12/conv_AAAAAAAAAAAAAAAAAAAAAA', 'notes/note_2/conv_BBBBBBBBBBBBBBBBBBBBBB']
    // This note's too: a row under its bare key, as a note that never changed folders has.
    for (const key of [...others, 'notes/note_1']) await f.api.registerFolder(key)
    const own = async () => (await keys()).filter((k) => k.startsWith('notes/note_1/'))
    const shown = async () => screen.findByRole('button', { name: new RegExp(`^${(await own()).at(-1)}`) })
    // Chosen, then changed twice: every change registers a key of its own, and the earlier ones stay.
    await click(FOLDER)
    await waitFor(async () => expect(await own()).toHaveLength(1))
    for (const n of [2, 3]) {
      await act(async () => {})
      fireEvent.click(await shown())
      fireEvent.click(await screen.findByRole('menuitem', { name: 'Change folder' }))
      await waitFor(async () => expect(await own()).toHaveLength(n))
      await waitFor(() => expect(turns()).toHaveLength(n - 1))
    }
    await act(async () => {})
    await shown()
    await click('Delete')
    fireEvent.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Delete' }))
    await waitFor(async () => expect(await keys()).not.toContain('notes/note_1'))
    expect(await keys()).toEqual([...before, ...others])
  })
})

describe('the chat window', () => {
  it('waits for a call, and shows the one its page was opened with', async () => {
    delete window.__APP_CHAT__
    const empty = show('chat')
    await screen.findByText('The conversation opens here')
    empty.api.agent.dispose()
    document.body.innerHTML = ''

    window.__APP_CHAT__ = { id: 'conv_AAAAAAAAAAAAAAAAAAAAAA', title: 'Trip to Busan', quote: 'Hotel', context: { kind: 'note', id: 'note_4' } }
    show('chat')
    await screen.findByText('Trip to Busan')
    expect(screen.getByTestId('mini-quote').textContent).toBe('Hotel')
    // Something that is not a call changes nothing.
    act(() => void window.dispatchEvent(new CustomEvent('app-chat', { detail: { title: 'no id' } })))
    expect(screen.getByTestId('mini-quote').textContent).toBe('Hotel')
    delete window.__APP_CHAT__
  })
})

describe('the memo window keeps agent setup out of the editor', () => {
  it.each(['ready', 'no-runner'] as const)('with %s, in English and Korean', async (state) => {
    for (const lang of ['en', 'ko'] as const) {
      const f = show('notes', state, lang)
      await screen.findByRole('button', { name: lang === 'ko' ? '새 메모' : 'New note' })
      await act(async () => {})
      expect(document.body.textContent).not.toMatch(runnerWords)
      expect(document.body.textContent).not.toMatch(/agent|에이전트|Summar|요약/i)
      expect(screen.queryByRole('navigation')).toBeNull()
      f.api.agent.dispose()
      document.body.innerHTML = ''
    }
  })
})

describe('runner guide window', () => {
  it('says what a runner is, leads to the accounts section and then closes', async () => {
    const f = show('guide', 'no-runner')
    await screen.findByRole('heading', guideHeading)
    expect(screen.getByText(/OpenAI-compatible server is added there/)).toBeTruthy()
    expect(screen.queryByRole('navigation', { name: 'App windows' })).toBeNull()
    await click('Set up a runner')
    await waitFor(() => expect(f.calls.some((c) => c.name === 'closeRunnerGuide')).toBe(true))
    expect(opened(f)).toEqual([{ window: 'settings', section: 'accounts' }])
  })

  it('is dismissed for now with Not now', async () => {
    const f = show('guide', 'no-runner')
    await click('Not now')
    await waitFor(() => expect(f.calls.filter((c) => c.name === 'closeRunnerGuide')).toHaveLength(1))
    expect(opened(f)).toEqual([])
  })

  it('closes itself once a runner is usable: at once, or on coming back to it', async () => {
    const ready = show('guide', 'ready')
    await waitFor(() => expect(ready.calls.some((c) => c.name === 'closeRunnerGuide')).toBe(true))
    document.body.innerHTML = ''

    const f = show('guide', 'no-runner')
    await screen.findByRole('heading', guideHeading)
    await act(async () => {})
    expect(f.calls.some((c) => c.name === 'closeRunnerGuide')).toBe(false)
    f.connectRunner()
    act(() => void window.dispatchEvent(new Event('focus')))
    await waitFor(() => expect(f.calls.some((c) => c.name === 'closeRunnerGuide')).toBe(true))
  })

  it('reads in Korean', async () => {
    show('guide', 'no-runner', 'ko')
    await screen.findByRole('heading', { name: '대화하려면 에이전트를 연결하십시오' })
    expect(screen.getByRole('button', { name: '에이전트 연결하기' })).toBeTruthy()
    expect(screen.getByRole('button', { name: '나중에' })).toBeTruthy()
  })
})

describe('the agent window without a runner', () => {
  it('keeps its own pointer in the empty state instead of a dead composer', async () => {
    show('agent', 'no-runner')
    await screen.findByRole('heading', guideHeading)
    expect(screen.queryByText('What would you like to work on?')).toBeNull()
  })

  it('opens the runner guide window when a conversation is asked for, and starts nothing', async () => {
    const f = show('agent', 'no-runner')
    const start = vi.spyOn(f.api.agent, 'start')
    await screen.findByRole('heading', guideHeading)
    await click('New conversation')
    await waitFor(() => expect(opened(f)).toEqual([{ window: 'guide' }]))
    expect(start).not.toHaveBeenCalled()
  })

  it('is not pointed at the guide while the app is still connecting', async () => {
    const f = createFakeNotes({ lang: 'en', state: 'no-runner', stepMs: 0 })
    const direct = f.api.agent.target.getSnapshot()
    let view = { ...direct, status: 'connecting' as typeof direct.status }
    const listeners = new Set<() => void>()
    const target = {
      subscribe: (l: () => void) => (listeners.add(l), () => void listeners.delete(l)),
      getSnapshot: () => view,
    }
    const probe = vi.spyOn(f.api.agent, 'probeRunners')
    render(<App api={{ ...f.api, agent: { ...f.api.agent, target } }} lang="en" screen="agent" />)
    await act(async () => {})
    expect(probe).not.toHaveBeenCalled()
    expect(screen.queryByRole('heading', guideHeading)).toBeNull()
    act(() => {
      view = direct
      for (const l of listeners) l()
    })
    await screen.findByRole('heading', guideHeading)
  })
})

describe('window navigation and signals', () => {
  it.each(['agent', 'settings'] as const)('the %s window reaches the other through open_app_window, and does not list the app’s own window', async (page) => {
    const f = show(page)
    const bar = await screen.findByRole('navigation', { name: 'App windows' })
    expect(within(bar).getAllByRole('button').map((b) => b.textContent)).toEqual(['Conversations', 'Settings'])
    for (const name of ['Conversations', 'Settings']) fireEvent.click(within(bar).getByRole('button', { name }))
    await waitFor(() => expect(opened(f)).toHaveLength(1))
    expect(opened(f).map((a) => (a as { window: string }).window)).toEqual(['agent', 'settings'].filter((w) => w !== page))
  })

  // With the `servers` module each opens as a tab of the server window instead, and keeps its bar.
  it.each(['agent', 'settings'] as const)('on macOS the %s window has no bar: the two are native tabs', async (page) => {
    const agent = vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15')
    try {
      for (const [modules, bar] of [[[], false], [['servers'], true]] as const) {
        setModules(modules)
        const { unmount } = render(<App api={createFakeNotes({ lang: 'en', stepMs: 0 }).api} lang="en" screen={page} />)
        // The bar is drawn with the page, so its absence is already settled.
        expect(document.querySelector('.bundled-app')).toBeTruthy()
        expect(screen.queryByRole('navigation', { name: 'App windows' }) !== null, `modules ${modules}`).toBe(bar)
        unmount()
      }
    } finally {
      agent.mockRestore()
    }
  })

  it('the memo window keeps the open note’s title in document.title, for its tab', async () => {
    const f = show('notes')
    const first = (await f.notes.listNotes(''))[0]!
    await waitFor(() => expect(document.title).toBe(first.title))
  })

  it('the agent window opens settings for AgentSide.openSettings', async () => {
    const f = createFakeNotes({ lang: 'en', stepMs: 0 })
    await f.api.agent.openSettings()
    expect(opened(f)).toEqual([{ window: 'settings' }])
  })

  it('selects the conversation the app asked for, once the list has it', async () => {
    const f = createFakeNotes({ lang: 'en', state: 'empty', stepMs: 0 })
    // The id a note's "talk" will get: the request arrives before the conversation is listed.
    let id = ''
    const start = f.api.agent.start
    window.__APP_FOCUS_CONVERSATION__ = 'pending'
    try {
      render(<App api={f.api} lang="en" screen="agent" />)
      await screen.findByText('What would you like to work on?')
      await act(async () => {
        id = await start({ context: { kind: 'note', id: 'note_9', title: 'Later' } })
        window.dispatchEvent(new CustomEvent('app-focus-conversation', { detail: id }))
      })
      await screen.findByTestId('agent-chat')
      expect(screen.getAllByText('Later').length).toBeGreaterThan(0)
    } finally {
      delete window.__APP_FOCUS_CONVERSATION__
    }
  })

  it('honours the focus set by the window’s initialization script', async () => {
    window.__APP_FOCUS_CONVERSATION__ = 'seed-2'
    try {
      show('agent')
      await screen.findByTestId('agent-chat')
      expect(screen.getAllByText('Meeting notes, tidied').length).toBeGreaterThan(0)
    } finally {
      delete window.__APP_FOCUS_CONVERSATION__
    }
  })

  it('opens the accounts section from the native flag and event', async () => {
    window.__APP_SHOW_ACCOUNTS__ = true
    try {
      show('settings')
      await screen.findByRole('button', { name: 'Add AI agent' })
      await click('General')
      expect(screen.queryByRole('button', { name: 'Add AI agent' })).toBeNull()
      act(() => window.dispatchEvent(new Event('app-show-accounts')))
      expect(screen.getByRole('button', { name: 'Add AI agent' })).toBeTruthy()
    } finally {
      delete window.__APP_SHOW_ACCOUNTS__
    }
  })

  it('adds an OpenAI-compatible server by its address and key', async () => {
    const f = show('settings')
    const add = vi.spyOn(f.api, 'addAccount')
    await click('AI agents')
    await click('Add AI agent')
    fireEvent.click(await screen.findByRole('radio', { name: 'Manual' }))
    fireEvent.click(await screen.findByRole('combobox', { name: 'Provider' }))
    fireEvent.click(await screen.findByRole('option', { name: 'OpenAI-compatible server (address and API key)' }))
    const endpoint = screen.getByRole('textbox', { name: 'Endpoint' }) as HTMLInputElement
    expect(endpoint.placeholder).toBe('http://127.0.0.1:8317/v1')
    fireEvent.change(screen.getByRole('textbox', { name: 'Display name' }), { target: { value: 'Local proxy' } })
    fireEvent.change(endpoint, { target: { value: 'http://127.0.0.1:8317/v1' } })
    fireEvent.change(screen.getByLabelText('API key'), { target: { value: 'sk-local' } })
    await click('Save')
    await waitFor(() =>
      expect(add).toHaveBeenCalledWith({
        provider: 'openai-compat',
        name: 'Local proxy',
        endpoint: 'http://127.0.0.1:8317/v1',
        credential: 'sk-local',
      }),
    )
  })
})

describe('optional modules', () => {
  const serverWords = /standalone|단독버전|server list|서버 목록|Keep window sign-ins|Connected screens|창의 로그인 유지|연결된 화면/i

  it('a default build shows nothing of servers or the standalone on its own windows', async () => {
    setModules([])
    for (const lang of ['en', 'ko'] as const) {
      for (const page of ['notes', 'agent', 'settings'] as const) {
        const f = show(page, 'ready', lang)
        await act(async () => {})
        await waitFor(() => expect(document.body.textContent).not.toBe(''))
        if (page === 'settings') await screen.findByRole('switch', { name: lang === 'ko' ? '로그인 시 자동 시작' : 'Start at login' })
        expect(document.body.textContent).not.toMatch(serverWords)
        f.api.agent.dispose()
        document.body.innerHTML = ''
      }
    }
  })

  it('with the modules on, home keeps its standalone entry', async () => {
    setModules(['servers', 'standalone'])
    show('home')
    await screen.findByRole('button', { name: 'Manage standalone' })
  })

  it('with servers alone, home has no standalone card', async () => {
    setModules(['servers'])
    show('home')
    await screen.findByRole('textbox', { name: 'Server address' })
    expect(screen.queryByRole('button', { name: 'Manage standalone' })).toBeNull()
  })
})

it('binds the window and notes commands with the contract’s argument shapes', async () => {
  const f = createFakeNotes()
  const ipc = vi.fn<Invoke>().mockResolvedValue(null)
  const api = createTauriApi(f.api.agent, f.api, ipc as Invoke)
  const notes = createTauriNotes(ipc as Invoke)
  await api.openWindow('agent', { conversationId: 'conv_abc' })
  await api.openWindow('settings', { section: 'accounts' })
  await api.openWindow('notes')
  await notes.listNotes()
  await notes.listNotes('  장보기 ')
  await notes.getNote('n1')
  await notes.addNote({ title: 'T' })
  await notes.updateNote('n1', { body: '# x', pinned: true })
  await notes.deleteNote('n1')
  await notes.setNoteChat('n1', 'conv_x')
  await notes.setNoteChat('n1', 'conv_y', true)
  await api.openWindow('guide')
  await api.runnerStatus()
  await api.closeRunnerGuide()
  expect(ipc.mock.calls).toEqual([
    ['open_app_window', { window: 'agent', section: null, conversationId: 'conv_abc' }],
    ['open_app_window', { window: 'settings', section: 'accounts', conversationId: null }],
    ['open_app_window', { window: 'notes', section: null, conversationId: null }],
    ['notes_list', { query: null }],
    ['notes_list', { query: '장보기' }],
    ['notes_get', { id: 'n1' }],
    ['notes_add', { input: { title: 'T' } }],
    ['notes_update', { id: 'n1', patch: { body: '# x', pinned: true } }],
    ['notes_delete', { id: 'n1' }],
    ['notes_set_chat', { id: 'n1', chatId: 'conv_x', replace: false }],
    ['notes_set_chat', { id: 'n1', chatId: 'conv_y', replace: true }],
    ['open_app_window', { window: 'guide', section: null, conversationId: null }],
    ['runner_guide_status'],
    ['runner_guide_close'],
  ])
})
