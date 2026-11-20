import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { App, type ScreenName } from '../../src/base/App'
import { createFakeApi, type FakeState } from '../../src/base/platform/fake'
import { setModules } from './modules'
function show(page: ScreenName, state: FakeState = 'empty') {
  const fake = createFakeApi({ lang: 'en', state, stepMs: 0 })
  render(<App api={fake.api} lang="en" screen={page} />)
  return fake
}
const click = async (name: string) => fireEvent.click(await screen.findByRole('button', { name }))
const fill = (name: string, value: string) =>
  fireEvent.change(screen.getByRole('textbox', { name }), { target: { value } })

describe('bundled screen flows', () => {
  it('opens a probed server in a tab, forgets it, and reaches standalone', async () => {
    setModules(['servers', 'standalone'])
    const f = show('home')
    await screen.findByText('No saved servers')
    fill('Server address', 'https://new.example/path')
    await click('Add and open server')
    await waitFor(() =>
      expect(f.calls).toContainEqual({ name: 'openServer', args: { url: 'https://new.example', tabbed: true } }),
    )
    await click('Forget')
    await screen.findByText('No saved servers')
    await click('Manage standalone')
    expect(f.calls.some((c) => c.name === 'openStandalone')).toBe(true)
  })
  it('keeps a bad server address and shows an error without opening anything', async () => {
    const f = show('home')
    fill('Server address', 'javascript:alert(1)')
    await click('Add and open server')
    await screen.findByRole('alert')
    expect(f.calls.some((c) => c.name === 'openServer')).toBe(false)
    expect((screen.getByRole('textbox', { name: 'Server address' }) as HTMLInputElement).value).toBe(
      'javascript:alert(1)',
    )
  })
  it('starts and sends a server-free conversation using AgentSide', async () => {
    const f = show('agent')
    await click('New conversation')
    const composer = await screen.findByRole('textbox')
    composer.textContent = 'Help me plan a task'
    fireEvent.input(composer)
    await click('Send')
    await waitFor(() => expect(f.api.agent.sessions.getSnapshot()).toHaveLength(1))
    const id = f.api.agent.sessions.getSnapshot()[0]!.id
    await waitFor(() =>
      expect(
        f.api.agent
          .conversation(id)
          .getSnapshot()
          ?.items.some((i) => i.kind === 'assistant'),
      ).toBe(true),
    )
    expect(f.calls.some((c) => c.name === 'openServer')).toBe(false)
  })
  it('saves general settings and preserves an unsaved name across tabs', async () => {
    const f = show('settings')
    await screen.findByRole('textbox', { name: 'Device name' })
    fill('Device name', 'My desktop')
    await click('Updates')
    await click('General')
    expect((screen.getByRole('textbox', { name: 'Device name' }) as HTMLInputElement).value).toBe('My desktop')
    await click('Save name')
    await screen.findByText('Saved.')
    expect((await f.api.getSettings()).deviceName).toBe('My desktop')
    fireEvent.click(screen.getByRole('switch', { name: 'Start at login' }))
    await waitFor(async () => expect((await f.api.getSettings()).autostart).toBe(true))
  })
  it('offers only clearing the conversation history for the app’s own screen, after asking', async () => {
    setModules(['servers', 'standalone'])
    const f = show('settings', 'ready')
    await screen.findByRole('heading', { name: 'Connected screens' })
    expect(screen.queryByRole('button', { name: 'Remove connection' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Pause' })).toBeNull()
    expect(screen.queryByRole('textbox', { name: 'Screen label' })).toBeNull()
    await click('Clear conversation history')
    const dialog = await screen.findByRole('alertdialog')
    expect(f.calls.some((c) => c.name === 'clearOriginHistory')).toBe(false)
    fireEvent.click(within(dialog).getByRole('button', { name: 'Clear' }))
    await screen.findByText('Removed 0 conversation(s).')
    expect(f.calls).toContainEqual({ name: 'clearOriginHistory', args: 'app://bundled' })
  })
  it('offers “Start in the tray” only in a build with a tray (brand.json `tray`)', async () => {
    const brand = (globalThis as unknown as { __BRAND__: { tray: boolean } }).__BRAND__
    const built = brand.tray
    try {
      for (const tray of [false, true]) {
        brand.tray = tray
        show('settings')
        await screen.findByRole('switch', { name: 'Start at login' })
        expect(screen.queryByRole('switch', { name: 'Start in the tray' }) !== null).toBe(tray)
        cleanup()
      }
    } finally {
      brand.tray = built
    }
  })
  it('adds two accounts of one provider, detects and tests a runner', async () => {
    const f = show('settings')
    await click('AI agents')
    for (const name of ['Local one', 'Local two']) {
      await click('Add AI agent')
      // What is on this computer is looked for as the window opens.
      await waitFor(() => expect(f.calls.some((c) => c.name === 'detectRunners')).toBe(true))
      fireEvent.click(await screen.findByRole('radio', { name: 'Manual' }))
      // Every kind of server the app knows is offered, not only the common ones.
      if (name === 'Local one') {
        fireEvent.click(await screen.findByRole('combobox', { name: 'Provider' }))
        for (const kind of ['Ollama', 'LM Studio', 'vLLM', 'KoboldCpp', 'Anthropic API']) expect(screen.getByRole('option', { name: kind })).toBeTruthy()
        fireEvent.click(screen.getByRole('option', { name: 'Ollama' }))
      }
      fill('Display name', name)
      await click('Save')
      await screen.findAllByText(name)
    }
    expect((await f.api.getAgentSettings()).accounts).toHaveLength(2)
    // The first one added says where conversations begin.
    expect(await screen.findByText('An AI agent is ready')).toBeTruthy()
    await click('Open conversations')
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'openWindow', args: { window: 'agent' } }))
    // An agent's models are chosen from its row: what its server lists, and typed names.
    fireEvent.click((await screen.findAllByRole('button', { name: 'Choose models' }))[0]!)
    const models = await screen.findByRole('dialog', { name: 'Choose models' })
    expect(within(models).getByText('Local one')).toBeTruthy()
    fireEvent.click(await within(models).findByRole('checkbox', { name: 'llama3.3' }))
    fireEvent.change(within(models).getByRole('textbox', { name: 'Add a model by name' }), { target: { value: ' my-model ' } })
    fireEvent.click(within(models).getByRole('button', { name: 'Add' }))
    // Of what is offered (the server's two and the typed one), the picked one and the typed one.
    expect(within(models).getByText('2 of 3 chosen')).toBeTruthy()
    // An HTTP agent has no thinking effort or permission mode of its own to set.
    expect(within(models).queryByRole('combobox', { name: 'Default thinking effort' })).toBeNull()
    fireEvent.click(within(models).getByRole('button', { name: 'Load models again' }))
    await within(models).findByRole('button', { name: 'Load models again' })
    fireEvent.click(within(models).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Choose models' })).toBeNull())
    // In the order shown: the server's list first, then what was typed.
    expect((await f.api.getAgentSettings()).accounts[0]!.models).toEqual(['llama3.3', 'my-model'])
    // It opens again with what is stored checked.
    fireEvent.click((await screen.findAllByRole('button', { name: 'Choose models' }))[0]!)
    const again = await screen.findByRole('dialog', { name: 'Choose models' })
    expect((within(again).getByRole('checkbox', { name: 'my-model' }) as HTMLInputElement).checked).toBe(true)
    expect((await within(again).findByRole('checkbox', { name: 'qwen3' }) as HTMLInputElement).checked).toBe(false)
    fireEvent.click(within(again).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Choose models' })).toBeNull())
    // The automatic way in is the shared detection list, not a parallel settings UI.
    await click('Add AI agent')
    await click('Look again')
    await waitFor(() => expect(f.calls.some((c) => c.name === 'detectRunners')).toBe(true))
    // One found on this computer is added in a press, with the models it was found with.
    await click('Add')
    await waitFor(async () => expect((await f.api.getAgentSettings()).accounts).toHaveLength(3))
    expect((await f.api.getAgentSettings()).accounts[2]!.models).toEqual(['demo-model'])
    await click('Close')
    const tests = await screen.findAllByRole('button', { name: 'Test' })
    fireEvent.click(tests[0]!)
    await screen.findByText('Connection verified.')
    expect(f.calls.some((c) => c.name === 'testAccount')).toBe(true)
  })
  it('sets where a CLI agent’s new conversations start: its thinking effort and permission', async () => {
    const CLI_DIALOG = 'Models, effort and permission'
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const cli = await f.api.addAccount({ provider: 'claude', name: 'Claude' })
    render(<App api={f.api} lang="en" screen="settings" />)
    await click('AI agents')
    await click(CLI_DIALOG)
    const models = await screen.findByRole('dialog', { name: CLI_DIALOG })
    // The two defaults stand first: under a long list of models they were out of sight.
    const effortBox = within(models).getByRole('combobox', { name: 'Default thinking effort' })
    const firstModel = await within(models).findByRole('checkbox', { name: 'sonnet' })
    expect(effortBox.compareDocumentPosition(firstModel) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    // The documented aliases are offered, none chosen until picked.
    fireEvent.click(await within(models).findByRole('checkbox', { name: 'sonnet' }))
    const pick = async (label: string, option: string) => {
      const box = within(models).getByRole('combobox', { name: label })
      fireEvent.click(box)
      await waitFor(() => expect(box.getAttribute('aria-expanded')).toBe('true'))
      fireEvent.click(within(document.getElementById(box.getAttribute('aria-controls')!)!).getByRole('option', { name: option }))
    }
    await pick('Default thinking effort', 'High')
    await pick('Default permission', 'Plan only')
    fireEvent.click(within(models).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: CLI_DIALOG })).toBeNull())
    expect(f.calls).toContainEqual({ name: 'setAccountModels', args: { id: cli.id, models: ['sonnet'] } })
    expect(f.calls).toContainEqual({ name: 'setAccountDefaults', args: { id: cli.id, effort: 'high', mode: 'plan' } })
    // Saved again without touching them, the defaults are not written again.
    await click(CLI_DIALOG)
    const again = await screen.findByRole('dialog', { name: CLI_DIALOG })
    fireEvent.click(within(again).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: CLI_DIALOG })).toBeNull())
    expect(f.calls.filter((c) => c.name === 'setAccountDefaults')).toHaveLength(1)
  })
  it('selects and clears every model of the list at once', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const cli = await f.api.addAccount({ provider: 'claude', name: 'Claude' })
    await f.api.setAccountModels(cli.id, ['sonnet'])
    render(<App api={f.api} lang="en" screen="settings" />)
    await click('AI agents')
    await click('Models, effort and permission')
    const models = await screen.findByRole('dialog', { name: 'Models, effort and permission' })
    const boxes = async () => (await within(models).findAllByRole('checkbox')) as HTMLInputElement[]
    await within(models).findByRole('checkbox', { name: 'haiku' })
    expect((await boxes()).filter((b) => b.checked).map((b) => b.getAttribute('aria-label') ?? b.name)).toHaveLength(1)
    await within(models).findByText('1 of 4 chosen')
    fireEvent.click(within(models).getByRole('button', { name: 'Select all' }))
    await within(models).findByText('4 of 4 chosen')
    expect((await boxes()).every((b) => b.checked)).toBe(true)
    expect(within(models).getByRole('button', { name: 'Select all' }).getAttribute('aria-disabled')).toBe('true')
    fireEvent.click(within(models).getByRole('button', { name: 'Clear all' }))
    await within(models).findByText('0 of 4 chosen')
    expect((await boxes()).some((b) => b.checked)).toBe(false)
    fireEvent.click(within(models).getByRole('button', { name: 'Select all' }))
    fireEvent.click(within(models).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Models, effort and permission' })).toBeNull())
    // In the order shown.
    expect(f.calls.filter((c) => c.name === 'setAccountModels').at(-1)).toEqual({
      name: 'setAccountModels',
      args: { id: cli.id, models: ['fable', 'haiku', 'opus', 'sonnet'] },
    })
  })

  it('edits a CLI agent’s environment variables by name, never reading a value back', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const cli = await f.api.addAccount({ provider: 'claude', name: 'Claude' })
    await f.api.setAccountEnv(cli.id, [{ name: 'ANTHROPIC_API_KEY', value: 'sk-stored' }])
    render(<App api={f.api} lang="en" screen="settings" />)
    await click('AI agents')
    const open = async () => {
      fireEvent.click((await screen.findAllByRole('button', { name: 'More' }))[0]!)
      fireEvent.click(await screen.findByRole('menuitem', { name: 'Edit env vars' }))
      return screen.findByRole('dialog', { name: 'Environment variables' })
    }
    const env = await open()
    // The stored variable shows its name and an empty value.
    await waitFor(() => expect((within(env).getByLabelText('Name 1') as HTMLInputElement).value).toBe('ANTHROPIC_API_KEY'))
    expect((within(env).getByLabelText('Value 1') as HTMLInputElement).value).toBe('')
    expect(env.textContent).not.toContain('sk-stored')
    // Renamed, a stored variable has no value to keep: one has to be entered. The name is upper case.
    fireEvent.change(within(env).getByLabelText('Name 1'), { target: { value: 'other_api_key' } })
    expect((within(env).getByLabelText('Name 1') as HTMLInputElement).value).toBe('OTHER_API_KEY')
    expect(within(env).getByRole('button', { name: 'Save' }).getAttribute('aria-disabled')).toBe('true')
    fireEvent.change(within(env).getByLabelText('Name 1'), { target: { value: 'ANTHROPIC_API_KEY' } })
    expect(within(env).getByRole('button', { name: 'Save' }).getAttribute('aria-disabled')).not.toBe('true')
    // A new one needs a name and a value before it can be saved.
    fireEvent.click(within(env).getByRole('button', { name: 'Add a variable' }))
    const save = within(env).getByRole('button', { name: 'Save' })
    const off = () => save.getAttribute('aria-disabled') === 'true'
    expect(off()).toBe(true)
    fireEvent.change(within(env).getByLabelText('Name 2'), { target: { value: 'MY_API_TOKEN' } })
    expect(off()).toBe(true)
    fireEvent.change(within(env).getByLabelText('Value 2'), { target: { value: 't-1' } })
    expect(off()).toBe(false)
    fireEvent.click(save)
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Environment variables' })).toBeNull())
    // The untouched one is sent without a value, which keeps it.
    expect(f.calls.at(-1)).toEqual({
      name: 'setAccountEnv',
      args: { id: cli.id, env: [{ name: 'ANTHROPIC_API_KEY', set: false }, { name: 'MY_API_TOKEN', set: true }] },
    })
    expect(await f.api.accountEnv(cli.id)).toEqual(['ANTHROPIC_API_KEY', 'MY_API_TOKEN'])
    await screen.findByText(/2 env vars/)
    // Removing one sends the rest.
    const again = await open()
    await waitFor(() => expect(within(again).getAllByRole('button', { name: 'Remove' })).toHaveLength(2))
    fireEvent.click(within(again).getAllByRole('button', { name: 'Remove' })[0]!)
    fireEvent.click(within(again).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Environment variables' })).toBeNull())
    expect(await f.api.accountEnv(cli.id)).toEqual(['MY_API_TOKEN'])
  })
  it('registers work folders using keys on the bundled origin', async () => {
    const f = show('settings')
    await click('AI agents')
    await click('Add folder')
    fill('Folder label', 'docs')
    await click('Choose folder')
    await waitFor(() =>
      expect(f.calls).toContainEqual({ name: 'registerFolder', args: { origin: 'app://bundled', key: 'docs' } }),
    )
    expect((await f.api.getAgentSettings()).folders[0]?.key).toBe('docs')
  })
  it('checks updates and requires confirmation before restart', async () => {
    const f = show('settings')
    await click('Updates')
    await click('Check for updates')
    await click('Apply screen update')
    expect(f.calls.some((c) => c.name === 'restartUi')).toBe(false)
    await click('Cancel')
    expect(f.calls.some((c) => c.name === 'restartUi')).toBe(false)
    await click('Apply screen update')
    await click('Apply')
    await waitFor(() => expect(f.calls.some((c) => c.name === 'restartUi')).toBe(true))
  })
  it('offers recovery even when settings cannot open and guards reset twice', async () => {
    const f = show('settings', 'error')
    await click('Storage recovery')
    expect(screen.getByRole('button', { name: 'Reset agent storage' }).getAttribute('aria-disabled')).toBe('true')
    fill('Type RESET to continue', 'RESET')
    await click('Reset agent storage')
    expect(f.calls.some((c) => c.name === 'resetStorage')).toBe(false)
    await click('Request reset')
    await waitFor(() => expect(f.calls.some((c) => c.name === 'resetStorage')).toBe(true))
    await screen.findByText('Storage was reset. Restart the app.')
  })
  it('filters, copies only visible logs and clears them', async () => {
    const f = show('logs', 'ready')
    await screen.findByText('Bundled page connected.')
    fireEvent.change(screen.getByRole('searchbox', { name: 'Search logs' }), { target: { value: 'runner' } })
    await click('Copy visible lines')
    const copied = f.calls.find((c) => c.name === 'copyText')?.args
    expect(copied).toContain('Local runner detected.')
    expect(copied).not.toContain('Bundled page')
    await click('Clear')
    fireEvent.change(screen.getByRole('searchbox', { name: 'Search logs' }), { target: { value: '' } })
    await screen.findByText('No logs yet')
  })
  it('marks the lines that say they are an error or a warning', async () => {
    const f = show('logs', 'ready')
    f.appendLog('[tauri] WARNING a plugin is slow')
    f.appendLog("thread 'main' panicked at src/lib.rs")
    await click('Refresh')
    expect(await screen.findByRole('img', { name: 'Warning' })).toBeTruthy()
    expect(screen.getAllByRole('img', { name: 'Error' })).toHaveLength(1)
    // An ordinary line carries no mark.
    expect(screen.getAllByRole('img')).toHaveLength(2)
  })
  it('installs, starts, opens, stops and updates standalone', async () => {
    const f = show('standalone')
    await click('Install')
    await click('Start')
    await screen.findByText('Running')
    await click('Open')
    await click('Stop')
    await screen.findByText('Stopped')
    await click('Check for updates')
    expect(
      f.calls.filter((c) => ['standaloneStart', 'standaloneOpen', 'standaloneStop'].includes(c.name)),
    ).toHaveLength(3)
  })
  it('cancels an install and guards standalone data deletion', async () => {
    const f = show('standalone', 'installing')
    await click('Cancel install')
    await screen.findByText('Not installed')
    await click('Reset data')
    await click('Cancel')
    expect(f.calls.some((c) => c.name === 'standaloneDeleteData')).toBe(false)
    await click('Reset data')
    const dialog = await screen.findByRole('alertdialog')
    fireEvent.click(within(dialog).getByRole('button', { name: 'Continue' }))
    await waitFor(() => expect(f.calls.some((c) => c.name === 'standaloneDeleteData')).toBe(true))
  })
  it('renders Korean screens with the build-time product name', async () => {
    const f = createFakeApi({ lang: 'ko', state: 'empty' })
    render(<App api={f.api} lang="ko" screen="home" />)
    await screen.findByText('저장된 서버가 없습니다')
    expect(screen.getByRole('heading', { name: __BRAND__.productName })).toBeTruthy()
    await act(async () => {})
  })
})

it('routes a fake tool question through the shared permission box', async () => {
  // A made-up app tool, which the pretend agent calls behind the approval.
  const f = createFakeApi({
    lang: 'en',
    state: 'empty',
    stepMs: 0,
    agent: { tools: { save_item: async () => ({ id: 1 }) }, reply: async (turn) => void (await turn.call('save_item', { title: turn.text })) },
  })
  render(<App api={f.api} lang="en" screen="agent" />)
  await click('New conversation')
  const composer = await screen.findByRole('textbox')
  composer.textContent = 'Save this'
  fireEvent.input(composer)
  await click('Send')
  await click('Allow once')
  const id = f.api.agent.sessions.getSnapshot()[0]!.id
  await waitFor(() => expect(f.api.agent.conversation(id).getSnapshot()?.permissions).toHaveLength(0))
  await waitFor(() =>
    expect(
      f.api.agent
        .conversation(id)
        .getSnapshot()
        ?.items.some((i) => i.kind === 'tool' && i.resultOk),
    ).toBe(true),
  )
})
it('chooses and clears the native default folder', async () => {
  const f = show('settings')
  await click('AI agents')
  await click('Choose…')
  await waitFor(async () => expect((await f.api.getAgentSettings()).session.defaultFolderLabel).toBe('example'))
  await click('Clear')
  await waitFor(async () => expect((await f.api.getAgentSettings()).session.defaultFolderLabel).toBeUndefined())
})

it('can cancel an installation while its original request is still pending', async () => {
  const f = createFakeApi({ lang: 'en', state: 'empty' })
  let finish!: () => void
  const api = {
    ...f.api,
    standaloneInstallLatest: async () => {
      await new Promise<void>((resolve) => {
        finish = resolve
      })
      return f.api.standaloneStatus()
    },
    standaloneStatus: async () => ({ ...(await f.api.standaloneStatus()), installing: !!finish }),
    standaloneCancelInstall: async () => {
      f.calls.push({ name: 'cancelPendingInstall' })
      finish()
    },
  }
  render(<App api={api} lang="en" screen="standalone" />)
  await click('Install')
  await waitFor(() => screen.getByRole('button', { name: 'Cancel install' }), { timeout: 2500 })
  await click('Cancel install')
  await waitFor(() => expect(f.calls.some((c) => c.name === 'cancelPendingInstall')).toBe(true))
})

it('does not offer empty accounts or a destructive reset when native integration is unavailable', async () => {
  const { createTauriApi, pendingAgentSettings } = await import('../../src/base/platform/tauri')
  const fake = createFakeApi({ lang: 'en' })
  const api = createTauriApi(fake.api.agent, pendingAgentSettings)
  render(<App api={api} lang="en" screen="settings" />)
  await click('AI agents')
  await screen.findByText('Account and folder settings are not available in this build.')
  expect(screen.queryByRole('button', { name: 'Add AI agent' })).toBeNull()
  await click('Storage recovery')
  expect(screen.getByText('Storage recovery is unavailable')).toBeTruthy()
  expect(screen.queryByRole('button', { name: 'Reset agent storage' })).toBeNull()
})

it('opens updates from the native settings flag and event without URL navigation', async () => {
  window.__APP_SHOW_UPDATES__ = true
  try {
    show('settings', 'ready')
    await screen.findByRole('button', { name: 'Check for updates' })
    await click('General')
    expect(screen.queryByRole('button', { name: 'Check for updates' })).toBeNull()
    act(() => window.dispatchEvent(new Event('app-show-updates')))
    expect(screen.getByRole('button', { name: 'Check for updates' })).toBeTruthy()
  } finally {
    delete window.__APP_SHOW_UPDATES__
  }
})
