import { describe, expect, it, vi } from 'vitest'
import { LocalRelayTransport } from '@ari/agent-client'
import { createAgentSettings } from '../../src/base/platform/agentSettings'
import { createTauriApi, type Invoke } from '../../src/base/platform/tauri'
import { createFakeApi } from '../../src/base/platform/fake'
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: vi.fn() }))

// The real transport with its sealed send replaced: what reaches `control` is the protocol command.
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
const masked = {
  runnerId: 'rnr_cli', kind: 'cli', type: 'claude', name: 'Work', models: ['m1'], protocol: 'stream-json',
  hasApiKey: true, envCount: 2, env: { SECRET: 'value' }, billing: 'subscription', managed: true,
  tools: 'always', ask: true, oneshot: 'restricted', signedIn: true, limited: false,
}
const session = {
  session: { idleTimeoutMin: 30, connectMcp: true, defaultRunnerId: 'rnr_cli', roles: { chat: { runnerId: 'rnr_cli', model: 'm1' } } },
  hasDefaultCwd: true,
  defaultCwd: '/work/projects/alpha',
  mcp: { configured: true },
}
const workspace = { workspaceId: 'wks_a', key: 'alpha', hasRoot: true, root: '/work/projects/alpha', defaultRunnerId: 'rnr_cli' }
function setup() {
  const transport = new Recording()
  transport.answers = {
    'runners.list': { runners: [masked] },
    'settings.get': session,
    'settings.put': session,
    'settings.pick-default-cwd': session,
    'workspace.list': { workspaces: [workspace] },
    'workspace.register-root': workspace,
    'workspace.set-defaults': workspace,
    'runners.probe': {
      candidates: [
        { kind: 'cli', type: 'claude', name: 'Claude Code', version: '2.0.0\nextra' },
        { kind: 'http', type: 'ollama', name: 'Ollama', baseUrl: 'http://localhost:11434/v1', models: ['llama'] },
        { kind: 'http', type: 'openai-compat', name: 'Local API proxy', baseUrl: 'http://127.0.0.1:8317/v1', models: [], needsKey: true },
      ],
    },
    'runners.add': { ...masked, runnerId: 'rnr_new', kind: 'http', type: 'ollama' },
    'runners.test': { ok: true, message: 'The runner answered.' },
  }
  const refresh = vi.fn(async () => {})
  const ipc = vi.fn<Invoke>()
  const api = createTauriApi(createFakeApi().api.agent, createAgentSettings({ refresh, transport: () => transport }), ipc as Invoke)
  return { api, transport, ipc, refresh }
}

describe('account and folder settings over the sealed protocol target', () => {
  it('reads runners, settings and workspaces into the settings view, masking paths and env', async () => {
    const { api, transport, ipc } = setup()
    const view = await api.getAgentSettings()
    expect(transport.sent.map(([type]) => type)).toEqual(['runners.list', 'settings.get', 'workspace.list'])
    expect(view).toEqual({
      accounts: [{
        id: 'rnr_cli', provider: 'claude', kind: 'cli', label: 'Work', models: ['m1'], hasCredential: true,
        envCount: 2, protocol: 'stream-json', billing: 'subscription', managed: true, signedIn: true,
        limited: false, tools: 'always', oneshot: 'restricted', ask: true,
      }],
      detected: [],
      defaultAccountId: 'rnr_cli',
      roles: { chat: { accountId: 'rnr_cli', model: 'm1' } },
      session: { idleTimeoutMin: 30, connectMcp: true, mcpConfigured: true, defaultFolderLabel: 'alpha' },
      folders: [{ id: 'wks_a', key: 'alpha', hasRoot: true, label: 'alpha', defaultAccountId: 'rnr_cli' }],
    })
    expect(JSON.stringify(view)).not.toMatch(/\/work\/|SECRET|value/)
    expect(ipc).not.toHaveBeenCalled()
  })

  it('carries no roles until one is chosen', async () => {
    const { api, transport } = setup()
    transport.answers['settings.get'] = { session: { idleTimeoutMin: 0, connectMcp: false }, mcp: { configured: false } }
    const view = await api.getAgentSettings()
    expect(view.roles).toEqual({})
    expect(view.session).toEqual({ idleTimeoutMin: 0, connectMcp: false, mcpConfigured: false })
  })

  it('probes, marks what is registered, and adopts an unmanaged detected runner with runners.add', async () => {
    const { api, transport } = setup()
    const detected = await api.detectRunners()
    expect(detected).toEqual([
      { key: 'cli:claude', kind: 'cli', provider: 'claude', name: 'Claude Code', version: '2.0.0', registered: true },
      { key: 'http:ollama:http://localhost:11434/v1', kind: 'http', provider: 'ollama', name: 'Ollama', baseUrl: 'http://localhost:11434/v1', models: ['llama'], registered: false },
      { key: 'http:openai-compat:http://127.0.0.1:8317/v1', kind: 'http', provider: 'openai-compat', name: 'Local API proxy', baseUrl: 'http://127.0.0.1:8317/v1', models: [], needsKey: true, registered: false },
    ])
    expect((await api.getAgentSettings()).detected).toEqual(detected)
    transport.sent = []
    await api.adoptRunner('http:ollama:http://localhost:11434/v1')
    expect(transport.sent).toEqual([
      ['runners.add', { runner: { type: 'ollama', name: 'Ollama', models: ['llama'], baseUrl: 'http://localhost:11434/v1' } }],
    ])
    await api.adoptRunner('cli:claude', 'Work Claude')
    expect(transport.sent.at(-1)).toEqual(['runners.add', { runner: expect.objectContaining({ type: 'claude', name: 'Work Claude' }) }])
    await expect(api.adoptRunner('cli:unknown')).rejects.toThrow('runner_not_found')
    expect(transport.sent).toHaveLength(2)
  })

  it('tests an account with the app’s own check and shows what its program said', async () => {
    const { api, transport, ipc } = setup()
    ipc.mockResolvedValueOnce({ ok: true, detail: '2.0.0 (Claude Code)' })
    expect(await api.testAccount('rnr_cli')).toEqual({ state: 'done', ok: true, detail: '2.0.0 (Claude Code)' })
    expect(ipc.mock.calls).toEqual([['accounts_test', { id: 'rnr_cli' }]])
    // Not `runners.test`: that answers a page a fixed sentence, and this window is on this computer.
    expect(transport.sent).toEqual([])
  })

  it('returns the added account without waiting for model discovery', async () => {
    const { api, ipc } = setup()
    ipc.mockImplementation(async (cmd) => {
      if (cmd === 'accounts_status') return { ...masked, models: [] }
      if (cmd === 'accounts_models') return new Promise<string[]>(() => {})
      return undefined
    })
    await api.detectRunners()
    await expect(api.adoptRunner('cli:claude', 'Work')).resolves.toBe('rnr_new')
  })

  it('writes roles and session defaults with settings.put, keeping what it does not change', async () => {
    const { api, transport } = setup()
    await api.setRole('work', { accountId: 'rnr_cli' })
    await api.setRole('chat', {})
    await api.setSession({ idleTimeoutMin: 5 })
    const puts = transport.sent.filter(([type]) => type === 'settings.put').map(([, fields]) => fields)
    expect(transport.sent.map(([type]) => type)).toEqual(['settings.get', 'settings.put', 'settings.get', 'settings.put', 'settings.get', 'settings.put'])
    expect(puts).toEqual([
      { session: { idleTimeoutMin: 30, connectMcp: true, defaultRunnerId: 'rnr_cli', roles: { chat: { runnerId: 'rnr_cli', model: 'm1' }, work: { runnerId: 'rnr_cli' } } } },
      { session: { idleTimeoutMin: 30, connectMcp: true, defaultRunnerId: 'rnr_cli', roles: {} } },
      // Absent roles keep what is stored.
      { session: { idleTimeoutMin: 5, connectMcp: true, defaultRunnerId: 'rnr_cli' } },
    ])
    expect(JSON.stringify(puts[2])).not.toContain('roles')
  })

  it('sets the default agent and clears older role choices', async () => {
    const { api, transport } = setup()
    await api.setDefaultAccount('rnr_cli')
    expect(transport.sent.at(-1)).toEqual(['settings.put', { session: { idleTimeoutMin: 30, connectMcp: true, defaultRunnerId: 'rnr_cli', roles: {} } }])
  })

  it('picks and clears the default folder with settings.pick-default-cwd, never sending a path', async () => {
    const { api, transport } = setup()
    await api.pickDefaultFolder()
    await api.clearDefaultFolder()
    expect(transport.sent).toEqual([
      ['settings.pick-default-cwd', {}],
      ['settings.pick-default-cwd', { clear: true }],
    ])
  })

  it('registers, updates and removes work folders by key and workspace id', async () => {
    const { api, transport } = setup()
    expect(await api.registerFolder('alpha')).toEqual({ id: 'wks_a', key: 'alpha', hasRoot: true, label: 'alpha', defaultAccountId: 'rnr_cli' })
    await api.updateFolder('wks_a', { defaultAccountId: 'rnr_cli', extraPrompt: '' })
    await api.removeFolder('wks_a')
    expect(transport.sent).toEqual([
      ['workspace.register-root', { key: 'alpha' }],
      ['workspace.set-defaults', { workspaceId: 'wks_a', defaultRunnerId: 'rnr_cli', extraPrompt: '' }],
      ['workspace.remove', { workspaceId: 'wks_a' }],
    ])
  })

  it('attaches once when there is no transport yet and refuses without one', async () => {
    const refresh = vi.fn(async () => {})
    const port = createAgentSettings({ refresh, transport: () => null })
    for (const call of [
      () => port.getAgentSettings(), () => port.detectRunners(), () => port.testAccount('rnr_cli'),
      () => port.setRole('chat', {}), () => port.setSession({ connectMcp: false }), () => port.pickDefaultFolder(),
      () => port.clearDefaultFolder(), () => port.registerFolder('alpha'), () => port.updateFolder('wks_a', {}),
      () => port.removeFolder('wks_a'),
    ])
      await expect(call()).rejects.toThrow('agent_not_connected')
    expect(refresh).toHaveBeenCalledTimes(10)
  })
})
