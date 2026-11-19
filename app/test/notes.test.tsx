// The notes sample, the window navigation, the runner guide window and the two window signals
// (`app-focus-conversation`, `app-show-accounts`), over the fake API.
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { App, type ScreenName } from '../src/App'
import { createFakeApi, type FakeState } from '../src/platform/fake'
import { createTauriApi, type Invoke } from '../src/platform/tauri'
import { setModules } from './modules'
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: vi.fn() }))

function show(page: ScreenName, state: FakeState = 'ready', lang: 'ko' | 'en' = 'en') {
  const fake = createFakeApi({ lang, state, stepMs: 0 })
  render(<App api={fake.api} lang={lang} screen={page} />)
  return fake
}
const click = async (name: string) => fireEvent.click(await screen.findByRole('button', { name }))
const opened = (f: ReturnType<typeof createFakeApi>) => f.calls.filter((c) => c.name === 'openWindow').map((c) => c.args)
const noteRow = async (title: string) => (await screen.findByRole('article', { name: title })) as HTMLElement

describe('notes window', () => {
  it('lists newest first, adds a note and deletes one only after the in-page confirmation', async () => {
    const f = show('notes')
    await noteRow('Groceries')
    expect(screen.getAllByRole('article').map((a) => a.getAttribute('aria-labelledby'))).toEqual(['note_2-title', 'note_1-title'])
    fireEvent.change(screen.getByRole('textbox', { name: 'Title' }), { target: { value: '  Call the plumber  ' } })
    fireEvent.change(screen.getByRole('textbox', { name: /Body/ }), { target: { value: 'Kitchen tap' } })
    await click('Add note')
    await noteRow('Call the plumber')
    expect(screen.getAllByRole('article')[0]!.textContent).toContain('Call the plumber')
    expect((screen.getByRole('textbox', { name: 'Title' }) as HTMLInputElement).value).toBe('')

    fireEvent.click(within(await noteRow('Groceries')).getByRole('button', { name: 'Delete' }))
    const ask = await screen.findByRole('alertdialog')
    fireEvent.click(within(ask).getByRole('button', { name: 'Cancel' }))
    expect(f.calls.some((c) => c.name === 'deleteNote')).toBe(false)
    fireEvent.click(within(await noteRow('Groceries')).getByRole('button', { name: 'Delete' }))
    fireEvent.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Delete' }))
    await waitFor(() => expect(screen.queryByRole('article', { name: 'Groceries' })).toBeNull())
    expect(f.calls).toContainEqual({ name: 'deleteNote', args: 'note_1' })
  })

  it('talks about a note: starts with its context and instructions, then opens the agent window on it', async () => {
    const f = show('notes')
    const start = vi.spyOn(f.api.agent, 'start')
    fireEvent.click(within(await noteRow('Groceries')).getByRole('button', { name: 'Talk to the agent' }))
    await waitFor(() => expect(opened(f)).toHaveLength(1))
    expect(start).toHaveBeenCalledWith({
      context: { kind: 'note', id: 'note_1', title: 'Groceries' },
      instructions: expect.stringContaining('note with id note_1'),
    })
    const id = await start.mock.results[0]!.value
    expect(opened(f)).toEqual([{ window: 'agent', conversationId: id }])
  })

  it('reads the list again when the agent adds a note in any conversation', async () => {
    const f = show('notes')
    await noteRow('Groceries')
    const id = await f.api.agent.start({ context: { kind: 'note', id: 'note_1', title: 'Groceries' } })
    await act(() => f.api.agent.send(id, 'add a note'))
    await waitFor(() => expect(f.api.agent.conversation(id).getSnapshot()?.permissions).toHaveLength(1))
    const request = f.api.agent.conversation(id).getSnapshot()!.permissions[0]!
    await act(() => f.api.agent.respond(id, request.id, 'allow_once'))
    await noteRow('Follow-up: Groceries')
  })

  it('summarises a note with askJson and stores the answer with notes_set_summary', async () => {
    const f = show('notes')
    const askJson = vi.spyOn(f.api.agent, 'askJson')
    fireEvent.click(within(await noteRow('Prepare next week’s talk')).getByRole('button', { name: 'Summarise' }))
    await waitFor(() => expect(f.calls.some((c) => c.name === 'setNoteSummary')).toBe(true))
    expect(askJson).toHaveBeenCalledWith({
      prompt: expect.stringContaining('# Prepare next week’s talk\nTen slides'),
      schema: expect.objectContaining({ required: ['summary', 'tags'] }),
    })
    const saved = f.calls.find((c) => c.name === 'setNoteSummary')!.args as { id: string; summary: string; tags: string[] }
    expect(saved.id).toBe('note_2')
    const row = await noteRow('Prepare next week’s talk')
    await waitFor(() => expect(row.textContent).toContain(saved.summary))
    expect(within(row).getByRole('button', { name: 'Summarise again' })).toBeTruthy()
    for (const tag of saved.tags) expect(within(row).getByText(tag)).toBeTruthy()
  })
})

const guideHeading = { name: 'Set up a runner to start talking' }
const runnerWords = /runner|러너|Claude Code|Ollama|OpenAI-compatible/i

describe('the memo window carries nothing of the runner setup', () => {
  it.each(['ready', 'no-runner'] as const)('with %s, in English and Korean', async (state) => {
    for (const lang of ['en', 'ko'] as const) {
      const f = show('notes', state, lang)
      await screen.findAllByRole('article')
      await act(async () => {})
      expect(screen.queryByRole('heading', { name: /runner|러너/ })).toBeNull()
      expect(document.body.textContent).not.toMatch(runnerWords)
      f.api.agent.dispose()
      document.body.innerHTML = ''
    }
  })

  it('without a runner, disables its own agent actions rather than explaining', async () => {
    show('notes', 'no-runner')
    const row = await noteRow('Groceries')
    await waitFor(() => {
      const talk = within(row).getByRole('button', { name: 'Talk to the agent' })
      expect(talk.getAttribute('aria-disabled') ?? String((talk as HTMLButtonElement).disabled)).toBe('true')
    })
    expect(within(row).getByRole('button', { name: 'Delete' })).toBeTruthy()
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
    await screen.findByRole('heading', { name: '대화하려면 러너를 연결하십시오' })
    expect(screen.getByRole('button', { name: '러너 연결하기' })).toBeTruthy()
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
  it.each(['notes', 'agent', 'settings'] as const)('the %s window reaches the other two through open_app_window', async (page) => {
    const f = show(page)
    const bar = await screen.findByRole('navigation', { name: 'App windows' })
    for (const name of ['Notes', 'Conversations', 'Settings']) fireEvent.click(within(bar).getByRole('button', { name }))
    await waitFor(() => expect(opened(f)).toHaveLength(2))
    expect(opened(f).map((a) => (a as { window: string }).window)).toEqual(
      ['notes', 'agent', 'settings'].filter((w) => w !== page),
    )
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
      await screen.findByRole('button', { name: 'Add account' })
      await click('General')
      expect(screen.queryByRole('button', { name: 'Add account' })).toBeNull()
      act(() => window.dispatchEvent(new Event('app-show-accounts')))
      expect(screen.getByRole('button', { name: 'Add account' })).toBeTruthy()
    } finally {
      delete window.__APP_SHOW_ACCOUNTS__
    }
  })

  it('adds an OpenAI-compatible server by its address and key', async () => {
    const f = show('settings')
    const add = vi.spyOn(f.api, 'addAccount')
    await click('Accounts and runners')
    await click('Add account')
    fireEvent.click(await screen.findByRole('combobox', { name: 'Provider' }))
    fireEvent.click(await screen.findByRole('option', { name: 'OpenAI-compatible server (address and API key)' }))
    const endpoint = screen.getByRole('textbox', { name: 'Endpoint' }) as HTMLInputElement
    expect(endpoint.placeholder).toBe('http://127.0.0.1:8317/v1')
    fireEvent.change(screen.getByRole('textbox', { name: 'Account name' }), { target: { value: 'Local proxy' } })
    fireEvent.change(endpoint, { target: { value: 'http://127.0.0.1:8317/v1' } })
    fireEvent.change(screen.getByLabelText('API key'), { target: { value: 'sk-local' } })
    await click('Save account')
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
  await api.addNote({ title: 'T' })
  await api.deleteNote('n1')
  await api.setNoteSummary('n1', 'S', ['a'])
  await api.openWindow('guide')
  await api.runnerStatus()
  await api.closeRunnerGuide()
  expect(ipc.mock.calls).toEqual([
    ['open_app_window', { window: 'agent', section: null, conversationId: 'conv_abc' }],
    ['open_app_window', { window: 'settings', section: 'accounts', conversationId: null }],
    ['open_app_window', { window: 'notes', section: null, conversationId: null }],
    ['notes_list'],
    ['notes_add', { input: { title: 'T' } }],
    ['notes_delete', { id: 'n1' }],
    ['notes_set_summary', { id: 'n1', summary: 'S', tags: ['a'] }],
    ['open_app_window', { window: 'guide', section: null, conversationId: null }],
    ['runner_guide_status'],
    ['runner_guide_close'],
  ])
})
