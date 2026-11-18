import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { derive } from '@ari/agent-ui'
import { DeviceDouble } from '@ari/agent-client/testing'
import { App } from '../src/App'
import { createFakeApi } from '../src/platform/fake'
import { createBundledAgent } from '../src/platform/agent'

const pick = async (name: string, option: string) => {
  fireEvent.click(await screen.findByRole('combobox', { name }))
  fireEvent.click(await screen.findByRole('option', { name: option }))
}
const click = async (name: string) => fireEvent.click(await screen.findByRole('button', { name }))

describe('shared AgentSide integration', () => {
  it('passes chosen runner, model, folder and mode into a server-free start', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const start = vi.spyOn(f.api.agent, 'start')
    render(<App api={f.api} screen="agent" lang="en" />)
    await pick('Runner', 'Codex')
    await pick('Model', 'gpt-5.5')
    await pick('Work folder', 'example')
    await pick('Permission mode', 'Plan only')
    await click('New conversation')
    await waitFor(() =>
      expect(start).toHaveBeenCalledWith({
        runnerId: 'codex',
        model: 'gpt-5.5',
        workspaceId: 'wks_example',
        permissionMode: 'plan',
      }),
    )
    f.api.agent.dispose()
  })

  it('leaves the runner to the saved default unless one is chosen', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const start = vi.spyOn(f.api.agent, 'start')
    render(<App api={f.api} screen="agent" lang="en" />)
    await click('New conversation')
    await waitFor(() => expect(start).toHaveBeenCalledWith(expect.objectContaining({ runnerId: undefined })))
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
    await pick('Work folder', 'example')
    expect(list).toHaveBeenCalledTimes(2)
    f.api.agent.dispose()
  })

  it('stages a file and sends its handle and name with the prompt, then clears the attachment', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const send = vi.spyOn(f.api.agent, 'send')
    const stage = vi.spyOn(f.api.agent, 'stageFile')
    const { container } = render(<App api={f.api} screen="agent" lang="en" />)
    await click('New conversation')
    const composer = await screen.findByRole('textbox')
    const input = container.querySelector('input[type="file"]')!
    const file = new File(['hello'], 'context.txt', { type: 'text/plain' })
    fireEvent.change(input, { target: { files: [file] } })
    await waitFor(() => expect(stage).toHaveBeenCalled())
    await screen.findByText('context.txt')
    await act(async () => {
      composer.textContent = 'Read this file'
      fireEvent.input(composer)
    })
    await click('Send')
    await waitFor(() =>
      expect(send).toHaveBeenCalledWith(expect.any(String), 'Read this file', {
        ids: ['att_fake1'],
        shown: [{ name: 'context.txt' }],
      }),
    )
    await waitFor(() => expect(container.querySelector('[data-state="uploading"]')).toBeNull())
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
  await click('Accounts and runners')
  await screen.findByText(/12,000/)
  const menu = screen.getAllByRole('button', { name: /more/i })[0]!
  fireEvent.click(menu)
  fireEvent.click(await screen.findByText('Prices'))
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
