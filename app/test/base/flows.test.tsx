import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { App, type ScreenName } from '../../src/base/App'
import { createFakeApi, type FakeState } from '../../src/base/platform/fake'
import type { StandaloneView } from '../../src/base/platform/api'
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
  it('offers the agent on the picker unless brand.json "pickerAgent" leaves it out', async () => {
    const brand = __BRAND__
    const withPickerAgent = (pickerAgent: boolean) =>
      ((globalThis as { __BRAND__?: unknown }).__BRAND__ = { ...brand, pickerAgent })
    try {
      withPickerAgent(true)
      show('home')
      await screen.findByText('No saved servers')
      expect(screen.getByRole('heading', { name: 'Talk to your agent' })).toBeTruthy()
      expect(screen.getByRole('button', { name: 'Agent' })).toBeTruthy()
      cleanup()
      withPickerAgent(false)
      show('home')
      await screen.findByText('No saved servers')
      expect(screen.queryByRole('heading', { name: 'Talk to your agent' })).toBeNull()
      expect(screen.queryByRole('button', { name: 'Open agent' })).toBeNull()
      expect(screen.queryByRole('button', { name: 'Agent' })).toBeNull()
      // The servers are all still there.
      expect(screen.getByRole('textbox', { name: 'Server address' })).toBeTruthy()
    } finally {
      ;(globalThis as { __BRAND__?: unknown }).__BRAND__ = brand
    }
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
  it('saves startup settings and preserves them across tabs', async () => {
    const f = show('settings')
    fireEvent.click(await screen.findByRole('switch', { name: 'Start at login' }))
    await waitFor(async () => expect((await f.api.getSettings()).autostart).toBe(true))
    await click('Updates')
    await click('General')
    expect(screen.getByRole('switch', { name: 'Start at login', checked: true })).toBeTruthy()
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
    const models = await screen.findByRole('dialog', { name: 'Models, effort and permission' })
    expect(within(models).getByText('Local one')).toBeTruthy()
    fireEvent.click(await within(models).findByRole('checkbox', { name: 'llama3.3' }))
    fireEvent.change(within(models).getByRole('textbox', { name: 'Add a model by name' }), { target: { value: ' my-model ' } })
    fireEvent.click(within(models).getByRole('button', { name: 'Add' }))
    // Of what is offered (the server's two and the typed one), the picked one and the typed one.
    expect(within(models).getByText('2 of 3 chosen')).toBeTruthy()
    expect(within(models).queryByRole('combobox', { name: 'Default thinking effort' })).toBeNull()
    fireEvent.click(within(models).getByRole('combobox', { name: 'Default model' }))
    expect(screen.queryByRole('option', { name: 'qwen3' })).toBeNull()
    fireEvent.click(screen.getByRole('option', { name: 'my-model' }))
    fireEvent.click(within(models).getByRole('combobox', { name: 'Default permission' }))
    fireEvent.click(screen.getByRole('option', { name: 'Allow everything' }))
    fireEvent.click(within(models).getByRole('button', { name: 'Load models again' }))
    await within(models).findByRole('button', { name: 'Load models again' })
    fireEvent.click(within(models).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Models, effort and permission' })).toBeNull())
    // In the order shown: the server's list first, then what was typed.
    expect((await f.api.getAgentSettings()).accounts[0]!.models).toEqual(['llama3.3', 'my-model'])
    expect((await f.api.getAgentSettings()).accounts[0]).toMatchObject({ defaultModel: 'my-model', defaultMode: 'bypassPermissions' })
    fireEvent.click((await screen.findAllByRole('button', { name: 'Change API key' }))[0]!)
    const credentialDialog = await screen.findByRole('dialog', { name: 'Change API key' })
    fireEvent.change(within(credentialDialog).getByLabelText('New API key'), { target: { value: 'test-secret' } })
    fireEvent.click(within(credentialDialog).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Change API key' })).toBeNull())
    expect(f.calls.some((c) => c.name === 'setAccountCredential')).toBe(true)
    expect(JSON.stringify(f.calls)).not.toContain('test-secret')
    // It opens again with what is stored checked.
    fireEvent.click((await screen.findAllByRole('button', { name: 'Choose models' }))[0]!)
    const again = await screen.findByRole('dialog', { name: 'Models, effort and permission' })
    expect((within(again).getByRole('checkbox', { name: 'my-model' }) as HTMLInputElement).checked).toBe(true)
    expect((await within(again).findByRole('checkbox', { name: 'qwen3' }) as HTMLInputElement).checked).toBe(false)
    fireEvent.click(within(again).getByRole('checkbox', { name: 'my-model' }))
    fireEvent.click(within(again).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Models, effort and permission' })).toBeNull())
    expect((await f.api.getAgentSettings()).accounts[0]!.defaultModel).toBeFalsy()
    // The automatic way in is the shared detection list, not a parallel settings UI.
    await click('Add AI agent')
    await click('Look again')
    await waitFor(() => expect(f.calls.some((c) => c.name === 'detectRunners')).toBe(true))
    // One found on this computer is added in a press, with the models it was found with.
    fireEvent.click(within((await screen.findByText('Ollama')).closest('li')!).getByRole('button', { name: 'Add' }))
    await waitFor(async () => expect((await f.api.getAgentSettings()).accounts).toHaveLength(3))
    expect((await f.api.getAgentSettings()).accounts[2]!.models).toEqual(['demo-model'])
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Add AI agent' })).toBeNull())
    const tests = await screen.findAllByRole('button', { name: 'Test' })
    fireEvent.click(tests[0]!)
    await screen.findByText('Connection verified.')
    expect(f.calls.some((c) => c.name === 'testAccount')).toBe(true)
  })
  it('adds the same detected CLI twice with separate names and environments, then renames one', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    render(<App api={f.api} lang="en" screen="settings" />)
    await click('AI agents')
    for (const [name, variable] of [['Personal', 'PERSONAL_API_KEY'], ['Work', 'WORK_API_KEY']]) {
      await click('Add AI agent')
      const item = (await screen.findByText('Claude Code')).closest('li')!
      fireEvent.click(within(item).getByRole('button', { name: 'Add' }))
      expect((await screen.findByLabelText('Display name') as HTMLInputElement).value).toBe('Claude Code')
      fill('Display name', name!)
      fireEvent.click(within(await screen.findByRole('dialog', { name: 'Add AI agent' })).getByRole('button', { name: 'Add' }))
      await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Add AI agent' })).toBeNull())
      const accountRow = (await screen.findAllByText(name!))[0]!.closest('li')!
      fireEvent.click(within(accountRow).getByRole('button', { name: 'Edit env vars' }))
      const env = await screen.findByRole('dialog', { name: 'Environment variables' })
      await waitFor(() => expect(within(env).getByRole('button', { name: 'Add a variable' }).getAttribute('aria-disabled')).not.toBe('true'))
      fireEvent.click(within(env).getByRole('button', { name: 'Add a variable' }))
      fireEvent.change(within(env).getByLabelText('Name 1'), { target: { value: variable } })
      fireEvent.change(within(env).getByLabelText('Value 1'), { target: { value: 'private' } })
      fireEvent.click(within(env).getByRole('button', { name: 'Save' }))
      await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Environment variables' })).toBeNull())
    }
    const accounts = (await f.api.getAgentSettings()).accounts
    expect(accounts.map((a) => a.label)).toEqual(['Personal', 'Work'])
    expect(accounts[0]!.id).not.toBe(accounts[1]!.id)
    expect((await f.api.accountEnv(accounts[0]!.id)).map((e) => e.name)).toEqual(['PERSONAL_API_KEY'])
    expect((await f.api.accountEnv(accounts[1]!.id)).map((e) => e.name)).toEqual(['WORK_API_KEY'])
    const first = (await screen.findAllByText('Personal'))[0]!.closest('li')!
    fireEvent.click(within(first).getByRole('button', { name: 'Rename' }))
    const rename = await screen.findByRole('dialog', { name: 'Rename' })
    fireEvent.change(within(rename).getByLabelText('Display name'), { target: { value: 'Home' } })
    fireEvent.click(within(rename).getByRole('button', { name: 'Save' }))
    await waitFor(async () => expect((await f.api.getAgentSettings()).accounts.map((a) => a.label)).toEqual(['Home', 'Work']))
    expect((await f.api.accountEnv(accounts[0]!.id)).map((e) => e.name)).toEqual(['PERSONAL_API_KEY'])
  })

  it('keeps the entered name and shows an error if adding a detected CLI fails', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    let reject!: (error: Error) => void
    f.api.adoptRunner = vi.fn(() => new Promise<string>((_resolve, fail) => { reject = fail }))
    render(<App api={f.api} lang="en" screen="settings" />)
    await click('AI agents')
    await click('Add AI agent')
    fireEvent.click(within((await screen.findByText('Claude Code')).closest('li')!).getByRole('button', { name: 'Add' }))
    fill('Display name', 'My Claude')
    const dialog = await screen.findByRole('dialog', { name: 'Add AI agent' })
    const add = within(dialog).getByRole('button', { name: 'Add' })
    fireEvent.click(add)
    await waitFor(() => expect(add.getAttribute('aria-disabled')).toBe('true'))
    expect(add.getAttribute('aria-busy')).toBe('true')
    fireEvent.click(add)
    expect(f.api.adoptRunner).toHaveBeenCalledTimes(1)
    await act(async () => reject(new Error('Cannot add agent')))
    expect(await within(dialog).findByText(/Cannot add agent/)).toBeTruthy()
    expect((within(dialog).getByLabelText('Display name') as HTMLInputElement).value).toBe('My Claude')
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

  it('shows and edits a CLI agent’s saved environment values', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const cli = await f.api.addAccount({ provider: 'claude', name: 'Claude' })
    await f.api.setAccountEnv(cli.id, [{ name: 'ANTHROPIC_API_KEY', value: 'sk-stored' }])
    render(<App api={f.api} lang="en" screen="settings" />)
    await click('AI agents')
    const open = async () => {
      fireEvent.click((await screen.findAllByRole('button', { name: 'Edit env vars' }))[0]!)
      return screen.findByRole('dialog', { name: 'Environment variables' })
    }
    const env = await open()
    // The stored variable shows its name and value.
    await waitFor(() => expect((within(env).getByLabelText('Name 1') as HTMLInputElement).value).toBe('ANTHROPIC_API_KEY'))
    expect((within(env).getByLabelText('Value 1') as HTMLInputElement).value).toBe('sk-stored')
    expect((within(env).getByLabelText('Value 1') as HTMLInputElement).type).toBe('text')
    // A renamed variable keeps its exact case; an empty value is valid.
    fireEvent.change(within(env).getByLabelText('Name 1'), { target: { value: 'other_api_key' } })
    expect((within(env).getByLabelText('Name 1') as HTMLInputElement).value).toBe('other_api_key')
    expect(within(env).getByRole('button', { name: 'Save' }).getAttribute('aria-disabled')).not.toBe('true')
    fireEvent.change(within(env).getByLabelText('Name 1'), { target: { value: 'ANTHROPIC_API_KEY' } })
    expect(within(env).getByRole('button', { name: 'Save' }).getAttribute('aria-disabled')).not.toBe('true')
    fireEvent.change(within(env).getByLabelText('Value 1'), { target: { value: 'updated-value' } })
    // A new variable needs a name, but its value may be empty.
    fireEvent.click(within(env).getByRole('button', { name: 'Add a variable' }))
    const save = within(env).getByRole('button', { name: 'Save' })
    const off = () => save.getAttribute('aria-disabled') === 'true'
    expect(off()).toBe(true)
    fireEvent.change(within(env).getByLabelText('Name 2'), { target: { value: 'MY_API_TOKEN' } })
    expect(off()).toBe(false)
    fireEvent.change(within(env).getByLabelText('Value 2'), { target: { value: 't-1' } })
    expect(off()).toBe(false)
    fireEvent.click(within(env).getByRole('button', { name: 'Add a variable' }))
    fireEvent.change(within(env).getByLabelText('Name 3'), { target: { value: 'CLAUDE_CONFIG_DIR' } })
    fireEvent.change(within(env).getByLabelText('Value 3'), { target: { value: '/example/config' } })
    fireEvent.click(within(env).getByRole('button', { name: 'Add a variable' }))
    fireEvent.change(within(env).getByLabelText('Name 4'), { target: { value: ' mixed Name ' } })
    fireEvent.click(save)
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Environment variables' })).toBeNull())
    // The visible values are sent for this account.
    expect(f.calls.at(-1)).toEqual({
      name: 'setAccountEnv',
      args: { id: cli.id, env: [{ name: 'ANTHROPIC_API_KEY', set: true }, { name: 'MY_API_TOKEN', set: true }, { name: 'CLAUDE_CONFIG_DIR', set: true }, { name: ' mixed Name ', set: true }] },
    })
    expect((await f.api.accountEnv(cli.id)).map((e) => e.name)).toEqual([' mixed Name ', 'ANTHROPIC_API_KEY', 'CLAUDE_CONFIG_DIR', 'MY_API_TOKEN'])
    expect((await f.api.accountEnv(cli.id)).find((e) => e.name === 'ANTHROPIC_API_KEY')?.value === 'updated-value').toBe(true)
    await screen.findByText(/4 env vars/)
    // Removing one sends the rest.
    const again = await open()
    await waitFor(() => expect(within(again).getAllByRole('button', { name: 'Remove' })).toHaveLength(4))
    expect((within(again).getByLabelText('Value 3') as HTMLInputElement).value).toBe('/example/config')
    fireEvent.click(within(again).getAllByRole('button', { name: 'Remove' })[1]!)
    fireEvent.click(within(again).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Environment variables' })).toBeNull())
    expect((await f.api.accountEnv(cli.id)).map((e) => e.name)).toEqual([' mixed Name ', 'CLAUDE_CONFIG_DIR', 'MY_API_TOKEN'])
  })
  it('does not show global work folder controls in settings', async () => {
    const f = show('settings')
    await click('AI agents')
    await waitFor(() => expect(screen.queryByText('Loading…')).toBeNull())
    expect(screen.queryByRole('button', { name: 'Add folder' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Choose…' })).toBeNull()
    expect(f.calls.some((c) => c.name === 'registerFolder')).toBe(false)
  })
  it('offers one update action and confirms before installing when both updates are ready', async () => {
    const f = show('settings')
    await click('Updates')
    await click('Check for updates')
    expect(screen.queryByText('App and screens')).toBeNull()
    expect(screen.queryByText(/^Screens /)).toBeNull()
    await screen.findByText('Update available')
    expect(screen.getAllByRole('button', { name: 'Apply update' })).toHaveLength(1)
    await click('Apply update')
    expect(f.calls.some((c) => c.name === 'installAppUpdate' || c.name === 'restartUi')).toBe(false)
    await click('Cancel')
    expect(f.calls.some((c) => c.name === 'installAppUpdate' || c.name === 'restartUi')).toBe(false)
    await click('Apply update')
    await click('Apply')
    await waitFor(() => expect(f.calls.some((c) => c.name === 'installAppUpdate')).toBe(true))
    expect(f.calls.some((c) => c.name === 'restartUi')).toBe(false)
  })
  it('uses the same update action to restart when only downloaded assets are ready', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const getUpdates = f.api.getUpdates
    f.api.getUpdates = async () => ({ ...(await getUpdates()), app: { state: 'latest' }, ui: { state: 'ready', build: 987654 } })
    render(<App api={f.api} lang="en" screen="settings" />)
    await click('Updates')
    await screen.findByText('Ready after restart')
    expect(screen.queryByText(/987654/)).toBeNull()
    await click('Apply update')
    await screen.findByText('The app will restart to apply the update. Finish your work first.')
    await click('Apply')
    await waitFor(() => expect(f.calls.some((c) => c.name === 'restartUi')).toBe(true))
    expect(f.calls.some((c) => c.name === 'installAppUpdate')).toBe(false)
  })
  it('waits for the download before offering to apply a pending update', async () => {
    const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const getUpdates = f.api.getUpdates
    f.api.getUpdates = async () => ({ ...(await getUpdates()), app: { state: 'available', version: '0.0.1', changes: null, source: 'Preview' }, ui: { state: 'downloading' } })
    render(<App api={f.api} lang="en" screen="settings" />)
    await click('Updates')
    await screen.findByText('Downloading')
    expect(screen.getByRole('button', { name: 'Apply update' }).getAttribute('aria-disabled')).toBe('true')
    expect(screen.getByRole('button', { name: 'Check for updates' }).getAttribute('aria-disabled')).toBe('true')
    expect(f.calls.some((c) => c.name === 'installAppUpdate' || c.name === 'restartUi')).toBe(false)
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
  it('removes Standalone from its server section and keeps data actions apart', async () => {
    const f = show('standalone', 'ready')
    await screen.findByRole('heading', { name: 'Data' })
    expect(screen.queryByText(/program/i)).toBeNull()
    await click('Remove Standalone')
    const dialog = await screen.findByRole('alertdialog')
    within(dialog).getByText('Remove Standalone?')
    fireEvent.click(within(dialog).getByRole('button', { name: 'Continue' }))
    await waitFor(() => expect(f.calls.some((c) => c.name === 'standaloneDeletePackage')).toBe(true))
    expect(f.calls.some((c) => c.name === 'standaloneDeleteData')).toBe(false)
    await screen.findByText('Not installed')
    expect(screen.queryByRole('button', { name: 'Remove Standalone' })).toBeNull()
  })
  it('offers the https address a failed start names as a link', async () => {
    const f = createFakeApi({ lang: 'en', state: 'error', stepMs: 0 })
    const url = 'https://aka.ms/vs/17/release/vc_redist.x64.exe'
    const api = {
      ...f.api,
      standaloneStatus: async () => ({
        ...(await f.api.standaloneStatus()),
        status: { state: 'failed' as const, code: 'PG_DLL_MISSING', message: `Download it from ${url}, then start again.` },
      }),
    }
    render(<App api={api} lang="en" screen="standalone" />)
    await click('Open the link')
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'openLink', args: url }))
  })
  it('shows every phase of the work while it is under way, with why the buttons wait', async () => {
    const installing = 'The server starts by itself once installed.'
    const starting = 'You can open it once the server is ready.'
    const cases: [Partial<StandaloneView>, string, number | null, string | null, string][] = [
      [{ installing: true, progress: null }, 'Preparing the install', null, null, installing],
      [
        { installing: true, progress: { phase: 'downloading', done: 24_600_000, total: 61_500_000 } },
        'Downloading',
        40,
        '24.6 MB / 61.5 MB',
        installing,
      ],
      [{ installing: true, progress: { phase: 'verifying', done: 61, total: 61 } }, 'Verifying signature', 100, null, installing],
      [{ installing: true, progress: { phase: 'unpacking', done: 1, total: 4 } }, 'Unpacking', 25, null, installing],
      [
        { installed: true, status: { state: 'starting', stage: 'data-init', label: { ko: '데이터 준비 중…', en: 'Preparing the data…' } } },
        'Starting the server',
        null,
        'Preparing the data…',
        starting,
      ],
      [
        { installed: true, status: { state: 'starting', stage: 'seed', label: { ko: '초기 데이터 추가 중…' } } },
        'Starting the server',
        null,
        '초기 데이터 추가 중…',
        starting,
      ],
      [
        { installed: true, status: { state: 'starting', stage: 'not-named' } },
        'Starting the server',
        null,
        'The first start takes a little longer.',
        starting,
      ],
      [{ installed: true, status: { state: 'starting' } }, 'Starting the server', null, 'The first start takes a little longer.', starting],
      [{ installed: true, status: { state: 'stopping' } }, 'Stopping', null, null, 'Wait for the server to stop.'],
      [{ installed: true, deleting: true }, 'Deleting', null, null, 'Wait for the deletion to finish.'],
    ]
    for (const [view, title, percent, detail, wait] of cases) {
      const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
      const api = { ...f.api, standaloneStatus: async () => ({ ...(await f.api.standaloneStatus()), ...view }) }
      render(<App api={api} lang="en" screen="standalone" />)
      const bar = await screen.findByRole('progressbar', { name: title })
      expect(bar.getAttribute('aria-valuenow'), title).toBe(percent === null ? null : String(percent))
      if (detail) screen.getByText(detail)
      screen.getByText(wait)
      for (const button of ['Install', 'Start', 'Check for updates']) {
        const found = screen.queryByRole('button', { name: button })
        if (found) expect(found.hasAttribute('disabled') || found.getAttribute('aria-disabled') === 'true', button).toBe(true)
      }
      cleanup()
    }
  })
  it('shows the server’s Korean words on a Korean page', async () => {
    const f = createFakeApi({ lang: 'ko', state: 'starting', stepMs: 0 })
    render(<App api={f.api} lang="ko" screen="standalone" />)
    await screen.findByRole('progressbar', { name: '서버를 시작하는 중입니다' })
    screen.getByText('데이터 준비 중…')
    screen.getByText('서버가 준비되면 열 수 있습니다.')
  })
  it('shows nothing under way once the server is up or has failed', async () => {
    for (const state of ['running', 'error', 'ready'] as const) {
      show('standalone', state)
      await screen.findByRole('heading', { name: 'Standalone server' })
      expect(screen.queryByRole('progressbar'), state).toBeNull()
      cleanup()
    }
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
  expect(screen.queryByRole('button', { name: 'Storage recovery' })).toBeNull()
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
