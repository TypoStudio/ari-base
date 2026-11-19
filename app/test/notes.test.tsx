// The notes sample, the window navigation, the runner guide window and the two window signals
// (`app-focus-conversation`, `app-show-accounts`), over the fake API.
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { App, type ScreenName } from '../src/App'
import { createFakeApi, type FakeState } from '../src/platform/fake'
import { createTauriApi, type Invoke } from '../src/platform/tauri'
import { setModules } from './modules'
import { bodyField, lexical, typeAtEnd } from './editor'
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: vi.fn() }))

function show(page: ScreenName, state: FakeState = 'ready', lang: 'ko' | 'en' = 'en') {
  const fake = createFakeApi({ lang, state, stepMs: 0 })
  render(<App api={fake.api} lang={lang} screen={page} />)
  return fake
}
const click = async (name: string) => fireEvent.click(await screen.findByRole('button', { name }))
const opened = (f: ReturnType<typeof createFakeApi>) => f.calls.filter((c) => c.name === 'openWindow').map((c) => c.args)
const row = async (title: string) => (await screen.findByRole('button', { name: new RegExp(`^(Pinned )?${title}`) })) as HTMLElement
const rowTitles = () =>
  [...document.querySelectorAll('.note-row .note-row-title')].map((e) => e.textContent ?? '')
const titleField = () => screen.getByRole('textbox', { name: 'Title' }) as HTMLInputElement
const updates = (f: ReturnType<typeof createFakeApi>) => f.calls.filter((c) => c.name === 'updateNote').map((c) => c.args)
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
    await click('Pin')
    await waitFor(() => expect(rowTitles().slice(0, 2)).toEqual(['Reading list', 'Trip to Busan']))
    expect(updates(f)).toEqual([{ id: 'note_4', pinned: true }])
    await click('Unpin')
    await waitFor(() => expect(rowTitles().at(-1)).toBe('Trip to Busan'))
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
    const read = f.api.getNote
    let arrive = () => {}
    f.api.getNote = (id) => new Promise((done) => (arrive = () => done(read(id))))
    await f.api.updateNote('note_3', { body: 'changed by a tool' })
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
    await f.api.updateNote('note_3', { body: 'changed by a tool' })
    act(() => void window.dispatchEvent(new Event('app-notes-changed')))
    await waitFor(() => expect(bodyField().value).toBe('changed by a tool'))
    type(bodyField(), 'mine')
    await f.api.updateNote('note_3', { body: 'changed again' })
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
    const read = f.api.getNote
    f.api.getNote = () => Promise.reject(new Error('unavailable: storage'))
    act(() => void window.dispatchEvent(new Event('app-notes-changed')))
    await act(async () => {})
    expect(titleField().value).toBe('Reading list')
    f.api.getNote = read
    // Deleted in another tab: the pane lets go of it, so nothing is typed into a note that is gone.
    await f.api.deleteNote('note_3')
    act(() => void window.dispatchEvent(new Event('app-notes-changed')))
    await screen.findByText('Choose a note')
    expect(screen.queryByDisplayValue('Reading list')).toBeNull()
  })
})

const guideHeading = { name: 'Set up a runner to start talking' }
const runnerWords = /runner|러너|에이전트|Claude Code|Ollama|OpenAI-compatible/i

describe('asking the agent from a line of the note', () => {
  const ASK = 'Ask the agent about this line'
  const hoverLine = (text: string) => fireEvent.pointerMove(within(lexical('Body').getRootElement()!).getByText(text))
  const say = async (chat: HTMLElement, text: string) => {
    const box = within(chat).getByRole('textbox')
    box.textContent = text
    fireEvent.input(box)
    fireEvent.click(await within(chat).findByRole('button', { name: 'Send' }))
  }

  it('gives the hovered line its button, which opens the small chat about the open note with that line quoted', async () => {
    show('notes')
    fireEvent.click(await row('Groceries'))
    await waitFor(() => expect(titleField().value).toBe('Groceries'))
    expect(screen.queryByRole('button', { name: ASK })).toBeNull()

    hoverLine('Eggs')
    fireEvent.click(screen.getByRole('button', { name: ASK }))

    const chat = await screen.findByRole('dialog', { name: 'Chat with the agent — Groceries' })
    expect(within(chat).getByTestId('mini-quote').textContent).toBe('Eggs')
    // The note is still there to edit: the window is not modal.
    expect(chat.getAttribute('aria-modal')).toBe('false')
    fireEvent.click(within(chat).getByRole('button', { name: 'Close' }))
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('stores what was typed, starts the conversation about the note, and shows the note as the agent rewrote it after the approval', async () => {
    const f = show('notes')
    fireEvent.click(await row('Groceries'))
    await waitFor(() => expect(titleField().value).toBe('Groceries'))
    typeAtEnd(lexical('Body'), ' and bread')
    const start = f.api.agent.start
    const started: Array<{ args: Parameters<typeof start>[0]; stored: unknown }> = []
    f.api.agent.start = (args) => {
      started.push({ args, stored: updates(f).at(-1) })
      return start(args)
    }
    hoverLine('Eggs')
    fireEvent.click(screen.getByRole('button', { name: ASK }))
    const chat = await screen.findByRole('dialog', { name: 'Chat with the agent — Groceries' })

    await say(chat, 'Please fix this line')

    await waitFor(() => expect(started).toHaveLength(1))
    expect(started[0]!.args.context).toEqual({ kind: 'note', id: 'note_1', title: 'Groceries' })
    // The agent is told which note by its id; the note's text is not in its instructions.
    expect(started[0]!.args.instructions).toContain('note_1')
    expect(started[0]!.args.instructions).not.toMatch(/Eggs|Milk/)
    // The edit not yet saved was written first: the agent reads the note from the store.
    expect(started[0]!.stored).toMatchObject({ id: 'note_1', body: '- Milk\n- Eggs\n- Apples and bread\n' })
    // The line went in the user's own message, as a quote.
    await waitFor(() => expect(chat.querySelector('.aui-msg-user blockquote')?.textContent).toContain('Eggs'))

    fireEvent.click(await within(chat).findByRole('button', { name: 'Allow once' }))

    await waitFor(() => expect(bodyField().value).toBe('- Milk\n- **Eggs**\n- Apples and bread\n'))
    await within(chat).findByText('The note is changed.')
  })

  it('holds the note still while the agent works on it, and gives it back afterwards', async () => {
    show('notes')
    fireEvent.click(await row('Groceries'))
    await waitFor(() => expect(titleField().value).toBe('Groceries'))
    const editable = () => lexical('Body').isEditable()
    expect(editable()).toBe(true)
    hoverLine('Eggs')
    fireEvent.click(screen.getByRole('button', { name: ASK }))
    const chat = await screen.findByRole('dialog', { name: 'Chat with the agent — Groceries' })
    await say(chat, 'Please fix this line')
    // The approval waits: nothing can be typed under the body the agent is about to replace.
    await within(chat).findByRole('button', { name: 'Allow once' })
    expect(editable()).toBe(false)
    expect(titleField().readOnly).toBe(true)
    expect(screen.getByText(/The agent is working on this note/)).toBeTruthy()
    // Another note is not held.
    fireEvent.click(await row('Reading list'))
    await waitFor(() => expect(titleField().value).toBe('Reading list'))
    expect(editable()).toBe(true)
    fireEvent.click(await row('Groceries'))
    await waitFor(() => expect(titleField().value).toBe('Groceries'))
    expect(editable()).toBe(false)

    fireEvent.click(within(chat).getByRole('button', { name: 'Allow once' }))

    await waitFor(() => expect(bodyField().value).toBe('- Milk\n- **Eggs**\n- Apples\n'))
    await waitFor(() => expect(editable()).toBe(true))
    expect(titleField().readOnly).toBe(false)
  })

  it('does not ask the agent when what was typed could not be stored', async () => {
    const f = show('notes')
    fireEvent.click(await row('Groceries'))
    await waitFor(() => expect(titleField().value).toBe('Groceries'))
    const start = vi.spyOn(f.api.agent, 'start')
    f.api.updateNote = () => Promise.reject(new Error('storage_locked'))
    typeAtEnd(lexical('Body'), ' and bread')
    hoverLine('Eggs')
    fireEvent.click(screen.getByRole('button', { name: ASK }))
    const chat = await screen.findByRole('dialog', { name: 'Chat with the agent — Groceries' })
    await say(chat, 'Please fix this line')
    await within(chat).findByText(/storage_locked/)
    expect(start).not.toHaveBeenCalled()
  })

  it('leaves the note as it was when the change is refused', async () => {
    show('notes')
    fireEvent.click(await row('Groceries'))
    await waitFor(() => expect(titleField().value).toBe('Groceries'))
    hoverLine('Milk')
    fireEvent.click(screen.getByRole('button', { name: ASK }))
    const chat = await screen.findByRole('dialog', { name: 'Chat with the agent — Groceries' })
    await say(chat, 'Please fix this line')
    fireEvent.click(await within(chat).findByRole('button', { name: 'Reject' }))
    await within(chat).findByText('I did not change the note.')
    expect(bodyField().value).toBe('- Milk\n- Eggs\n- Apples\n')
  })
})

describe('the memo window shows nothing of the agent until a line is pointed at', () => {
  it.each(['ready', 'no-runner'] as const)('with %s, in English and Korean', async (state) => {
    for (const lang of ['en', 'ko'] as const) {
      const f = show('notes', state, lang)
      await screen.findByRole('button', { name: lang === 'ko' ? '새 메모' : 'New note' })
      await act(async () => {})
      expect(document.body.textContent).not.toMatch(runnerWords)
      expect(document.body.textContent).not.toMatch(/agent|에이전트|Summar|요약|Conversations|대화/i)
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
    const f = createFakeApi({ lang: 'en', state: 'no-runner', stepMs: 0 })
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
        const { unmount } = render(<App api={createFakeApi({ lang: 'en', stepMs: 0 }).api} lang="en" screen={page} />)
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
    const first = (await f.api.listNotes(''))[0]!
    await waitFor(() => expect(document.title).toBe(first.title))
  })

  it('the agent window opens settings for AgentSide.openSettings', async () => {
    const f = createFakeApi({ lang: 'en', stepMs: 0 })
    await f.api.agent.openSettings()
    expect(opened(f)).toEqual([{ window: 'settings' }])
  })

  it('selects the conversation the app asked for, once the list has it', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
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

  it('with the modules on, settings and home keep their server and standalone parts', async () => {
    setModules(['servers', 'standalone'])
    show('settings')
    await screen.findByRole('switch', { name: 'Keep window sign-ins' })
    await screen.findByRole('heading', { name: 'Connected screens' })
    document.body.innerHTML = ''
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
  const f = createFakeApi()
  const ipc = vi.fn<Invoke>().mockResolvedValue(null)
  const api = createTauriApi(f.api.agent, f.api, ipc as Invoke)
  await api.openWindow('agent', { conversationId: 'conv_abc' })
  await api.openWindow('settings', { section: 'accounts' })
  await api.openWindow('notes')
  await api.listNotes()
  await api.listNotes('  장보기 ')
  await api.getNote('n1')
  await api.addNote({ title: 'T' })
  await api.updateNote('n1', { body: '# x', pinned: true })
  await api.deleteNote('n1')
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
    ['open_app_window', { window: 'guide', section: null, conversationId: null }],
    ['runner_guide_status'],
    ['runner_guide_close'],
  ])
})
