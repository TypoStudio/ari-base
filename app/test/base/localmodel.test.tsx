import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { App, type ScreenName } from '../../src/base/App'
import type { LocalModelStatus } from '../../src/base/platform/dto'
import { createFakeApi, type FakeState } from '../../src/base/platform/fake'
import { accountView } from '../../src/base/platform/accounts'
import { errorText } from '../../src/base/ui'
import { AccountSettings, AgentUiI18nProvider } from '@ari/agent-ui'
import { setModules } from './modules'

function show(page: ScreenName, state: FakeState = 'empty', modules: ('localmodel')[] = ['localmodel']) {
  setModules(modules)
  const fake = createFakeApi({ lang: 'en', state, stepMs: 0 })
  render(<App api={fake.api} lang="en" screen={page} />)
  return fake
}
const settings = async (state: FakeState, patch?: Partial<LocalModelStatus>) => {
  setModules(['localmodel'])
  const f = createFakeApi({ lang: 'en', state, stepMs: 0 })
  if (patch) f.setLocalModel(patch)
  const status = vi.fn(f.api.localModelStatus)
  render(<App api={{ ...f.api, localModelStatus: status }} lang="en" screen="settings" />)
  fireEvent.click(await screen.findByRole('button', { name: 'AI agents' }))
  return Object.assign(f, { status })
}
const card = async () => within((await screen.findByText('Built-in model')).closest('.stack') as HTMLElement)

describe('built-in model settings section', () => {
  it('is absent when the module is off', async () => {
    const f = show('settings', 'empty', [])
    fireEvent.click(await screen.findByRole('button', { name: 'AI agents' }))
    await screen.findByText('AI agents', { selector: 'h2, h3' }).catch(() => {})
    expect(screen.queryByText('Built-in model')).toBeNull()
    expect(f.calls).toEqual([])
  })
  it('shows the size before the click, then downloads the chosen model', async () => {
    const f = await settings('empty')
    await screen.findByText('Built-in model')
    const button = await screen.findByRole('button', { name: 'Download · 5.5 GB' })
    expect(screen.getByText(/Download size: 5\.5 GB/)).toBeTruthy()
    expect(screen.getByText(/Free disk: 214\.7 GB/)).toBeTruthy()
    expect(screen.getByRole('button', { name: 'Apache-2.0' })).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Apache-2.0' }))
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'openLink', args: expect.stringContaining('huggingface') }))
    fireEvent.click(button)
    await screen.findByRole('button', { name: 'Cancel' })
    expect(f.calls).toContainEqual({ name: 'localModelDownload', args: 'gemma-4-e4b' })
  })
  it('says why when the computer is unsupported, with no buttons', async () => {
    const f = show('settings', 'empty')
    f.setLocalModel({ supported: false, reason: 'Needs Apple Silicon.', phase: { state: 'unsupported' } })
    cleanup()
    render(<App api={f.api} lang="en" screen="settings" />)
    fireEvent.click(await screen.findByRole('button', { name: 'AI agents' }))
    await screen.findByText('Needs Apple Silicon.')
    expect(screen.queryByRole('button', { name: /Download/ })).toBeNull()
  })
  it('shows progress while downloading, polls only then, and cancels', async () => {
    const f = await settings('installing')
    await screen.findByText('Downloading the model')
    expect(screen.getByText('39%')).toBeTruthy()
    expect(screen.getByText(/2\.1 GB \/ 5\.5 GB/)).toBeTruthy()
    const status = f.status
    status.mockClear()
    await waitFor(() => expect(status.mock.calls.length).toBeGreaterThanOrEqual(1), { timeout: 2500 })
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    await screen.findByRole('button', { name: /^Download/ })
    status.mockClear()
    await act(async () => void (await new Promise((r) => setTimeout(r, 1300))))
    expect(status).not.toHaveBeenCalled()
    expect(f.calls.map((c) => c.name)).toContain('localModelCancel')
  })
  it('stops a running model and asks before removing it', async () => {
    const f = await settings('running')
    await screen.findByText('Gemma 4 E4B')
    expect(screen.getByText('Running')).toBeTruthy()
    fireEvent.click((await card()).getByRole('button', { name: 'Stop' }))
    await screen.findByText('Ready')
    expect(f.calls.map((c) => c.name)).toContain('localModelStop')
    fireEvent.click((await card()).getByRole('button', { name: 'Remove' }))
    await screen.findByText('Remove the built-in model?')
    expect(f.calls.map((c) => c.name)).not.toContain('localModelRemove')
    fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Cancel' }))
    expect(f.calls.map((c) => c.name)).not.toContain('localModelRemove')
    fireEvent.click((await card()).getByRole('button', { name: 'Remove' }))
    await screen.findByText('Remove the built-in model?')
    fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Remove' }))
    await waitFor(() => expect(f.calls.map((c) => c.name)).toContain('localModelRemove'))
    await screen.findByRole('button', { name: /^Download/ })
  })
  it('shows a failure with a way to retry and to remove', async () => {
    const f = await settings('ready', { phase: { state: 'failed', message: 'The server could not start.' } })
    await screen.findByText('The server could not start.')
    expect((await card()).getByRole('button', { name: 'Remove' })).toBeTruthy()
    fireEvent.click((await card()).getByRole('button', { name: 'Start again' }))
    await waitFor(() => expect(f.calls.map((c) => c.name)).toContain('localModelStop'))
  })
  it('offers a smaller model only when more than one fits', async () => {
    const f = show('settings', 'empty')
    const status = await f.api.localModelStatus()
    f.setLocalModel({ models: status.models.map((m, i) => ({ ...m, fits: i === 1 })) as LocalModelStatus['models'] })
    cleanup()
    render(<App api={f.api} lang="en" screen="settings" />)
    fireEvent.click(await screen.findByRole('button', { name: 'AI agents' }))
    await screen.findByRole('button', { name: 'Download · 5.5 GB' })
    expect(screen.queryByText('Choose a model')).toBeNull()
  })
  it('maps its error codes to short messages', () => {
    for (const code of ['UNSUPPORTED', 'UNKNOWN_MODEL', 'TOO_LARGE', 'NO_SPACE', 'BUSY', 'FAILED']) {
      const text = errorText({ code, message: 'raw detail' }, false)
      expect(text).not.toBe('raw detail')
      expect(errorText({ code, message: 'raw detail' }, true)).not.toBe(text)
    }
  })
})

describe('runner guide offer', () => {
  it('shows the built-in model only when the status carries it', async () => {
    const f = show('guide', 'no-runner')
    await screen.findByRole('button', { name: 'Get the built-in model · 5.5 GB' })
    expect(screen.getByText(/built-in model that runs on this computer/)).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Get the built-in model · 5.5 GB' }))
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'openWindow', args: { window: 'settings', section: 'accounts' } }))
  })
  it('shows no offer without the field', async () => {
    show('guide', 'no-runner', [])
    await screen.findByRole('button', { name: 'Set up a runner' })
    expect(screen.queryByRole('button', { name: /built-in model/ })).toBeNull()
  })
})

describe('accounts list', () => {
  it('offers no edit on the built-in model runner, and still does on others', () => {
    const row = (type: string, runnerId: string) =>
      accountView({
        runnerId, kind: 'http', type, name: `${type} runner`, models: ['m'], protocol: null, hasApiKey: false,
        envCount: 0, billing: 'local', managed: false, tools: 'none', ask: true,
      } as never)
    const noop = () => {}
    render(
      <AgentUiI18nProvider lang="en">
        <AccountSettings
          accounts={[row('localmodel', 'rnr_a'), row('ollama', 'rnr_b')]}
          roleDefaults={{}}
          can={{ editAccounts: true }}
          onEditModels={noop}
          onEditName={noop}
          onEditCredential={noop}
          onEditPrices={noop}
          onRemoveAccount={noop}
        />
      </AgentUiI18nProvider>,
    )
    const removes = screen.getAllByRole('button', { name: 'Remove' })
    expect(removes).toHaveLength(1)
    expect(screen.getAllByRole('button', { name: 'Rename' })).toHaveLength(1)
    expect(screen.getAllByText('Managed by the app')).toHaveLength(1)
  })
})
