import ts from 'typescript'
import { existsSync, readFileSync, readdirSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it, vi } from 'vitest'
import { ARRIVES_LATER, createTauriApi, PLUGIN_COMMANDS, type Invoke } from '../../src/base/platform/tauri'
import { createFakeApi } from '../../src/base/platform/fake'
import { MODULES, pages } from '../../../scripts/modules.mjs'
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: vi.fn() }))
const root = resolve(import.meta.dirname, '../../..')
const source = readFileSync(resolve(root, 'app/src/base/platform/tauri.ts'), 'utf8')
const rust = readFileSync(resolve(root, 'app/src-tauri/src/base/command_names.rs'), 'utf8')
  .split('pub const ALL:')[1]!
  .split('];')[0]!
const current = new Set([...rust.matchAll(/"([a-z_]+)"/g)].map((m) => m[1]))
const permitted = new Set([...current, ...PLUGIN_COMMANDS])
const calls = [...source.matchAll(/ipc\('([^']+)'/g)].map((m) => m[1]!)
describe('IPC and bundle contract', () => {
  it('every real IPC call names a current command; provisional commands never reach IPC', () => {
    expect(calls.length).toBeGreaterThan(30)
    expect(calls.filter((name) => !permitted.has(name))).toEqual([])
    expect(permitted.has('accounts_typo')).toBe(false)
    // Literal-only calls: adding a computed command cannot evade the check.
    expect((source.match(/\bipc\(/g) ?? []).length).toBe(calls.length)
  })
  it('future commands explain their owner and the existing opener has a scoped capability', () => {
    for (const reason of Object.values(ARRIVES_LATER)) expect(reason).toMatch(/P[346]/)
    const cap = JSON.parse(readFileSync(resolve(root, 'app/src-tauri/capabilities/default.json'), 'utf8'))
    expect(cap.permissions).toContainEqual({
      identifier: 'opener:allow-open-url',
      allow: [{ url: 'https://*' }, { url: 'http://*' }],
    })
  })
  it('calls the expected argument shapes, without accepting a caller-supplied origin', async () => {
    const f = createFakeApi()
    const ipc = vi.fn<Invoke>().mockResolvedValue(undefined)
    const api = createTauriApi(f.api.agent, f.api, ipc as Invoke, {
      signIn: async () => () => {},
    })
    await api.confirmAnswer(31, false)
    await api.openServer('https://example.com', true)
    await api.standaloneStart()
    await expect(api.resetStorage()).rejects.toThrow('not available')
    expect(ipc.mock.calls).toEqual([
      ['confirm_answer', { id: 31, approved: false }],
      ['open_server_window', { url: 'https://example.com', tabbed: true }],
      ['standalone_start'],
    ])
    expect(api.origin).toBe('app://bundled')
  })
  it('sends HTTP links to the system opener and rejects other schemes', async () => {
    const f = createFakeApi()
    const ipc = vi.fn<Invoke>().mockResolvedValue(undefined)
    const api = createTauriApi(f.api.agent, f.api, ipc as Invoke)
    await expect(api.openLink('javascript:alert(1)')).rejects.toThrow('invalid_link')
    await expect(api.openLink('https://secret@example.com')).rejects.toThrow('invalid_link')
    expect(ipc).not.toHaveBeenCalled()
    await api.openLink('https://example.com')
    expect(ipc).toHaveBeenCalledWith('plugin:opener|open_url', { url: 'https://example.com/', with: null })
  })
  it('every production page, of every module, has self-only scripts and IPC-only connections', () => {
    const all = pages(Object.keys(MODULES) as (keyof typeof MODULES)[])
    expect(all.length).toBeGreaterThan(6)
    for (const page of all) {
      // Beside its owner: the base's in src/base/, an app feature's in its own folder — exactly one.
      const own = resolve(root, `app/src/base/${page}.html`)
      const files = existsSync(own)
        ? [own]
        : readdirSync(resolve(root, 'app/src'), { withFileTypes: true })
            .filter((d) => d.isDirectory() && d.name !== 'base')
            .map((d) => resolve(root, 'app/src', d.name, `${page}.html`))
            .filter((f) => existsSync(f))
      expect(files, page).toHaveLength(1)
      const html = readFileSync(files[0]!, 'utf8')
      expect(html).toContain("script-src 'self'")
      expect(html).toContain("img-src 'self' data:")
      expect(html).toContain('connect-src ipc: http://ipc.localhost;')
      expect(html).not.toContain('unsafe-eval')
      // Its one entry module mounts the page by its own name: one of the base's, or an app screen.
      const entry = [...html.matchAll(/<script type="module" src="\/(src\/[^"]+)"><\/script>/g)].map((m) => m[1]!)
      expect(entry, page).toHaveLength(1)
      expect(readFileSync(resolve(root, 'app', entry[0]!), 'utf8')).toContain(`mount('${page}'`)
    }
  })
  it('production screen sources never consume URL, message or window.name input', () => {
    const files = [
      'base/App.tsx',
      'base/mount.tsx',
      ...readdirSync(resolve(root, 'app/src/base/screens'), { recursive: true, encoding: 'utf8' })
        .filter((f) => /\.tsx?$/.test(f))
        .map((f) => `base/screens/${f}`),
    ]
    for (const f of files) {
      const code = readFileSync(resolve(root, 'app/src', f), 'utf8').replace(/\/\/[^\n]*/g, '')
      expect(code).not.toMatch(/location\.(search|hash)|window\.name|URLSearchParams|addEventListener\(['"]message/)
      expect(code).not.toContain('dangerouslySetInnerHTML')
      expect(code).not.toMatch(/from ['"].*fake/)
    }
  })
})

// Audit syntax, not just a permissive regex: no computed command may disappear from the inventory.
function literalCalls(code: string, filename: string) {
  const file = ts.createSourceFile(filename, code, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX)
  const calls: string[] = []
  const visit = (node: ts.Node) => {
    if (ts.isCallExpression(node)) {
      const callee = node.expression
      const name = ts.isIdentifier(callee) ? callee.text : ts.isPropertyAccessExpression(callee) ? callee.name.text : ''
      if (name === 'ipc' || name === 'invoke') {
        const command = node.arguments[0]
        expect(command && ts.isStringLiteral(command), `${filename}: computed ${name} command`).toBe(true)
        if (command && ts.isStringLiteral(command)) calls.push(command.text)
      }
    }
    ts.forEachChild(node, visit)
  }
  visit(file)
  return calls
}
const groupsText = readFileSync(resolve(root, 'app/src-tauri/src/base/command_names.rs'), 'utf8')
function group(name: string) {
  return [...groupsText.split(`pub const ${name}:`)[1]!.split('];')[0]!.matchAll(/"([a-z_]+)"/g)].map(m => m[1]!).sort()
}
it('audits every native invoke in the base’s production sources and the shared window transport', () => {
  const dir = resolve(root, 'app/src/base')
  const files = readdirSync(dir, { recursive: true, encoding: 'utf8' }).filter(f => /\.tsx?$/.test(f) && !f.endsWith('fake.ts'))
  const seen = files.flatMap(file => literalCalls(readFileSync(resolve(dir, file), 'utf8'), file))
  expect(seen.sort()).toEqual([...calls].sort())
  const shared = literalCalls(readFileSync(resolve(root, 'packages/agent-client/src/relay/appWindow.ts'), 'utf8'), 'appWindow.ts')
  // The window's agent connection, and a T3 server window's two ways to connect its account — a
  // server window's commands (`CONNECTED_SERVER`), registered only with the `servers` module.
  const t3 = ['agent_window_enroll', 'agent_window_retry']
  expect(shared.sort()).toEqual([...group('AGENT_LOCAL'), ...t3].sort())
  for (const command of t3) {
    expect(group('CONNECTED_SERVER')).toContain(command)
    expect(group('SERVERS_COMMANDS')).toContain(command)
  }
  expect(seen.filter(c => !permitted.has(c))).toEqual([])
  expect(() => literalCalls('ipc(command)', 'bad.ts')).toThrow()
})
it('audits every native invoke of the app’s own screens: each is a command the app registers', () => {
  // The app screens' sources: everything under app/src but the base's (and the fakes, for tests).
  const dir = resolve(root, 'app/src')
  const files = readdirSync(dir, { recursive: true, encoding: 'utf8' }).filter(
    (f) => /\.tsx?$/.test(f) && !f.startsWith('base/') && !f.endsWith('fake.ts'),
  )
  // Their commands: each feature's command lists, a `command_names.rs` beside the base's in the Rust source.
  const rust = resolve(root, 'app/src-tauri/src')
  const lists = readdirSync(rust, { withFileTypes: true })
    .filter((d) => d.isDirectory() && d.name !== 'base')
    .map((d) => resolve(rust, d.name, 'command_names.rs'))
    .filter((f) => existsSync(f))
  const registered = new Set([
    ...permitted,
    ...lists.flatMap((f) =>
      [...readFileSync(f, 'utf8').matchAll(/pub const \w+: &\[&str\] = &\[([^\]]*)\]/g)].flatMap((m) =>
        [...m[1]!.matchAll(/"([a-z_]+)"/g)].map((c) => c[1]!),
      ),
    ),
  ])
  const seen = files.flatMap((file) => literalCalls(readFileSync(resolve(dir, file), 'utf8'), file))
  expect(seen.filter((c) => !registered.has(c))).toEqual([])
})
it('keeps storage reset explicitly unavailable without IPC', async () => {
  expect(Object.keys(ARRIVES_LATER)).toEqual(['settings_reset_storage'])
  const f = createFakeApi()
  const ipc = vi.fn<Invoke>()
  const api = createTauriApi(f.api.agent, f.api, ipc as Invoke)
  await expect(api.resetStorage()).rejects.toThrow('not available')
  expect(ipc).not.toHaveBeenCalled()
  expect(api.storageResetAvailable).toBe(false)
  for (const command of Object.keys(ARRIVES_LATER)) {
    expect(calls).not.toContain(command)
    expect(source).toContain(`unavailableCommand('${command}')`)
  }
})
it('binds all eight native account commands with masked row mapping and exact arguments', async () => {
  const f = createFakeApi()
  const row = {
    runnerId: 'rnr_local', type: 'ollama', name: 'Local', kind: 'http', models: ['m'],
    hasApiKey: false, envCount: 0, billing: 'local', managed: false, tools: 'per-model', ask: true,
    endpoint: 'not-in-the-projection', credential: 'not-for-the-view',
  }
  const ipc = vi.fn<Invoke>().mockResolvedValue(row)
  const api = createTauriApi(f.api.agent, f.api, ipc as Invoke)
  const input = { provider: 'ollama' as const, name: 'Local', endpoint: 'http://localhost:11434/v1' }
  const account = await api.addAccount(input)
  expect(account).toMatchObject({ id: 'rnr_local', provider: 'ollama', label: 'Local', kind: 'http', models: ['m'], billing: 'local', tools: 'per-model', ask: true })
  expect(account).not.toHaveProperty('credential')
  expect(account).not.toHaveProperty('endpoint')
  expect(await api.accountStatus('rnr_local')).toEqual(account)
  ipc.mockResolvedValue(true)
  expect(await api.signIn('rnr_local')).toBeUndefined()
  expect(await api.cancelSignIn('rnr_local')).toBeUndefined()
  await api.removeAccount('rnr_local')
  await api.setAccountTools('rnr_local', 'on')
  const prices = { m: { inPerMTok: 1, outPerMTok: 2 } }
  await api.setAccountPrices('rnr_local', prices)
  ipc.mockResolvedValue(['sonnet', 'opus'])
  expect(await api.accountModels('rnr_local')).toEqual(['sonnet', 'opus'])
  expect(await api.setAccountModels('rnr_local', ['opus'])).toBeUndefined()
  expect(await api.setAccountDefaults('rnr_local', { effort: 'high', mode: '' })).toBeUndefined()
  ipc.mockResolvedValue([{ name: 'X_API_KEY', value: 'v' }])
  expect(await api.accountEnv('rnr_local')).toEqual([{ name: 'X_API_KEY', value: 'v' }])
  const env = [{ name: 'X_API_KEY' }, { name: 'Y_API_KEY', value: 'v' }]
  expect(await api.setAccountEnv('rnr_local', env)).toBeUndefined()
  const usage = [{ accountId: 'rnr_local', model: 'm', day: '2026-11-18', records: 1, input: 10, output: 2, cacheRead: 0, cacheWrite: 0 }]
  ipc.mockResolvedValue(usage)
  expect(await api.accountUsage({ from: 0, to: 1 })).toEqual(usage)
  expect(ipc.mock.calls).toEqual([
    ['accounts_add', { input }], ['accounts_status', { id: 'rnr_local' }],
    ['accounts_sign_in', { id: 'rnr_local' }], ['accounts_cancel_sign_in', { id: 'rnr_local' }],
    ['accounts_remove', { id: 'rnr_local' }], ['accounts_set_tools', { id: 'rnr_local', tools: 'on' }],
    ['accounts_set_prices', { id: 'rnr_local', prices }],
    ['accounts_models', { id: 'rnr_local' }], ['accounts_set_models', { id: 'rnr_local', models: ['opus'] }],
    ['accounts_set_defaults', { id: 'rnr_local', effort: 'high', mode: '' }],
    ['accounts_env', { id: 'rnr_local' }], ['accounts_set_env', { id: 'rnr_local', env }],
    ['accounts_usage', { range: { from: 0, to: 1 } }],
  ])
})
it('subscribes to sign-in progress on the current window and returns its cleanup', async () => {
  const windowApi = await import('@tauri-apps/api/window')
  const off = vi.fn()
  const listen = vi.fn().mockResolvedValue(off)
  const getWindow = vi.mocked(windowApi.getCurrentWindow).mockReturnValue({ listen } as unknown as ReturnType<typeof windowApi.getCurrentWindow>)
  const f = createFakeApi()
  const handler = vi.fn()
  const api = createTauriApi(f.api.agent, f.api, vi.fn<Invoke>() as Invoke)
  const dispose = await api.onSignIn(handler)
  expect(getWindow).toHaveBeenCalledOnce()
  expect(listen).toHaveBeenCalledWith('accounts-sign-in', expect.any(Function))
  const payload = { accountId: 'rnr_a', state: 'running', text: '<plain text>' }
  listen.mock.calls[0]![1]({ payload })
  expect(handler).toHaveBeenCalledWith(payload)
  dispose()
  expect(off).toHaveBeenCalledOnce()
  getWindow.mockReset()
})
it('cross-checks each screen API reference against its native window command groups', () => {
  // Plugin commands a screen may call beyond its groups. The Standalone page opens the link a failed
  // start names: `bundled-opener` (the servers module's, which standalone needs) grants the opener to
  // the local pages of the windows that page is shown in.
  // The settings window's capability (default.json) also opens http(s) links: the About block's GitHub button.
  const PLUGINS: Record<string, string[]> = { Standalone: ['plugin:opener|open_url'], Settings: ['plugin:opener|open_url'] }
  const opener = JSON.parse(readFileSync(resolve(root, 'app/src-tauri/modules/servers/capabilities/bundled-opener.json'), 'utf8'))
  expect(opener.windows).toEqual(['main', 'server-*'])
  expect(opener.permissions.map((p: { identifier: string }) => p.identifier)).toEqual(['opener:allow-open-url'])
  const file = ts.createSourceFile('tauri.ts', source, ts.ScriptTarget.Latest, true)
  const methods = new Map<string, string[]>()
  const visit = (node: ts.Node) => {
    if (ts.isPropertyAssignment(node) && ts.isIdentifier(node.name)) {
      methods.set(node.name.text, literalCalls(node.initializer.getText(file), node.name.text))
    }
    ts.forEachChild(node, visit)
  }
  visit(file)
  for (const [screen, groups] of Object.entries({
    Home: ['PICKER', 'STANDALONE_ENTRY'], Agent: ['AGENT_LOCAL', 'APP_NAV', 'SUBJECT_CHAT'], Settings: ['APP_WINDOWS', 'APP_NAV'],
    Logs: ['LOGS'], Confirm: ['CONFIRM'], Standalone: ['STANDALONE_PAGE'],
    Chat: ['AGENT_LOCAL', 'CHAT_WINDOW', 'SUBJECT_CHAT'], RunnerGuide: ['APP_NAV'], Guide: ['RUNNER_GUIDE', 'APP_NAV', 'LOCALMODEL_GUIDE'],
  })) {
    const file = resolve(root, 'app/src/base/screens', screen)
    const code = readFileSync(existsSync(`${file}.tsx`) ? `${file}.tsx` : `${file}.ts`, 'utf8')
    const allowed = new Set([...groups.flatMap(group), ...(PLUGINS[screen] ?? [])])
    for (const match of code.matchAll(/\bapi\.([A-Za-z]+)/g)) {
      for (const command of methods.get(match[1]!) ?? []) expect(allowed.has(command), `${screen}: ${command}`).toBe(true)
    }
  }
})

it('keeps every pending protocol callback unavailable without a fabricated IPC call', async () => {
  const { pendingAgentSettings } = await import('../../src/base/platform/tauri')
  expect(Object.keys(pendingAgentSettings).sort()).toEqual([
    'adoptRunner', 'clearDefaultFolder', 'detectRunners', 'getAgentSettings', 'pickDefaultFolder',
    'registerFolder', 'removeFolder', 'setDefaultAccount', 'setRole', 'setSession', 'testAccount', 'updateFolder',
  ])
  for (const callback of Object.values(pendingAgentSettings))
    await expect((callback as () => Promise<unknown>)()).rejects.toThrow('not available')
})
