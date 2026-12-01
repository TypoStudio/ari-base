import { chooseFromRowMenu } from './rowMenu'
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { derive } from '@ari/agent-ui'
import { DeviceDouble } from '@ari/agent-client/testing'
import { App } from '../../src/base/App'
import { createFakeApi } from '../../src/base/platform/fake'
import { createBundledAgent } from '../../src/base/platform/agent'

const pick = async (name: string, option: string) => {
  fireEvent.click(await screen.findByRole('combobox', { name: new RegExp(`^${name}:`) }))
  fireEvent.click(await screen.findByRole('option', { name: option }))
}
const click = async (name: string) => fireEvent.click(await screen.findByRole('button', { name }))
const type = async (text: string) => {
  const composer = await screen.findByRole('textbox')
  await act(async () => {
    composer.textContent = text
    fireEvent.input(composer)
  })
}

describe('shared AgentSide integration', () => {
  it('chooses a new native folder for a full conversation draft', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const start = vi.spyOn(f.api.agent, 'start')
    render(<App api={f.api} screen="agent" lang="en" />)
    await click('New conversation')
    await pick('Work folder', 'Choose folder…')
    await waitFor(() => expect(f.calls.some((call) => call.name === 'registerFolder')).toBe(true))
    const folder = (await f.api.agent.listWorkspaces()).find((w) => w.key.startsWith('conversations/'))!
    await type('Hello')
    await click('Send')
    await waitFor(() => expect(start).toHaveBeenCalledWith(expect.objectContaining({ workspaceId: folder.id })))
  })

  // A new conversation is a draft: its choices are made in the composer bar, and nothing reaches the
  // app until the first message — which starts the conversation with them and goes into it.
  it('starts a draft with the chosen runner, model, folder, effort and mode on its first message', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const start = vi.spyOn(f.api.agent, 'start')
    const setEffort = vi.spyOn(f.api.agent, 'setEffort')
    const send = vi.spyOn(f.api.agent, 'send')
    render(<App api={f.api} screen="agent" lang="en" />)
    await click('New conversation')
    await pick('Runner', 'Codex')
    await pick('Model', 'gpt-5.5')
    await pick('Work folder', 'Choose folder…')
    await waitFor(() => expect(f.calls.some((call) => call.name === 'registerFolder')).toBe(true))
    const folder = (await f.api.agent.listWorkspaces()).find((w) => w.key.startsWith('conversations/'))!
    await pick('Effort', 'High')
    await pick('Permissions', 'Plan only')
    await type('Plan the release')
    expect(start).not.toHaveBeenCalled()
    await click('Send')
    await waitFor(() =>
      expect(start).toHaveBeenCalledWith({
        runnerId: 'codex',
        model: 'gpt-5.5',
        workspaceId: folder.id,
        permissionMode: 'plan',
      }),
    )
    const id = await start.mock.results[0]!.value
    await waitFor(() => expect(send).toHaveBeenCalledWith(id, 'Plan the release', undefined))
    expect(setEffort).toHaveBeenCalledWith(id, 'high')
    expect(start).toHaveBeenCalledTimes(1)
    // The window is now in that conversation: its message is in the transcript, its row is selected.
    await screen.findByText('Plan the release')
    await waitFor(() => expect(screen.getByTestId(`session-${id}`).getAttribute('data-selected')).toBe('true'))
    f.api.agent.dispose()
  })

  it('leaves the runner to the saved default unless one is chosen, and starts nothing before the first message', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const start = vi.spyOn(f.api.agent, 'start')
    const setEffort = vi.spyOn(f.api.agent, 'setEffort')
    render(<App api={f.api} screen="agent" lang="en" />)
    await click('New conversation')
    // The draft: a hint where the transcript will be, the choices at their defaults, no status and no session action.
    await screen.findByText(/Your first message starts the conversation/)
    expect((await screen.findByRole('combobox', { name: 'Runner: Default runner' })).textContent).toBe('')
    expect(screen.queryByRole('button', { name: 'End session' })).toBeNull()
    // The default runner's effort levels are not known here, so none is offered.
    expect(screen.queryByRole('combobox', { name: 'Effort' })).toBeNull()
    expect(start).not.toHaveBeenCalled()
    expect(f.api.agent.sessions.getSnapshot()).toHaveLength(0)
    await type('Hello')
    await click('Send')
    await waitFor(() =>
      expect(start).toHaveBeenCalledWith({
        runnerId: undefined,
        model: undefined,
        workspaceId: undefined,
        permissionMode: undefined,
      }),
    )
    expect(setEffort).not.toHaveBeenCalled()
    f.api.agent.dispose()
  })

  it('keeps one button for a new conversation in the list rail, and the choices in the composer', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    render(<App api={f.api} screen="agent" lang="en" />)
    const rail = await screen.findByRole('complementary', { name: 'Conversation list' })
    const head = rail.querySelector('.rail-head')!
    expect(within(head as HTMLElement).getAllByRole('button').map((b) => b.textContent)).toEqual(['New conversation'])
    expect(within(rail).queryAllByRole('combobox')).toHaveLength(0)
    await click('New conversation')
    // The draft's pickers are in the conversation pane's composer, none in the rail.
    const runner = await screen.findByRole('combobox', { name: 'Runner: Default runner' })
    expect(runner.closest('.aui-composer')).toBeTruthy()
    expect(within(rail).queryAllByRole('combobox')).toHaveLength(0)
    f.api.agent.dispose()
  })

  it('reads the work folders again once the connection attaches', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const attached = f.api.agent.target.getSnapshot()
    let view = { ...attached, status: 'connecting' as typeof attached.status }
    const listeners = new Set<() => void>()
    const target = {
      subscribe: (l: () => void) => (listeners.add(l), () => void listeners.delete(l)),
      getSnapshot: () => view,
    }
    const list = vi.fn(async () => (view.status === 'direct' ? f.api.agent.listWorkspaces() : []))
    const api = { ...f.api, agent: { ...f.api.agent, target, listWorkspaces: list } }
    render(<App api={api} screen="agent" lang="en" />)
    await waitFor(() => expect(list).toHaveBeenCalledTimes(1))
    act(() => {
      view = attached
      for (const l of listeners) l()
    })
    await click('New conversation')
    fireEvent.click(await screen.findByRole('combobox', { name: /^Work folder:/ }))
    expect(screen.queryByRole('option', { name: 'example' })).toBeNull()
    expect(screen.getByRole('option', { name: 'Choose folder…' })).toBeTruthy()
    expect(list).toHaveBeenCalledTimes(2)
    f.api.agent.dispose()
  })

  it('holds a draft’s file until the first message, then stages it into the new conversation and sends its handle', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const start = vi.spyOn(f.api.agent, 'start')
    const send = vi.spyOn(f.api.agent, 'send')
    const stage = vi.spyOn(f.api.agent, 'stageFile')
    const { container } = render(<App api={f.api} screen="agent" lang="en" />)
    await click('New conversation')
    await screen.findByRole('textbox')
    const file = new File(['hello'], 'context.txt', { type: 'text/plain' })
    fireEvent.change(container.querySelector('input[type="file"]')!, { target: { files: [file] } })
    await screen.findByText('context.txt')
    // There is no conversation to upload into yet.
    expect(stage).not.toHaveBeenCalled()
    await type('Read this file')
    await click('Send')
    await waitFor(() => expect(send).toHaveBeenCalled())
    const id = await start.mock.results[0]!.value
    expect(stage).toHaveBeenCalledWith(id, file)
    expect(send).toHaveBeenCalledWith(id, 'Read this file', { ids: ['att_fake1'], shown: [{ name: 'context.txt' }] })
    // The file went with the message: it is in the sent bubble, and no chip is left in the composer.
    await waitFor(() => expect(container.querySelector('.aui-chip')).toBeNull())
    f.api.agent.dispose()
  })

  it('stages a file into an open conversation at once and sends its handle and name with the prompt, then clears the attachment', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const id = await f.api.agent.start({ context: { kind: 'task', id: 'open', title: 'Open work' } })
    const send = vi.spyOn(f.api.agent, 'send')
    const stage = vi.spyOn(f.api.agent, 'stageFile')
    const { container } = render(<App api={f.api} screen="agent" lang="en" />)
    fireEvent.click(await screen.findByText('Open work'))
    await screen.findByRole('textbox')
    const file = new File(['hello'], 'context.txt', { type: 'text/plain' })
    fireEvent.change(container.querySelector('input[type="file"]')!, { target: { files: [file] } })
    await waitFor(() => expect(stage).toHaveBeenCalledWith(id, file, expect.any(Function)))
    await screen.findByText('context.txt')
    await type('Read this file')
    await click('Send')
    await waitFor(() =>
      expect(send).toHaveBeenCalledWith(id, 'Read this file', {
        ids: ['att_fake1'],
        shown: [{ name: 'context.txt' }],
      }),
    )
    await waitFor(() => expect(container.querySelector('.aui-chip')).toBeNull())
    f.api.agent.dispose()
  })

  it('moves into the started conversation and puts the message back when it could not be sent', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const start = vi.spyOn(f.api.agent, 'start')
    const send = vi.spyOn(f.api.agent, 'send').mockRejectedValueOnce(new Error('connection_unavailable'))
    render(<App api={f.api} screen="agent" lang="en" />)
    await click('New conversation')
    await type('Keep this')
    await click('Send')
    await waitFor(() => expect(send).toHaveBeenCalledTimes(1))
    const id = await start.mock.results[0]!.value
    // The conversation exists, so the window is in it — not in a draft that would start a second one.
    await waitFor(() => expect(screen.getByTestId(`session-${id}`).getAttribute('data-selected')).toBe('true'))
    await screen.findByText('Could not connect. Try again.')
    await waitFor(() => expect(screen.getByRole('textbox').textContent).toBe('Keep this'))
    await click('Send')
    await waitFor(() => expect(send).toHaveBeenCalledTimes(2))
    expect(send).toHaveBeenLastCalledWith(id, 'Keep this', undefined)
    expect(start).toHaveBeenCalledTimes(1)
    f.api.agent.dispose()
  })

  it('keeps the files already uploaded for an unsent first message: the retry sends them without uploading again', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const start = vi.spyOn(f.api.agent, 'start')
    const stage = vi.spyOn(f.api.agent, 'stageFile')
    const send = vi.spyOn(f.api.agent, 'send').mockRejectedValueOnce(new Error('connection_unavailable'))
    const { container } = render(<App api={f.api} screen="agent" lang="en" />)
    await click('New conversation')
    await screen.findByRole('textbox')
    const file = new File(['hello'], 'context.txt', { type: 'text/plain' })
    fireEvent.change(container.querySelector('input[type="file"]')!, { target: { files: [file] } })
    await screen.findByText('context.txt')
    await type('Read this file')
    await click('Send')
    await waitFor(() => expect(send).toHaveBeenCalledTimes(1))
    const id = await start.mock.results[0]!.value
    await waitFor(() => expect(screen.getByRole('textbox').textContent).toBe('Read this file'))
    // The file is still attached, as the upload it already was.
    await waitFor(() => expect(container.querySelector('.aui-chip')?.textContent).toContain('context.txt'))
    await click('Send')
    await waitFor(() => expect(send).toHaveBeenCalledTimes(2))
    expect(send).toHaveBeenLastCalledWith(id, 'Read this file', { ids: ['att_fake1'], shown: [{ name: 'context.txt' }] })
    expect(stage).toHaveBeenCalledTimes(1)
    f.api.agent.dispose()
  })

  it('leaves the window where the user went while a first message was on its way, and keeps the message for its conversation', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const other = await f.api.agent.start({ context: { kind: 'task', id: 'open', title: 'Open work' } })
    const start = vi.spyOn(f.api.agent, 'start')
    let fail = (_: Error) => {}
    const send = vi.spyOn(f.api.agent, 'send').mockImplementationOnce(() => new Promise<void>((_, reject) => (fail = reject)))
    render(<App api={f.api} screen="agent" lang="en" />)
    await click('New conversation')
    await type('Keep this')
    await click('Send')
    await waitFor(() => expect(send).toHaveBeenCalledTimes(1))
    const id = await start.mock.results[0]!.value
    // The user looks at another conversation before the send settles; then it fails.
    fireEvent.click(await screen.findByText('Open work'))
    await waitFor(() => expect(screen.getByTestId(`session-${other}`).getAttribute('data-selected')).toBe('true'))
    await act(async () => fail(new Error('connection_unavailable')))
    // Still there: the window is not pulled away, and nothing of the message shows in this one.
    expect(screen.getByTestId(`session-${other}`).getAttribute('data-selected')).toBe('true')
    expect(screen.getByRole('textbox').textContent).toBe('')
    // The message waits in the conversation it started.
    fireEvent.click(screen.getByTestId(`session-${id}`))
    await waitFor(() => expect(screen.getByRole('textbox').textContent).toBe('Keep this'))
    await screen.findByText('Could not connect. Try again.')
    await click('Send')
    await waitFor(() => expect(send).toHaveBeenLastCalledWith(id, 'Keep this', undefined))
    expect(start).toHaveBeenCalledTimes(1)
    f.api.agent.dispose()
  })

  it('keeps a draft’s message and file while the user looks at another conversation', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    await f.api.agent.start({ context: { kind: 'task', id: 'open', title: 'Open work' } })
    const start = vi.spyOn(f.api.agent, 'start')
    const { container } = render(<App api={f.api} screen="agent" lang="en" />)
    await click('New conversation')
    await type('Half written')
    fireEvent.change(container.querySelector('input[type="file"]')!, { target: { files: [new File(['x'], 'todo.txt', { type: 'text/plain' })] } })
    await screen.findByText('todo.txt')
    fireEvent.click(await screen.findByText('Open work'))
    await waitFor(() => expect(screen.getByRole('textbox').textContent).toBe(''))
    await click('New conversation')
    await waitFor(() => expect(screen.getByRole('textbox').textContent).toBe('Half written'))
    await screen.findByText('todo.txt')
    expect(start).not.toHaveBeenCalled()
    f.api.agent.dispose()
  })

  it('leaves the draft as it is when the conversation could not be started', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    vi.spyOn(f.api.agent, 'start').mockRejectedValueOnce(Object.assign(new Error('runner_required'), { code: 'runner_required' }))
    const send = vi.spyOn(f.api.agent, 'send')
    render(<App api={f.api} screen="agent" lang="en" />)
    await click('New conversation')
    await type('Try this')
    await click('Send')
    await screen.findByText(/Set up a runner in Settings first\./)
    expect(send).not.toHaveBeenCalled()
    expect(f.api.agent.sessions.getSnapshot()).toHaveLength(0)
    // Still the draft, with what was typed.
    expect(screen.getByRole('combobox', { name: 'Runner: Default runner' })).toBeTruthy()
    await waitFor(() => expect(screen.getByRole('textbox').textContent).toBe('Try this'))
    f.api.agent.dispose()
  })

  it('resumes an ended session through the shared control', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const id = await f.api.agent.start({ context: { kind: 'task', id: 'earlier', title: 'Earlier work' } })
    await f.api.agent.end(id)
    // The shared fake has no history pages or resume capability flags. Supply a view fixture,
    // keeping all behavior on that same fake; the real adapter derives these flags from snapshots.
    const store = derive(
      f.api.agent.conversation(id),
      (view) =>
        view && {
          ...view,
          session: { ...view.session, resumable: true, revivesOnPrompt: false, olderHistory: true as const },
        },
    )
    vi.spyOn(f.api.agent, 'conversation').mockReturnValue(store)
    const older = vi.spyOn(f.api.agent, 'loadOlder')
    const resume = vi.spyOn(f.api.agent, 'resume')
    render(<App api={f.api} screen="agent" lang="en" />)
    fireEvent.click(await screen.findByRole('button', { name: /Ended/ }))
    fireEvent.click(await screen.findByText('Earlier work'))
    await click('Load earlier messages')
    await waitFor(() => expect(older).toHaveBeenCalledWith(id))
    await click('Resume')
    await waitFor(() => expect(resume).toHaveBeenCalledWith(id))
    await screen.findByRole('textbox')
    f.api.agent.dispose()
  })

  it('stops a turn while another conversation action is still pending', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const id = await f.api.agent.start({ context: { kind: 'task', id: 'busy', title: 'Busy work' } })
    const store = derive(
      f.api.agent.conversation(id),
      (view) => view && { ...view, session: { ...view.session, status: 'running' as const, olderHistory: true as const } },
    )
    vi.spyOn(f.api.agent, 'conversation').mockReturnValue(store)
    // A call that has not come back — as a bypass mode does while the native confirm window waits.
    vi.spyOn(f.api.agent, 'loadOlder').mockReturnValue(new Promise(() => {}))
    const interrupt = vi.spyOn(f.api.agent, 'interrupt').mockResolvedValue()
    render(<App api={f.api} screen="agent" lang="en" />)
    fireEvent.click(await screen.findByText('Busy work'))
    await click('Load earlier messages')
    await click('Stop')
    await waitFor(() => expect(interrupt).toHaveBeenCalledWith(id))
    f.api.agent.dispose()
  })

  it('attaches the real adapter over this window IPC with the bundled origin', async () => {
    const device = await DeviceDouble.create({ nowMs: Date.now(), deploymentId: 'app://bundled' })
    const app = device.appInvoke()
    const agent = createBundledAgent({ invoke: app.invoke, lang: 'en' })
    try {
      await waitFor(() => expect(agent.target.getSnapshot().status).toBe('direct'))
      expect(agent.inApp).toBe(true)
      expect(app.calls.includes('agent_window_attach')).toBe(true)
    } finally {
      agent.dispose()
    }
  })

  it('has no connection in a browser and never creates a remote fallback', () => {
    const agent = createBundledAgent({ invoke: null, lang: 'en' })
    expect(agent.inApp).toBe(false)
    expect(agent.target.getSnapshot().status).toBe('disconnected')
    agent.dispose()
  })
})

it('shows account status and usage and persists model prices without losing other prices', async () => {
  const f = createFakeApi({ lang: 'en', state: 'ready', stepMs: 0 })
  render(<App api={f.api} screen="settings" lang="en" />)
  await click('AI agents')
  await screen.findByText(/12,000/)
  await chooseFromRowMenu('Prices')
  const dialog = await screen.findByRole('dialog', { name: 'Model prices' })
  fireEvent.change(within(dialog).getByRole('textbox', { name: 'Model name' }), {
    target: { value: 'second-model' },
  })
  fireEvent.change(within(dialog).getByRole('textbox', { name: 'Input price' }), { target: { value: '3' } })
  fireEvent.change(within(dialog).getByRole('textbox', { name: 'Output price' }), { target: { value: '9' } })
  await click('Save prices')
  await waitFor(() =>
    expect(f.calls).toContainEqual({
      name: 'setAccountPrices',
      args: {
        id: 'run_preview',
        prices: {
          'example-model': { inPerMTok: 1, outPerMTok: 2 },
          'second-model': { inPerMTok: 3, outPerMTok: 9 },
        },
      },
    }),
  )
  expect((await f.api.accountStatus('run_preview')).prices?.['second-model']).toEqual({
    inPerMTok: 3,
    outPerMTok: 9,
  })
  f.api.agent.dispose()
})
