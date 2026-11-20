// The settings window over the real adapters (createTauriApi + createAgentSettings), with the IPC
// and the sealed transport answering the way the Rust side does: masked rows, `accounts_set_prices`
// replacing the whole map, `workspace.set-defaults` keeping an absent field and clearing an empty one.
// The fake API is richer than the wire, so these properties are checked here and not over it.
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { LocalRelayTransport } from '@ari/agent-client'
import { App } from '../../src/base/App'
import { createAgentSettings } from '../../src/base/platform/agentSettings'
import { createTauriApi, type Invoke } from '../../src/base/platform/tauri'
import { createFakeApi } from '../../src/base/platform/fake'
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: vi.fn() }))

class Recording extends LocalRelayTransport {
  sent: [string, Record<string, unknown>][] = []
  answers: Record<string, unknown> = {}
  constructor() {
    super({ deploymentId: 'dpl_test', deviceId: 'dev_test' } as unknown as ConstructorParameters<typeof LocalRelayTransport>[0])
  }
  override async control(type: string, fields: Record<string, unknown>) {
    this.sent.push([type, fields])
    return this.answers[type]
  }
}

type Prices = Record<string, { inPerMTok: number; outPerMTok: number }>

/**
 * `runners::masked` for an HTTP runner with a key. `withPrices` is the row once it carries the
 * account's stored `prices` (always present, `{}` when none); without it, the row as it is today.
 */
function harness({ withPrices, extraPrompt }: { withPrices: boolean; extraPrompt?: string }) {
  const stored: Prices = { m1: { inPerMTok: 1, outPerMTok: 2 } }
  const row = () => ({
    runnerId: 'rnr_a', kind: 'http', type: 'openai-compat', name: 'Paid API', models: ['m1', 'm2'], protocol: null,
    hasApiKey: true, envCount: 0, billing: 'metered', managed: false, tools: 'none', ask: true,
    ...(withPrices ? { prices: structuredClone(stored) } : {}),
  })
  const rowB = () => ({ ...row(), runnerId: 'rnr_b', name: 'Other API', models: ['b1'], ...(withPrices ? { prices: {} } : {}) })
  const ipc = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
    if (cmd === 'accounts_status') return args!.id === 'rnr_a' ? row() : rowB()
    if (cmd === 'accounts_usage') return []
    if (cmd === 'accounts_test') return { ok: false, detail: 'The server refused the key (401).' }
    if (cmd === 'accounts_set_prices') {
      // manage::set_prices: `a.prices = prices` — a replacement.
      for (const k of Object.keys(stored)) delete stored[k]
      Object.assign(stored, args!.prices)
      return row()
    }
    return undefined
  })
  const transport = new Recording()
  transport.answers = {
    get 'runners.list'() {
      return { runners: [row(), rowB()] }
    },
    'settings.get': { session: { idleTimeoutMin: 30, connectMcp: true }, mcp: { configured: false } },
    // Workspace.to_json_for: no extraPrompt.
    'workspace.list': {
      workspaces: [
        {
          workspaceId: 'wks_a', key: 'alpha', hasRoot: true, defaultRunnerId: 'rnr_a', defaultModel: 'm1',
          ...(extraPrompt ? { extraPrompt } : {}),
        },
      ],
    },
    'workspace.set-defaults': { workspaceId: 'wks_a', key: 'alpha', hasRoot: true },
    // runners.test answers { ok, message }; the transport maps message → detail.
    'runners.test': { ok: false, message: 'The server refused the key (401).' },
  }
  const fake = createFakeApi({ lang: 'en' })
  const api = createTauriApi(
    fake.api.agent,
    createAgentSettings({ refresh: async () => {}, transport: () => transport }),
    ipc as unknown as Invoke,
    { signIn: async () => () => {} },
  )
  render(<App api={api} lang="en" screen="settings" />)
  return { ipc, transport, stored }
}

async function openAccounts() {
  fireEvent.click(await screen.findByRole('button', { name: 'AI agents' }))
  await screen.findAllByText('Paid API')
}

async function openPrices() {
  const item = screen.getAllByText('Paid API')[0]!.closest('li') as HTMLElement
  fireEvent.click(within(item).getByRole('button', { name: 'More' }))
  fireEvent.click((await screen.findAllByRole('menuitem', { name: 'Prices' }))[0]!)
  return screen.findByRole('dialog')
}

function enterPrice(dialog: HTMLElement, model: string, input: string, output: string) {
  fireEvent.change(within(dialog).getByRole('textbox', { name: 'Model name' }), { target: { value: model } })
  fireEvent.change(within(dialog).getByRole('textbox', { name: 'Input price' }), { target: { value: input } })
  fireEvent.change(within(dialog).getByRole('textbox', { name: 'Output price' }), { target: { value: output } })
}

describe('model prices over the real adapters', () => {
  it('saving a price for one model keeps the prices already stored for the others', async () => {
    const { ipc, stored } = harness({ withPrices: true })
    await openAccounts()
    const dialog = await openPrices()
    // The stored price opens filled in.
    expect((within(dialog).getByRole('textbox', { name: 'Input price' }) as HTMLInputElement).value).toBe('1')
    enterPrice(dialog, 'm2', '3', '4')
    fireEvent.click(within(dialog).getByRole('button', { name: 'Save prices' }))
    await waitFor(() => expect(ipc.mock.calls.some(([c]) => c === 'accounts_set_prices')).toBe(true))
    const sent = ipc.mock.calls.find(([c]) => c === 'accounts_set_prices')![1] as { id: string; prices: Prices }
    expect(sent.id).toBe('rnr_a')
    expect(stored).toEqual({ m1: { inPerMTok: 1, outPerMTok: 2 }, m2: { inPerMTok: 3, outPerMTok: 4 } })
  })

  it('refuses to save a price when the app does not say which prices are stored', async () => {
    const { ipc, stored } = harness({ withPrices: false })
    await openAccounts()
    const dialog = await openPrices()
    enterPrice(dialog, 'm2', '3', '4')
    const save = within(dialog).getByRole('button', { name: 'Save prices' })
    fireEvent.click(save)
    await act(async () => new Promise((r) => setTimeout(r, 50)))
    expect(ipc.mock.calls.some(([c]) => c === 'accounts_set_prices')).toBe(false)
    expect(stored).toEqual({ m1: { inPerMTok: 1, outPerMTok: 2 } })
    expect(within(dialog).getByText(/cannot be saved here/)).not.toBeNull()
  })
})

describe('work folder defaults over the real adapters', () => {
  async function editFolder(option: string) {
    const { transport } = harness({ withPrices: true })
    await openAccounts()
    fireEvent.click(await screen.findByRole('button', { name: 'Edit' }))
    const dialog = await screen.findByRole('dialog')
    fireEvent.click(within(dialog).getByRole('combobox', { name: 'Default AI agent' }))
    fireEvent.click(await screen.findByRole('option', { name: option }))
    fireEvent.click(within(dialog).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(transport.sent.some(([t]) => t === 'workspace.set-defaults')).toBe(true))
    return transport.sent.find(([t]) => t === 'workspace.set-defaults')![1]
  }

  // Rust merge_field: absent keeps what is stored, '' clears.
  it('changing a folder to another account does not leave the old account’s model behind', async () => {
    expect(await editFolder('Other API')).toEqual(expect.objectContaining({ defaultRunnerId: 'rnr_b', defaultModel: '' }))
  })

  it('choosing "Default AI agent" for a folder clears its stored account and model', async () => {
    expect(await editFolder('Default AI agent')).toEqual(expect.objectContaining({ defaultRunnerId: '', defaultModel: '' }))
  })

  // On this computer the app sends the stored instructions with the list: shown, and clearable.
  it('shows the folder’s stored instructions and clears them when the box is emptied', async () => {
    const { transport } = harness({ withPrices: true, extraPrompt: '항상 테스트를 먼저 돌린다' })
    await openAccounts()
    fireEvent.click(await screen.findByRole('button', { name: 'Edit' }))
    const dialog = await screen.findByRole('dialog')
    const box = within(dialog).getByDisplayValue('항상 테스트를 먼저 돌린다')
    fireEvent.change(box, { target: { value: '' } })
    fireEvent.click(within(dialog).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(transport.sent.some(([t]) => t === 'workspace.set-defaults')).toBe(true))
    expect(transport.sent.find(([t]) => t === 'workspace.set-defaults')![1]).toEqual(expect.objectContaining({ extraPrompt: '' }))
  })

  it('does not wipe the folder’s instructions when the app did not send them', async () => {
    // What goes on the wire (an `undefined` field is not sent).
    expect(JSON.parse(JSON.stringify(await editFolder('Other API')))).not.toHaveProperty('extraPrompt')
  })
})

describe('account test over the real adapters', () => {
  // runners.list carries no test result: the window keeps the answer of the app's own check.
  it('shows the result of "Test" (here a failure)', async () => {
    const { ipc } = harness({ withPrices: true })
    await openAccounts()
    const item = screen.getAllByText('Paid API')[0]!.closest('li') as HTMLElement
    fireEvent.click(within(item).getByRole('button', { name: 'Test' }))
    await waitFor(() => expect(ipc.mock.calls.some(([c]) => c === 'accounts_test')).toBe(true))
    expect(await screen.findByText('The server refused the key (401).')).not.toBeNull()
  })
})
