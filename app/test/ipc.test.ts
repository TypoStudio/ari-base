import ts from 'typescript'
import { readFileSync, readdirSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it, vi } from 'vitest'
import { ARRIVES_LATER, createTauriApi, PLUGIN_COMMANDS, type Invoke } from '../src/platform/tauri'
import { createFakeApi } from '../src/platform/fake'
const root = resolve(import.meta.dirname, '../..')
const source = readFileSync(resolve(root, 'app/src/platform/tauri.ts'), 'utf8')
const rust = readFileSync(resolve(root, 'app/src-tauri/src/command_names.rs'), 'utf8')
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
    await expect(api.addAccount({ provider: 'ollama', name: 'Local', endpoint: 'http://localhost:11434/v1' })).rejects.toThrow('not available')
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
  it('all six production pages have self-only scripts and IPC-only connections', () => {
    for (const page of ['home', 'agent', 'settings', 'logs', 'standalone', 'confirm']) {
      const html = readFileSync(resolve(root, `app/${page}.html`), 'utf8')
      expect(html).toContain("script-src 'self'")
      expect(html).toContain("img-src 'self' data:")
      expect(html).toContain('connect-src ipc: http://ipc.localhost;')
      expect(html).not.toContain('unsafe-eval')
      expect(readFileSync(resolve(root, `app/src/${page}.tsx`), 'utf8')).toContain(`mount('${page}')`)
    }
  })
  it('production screen sources never consume URL, message or window.name input', () => {
    const files = [
      'App.tsx',
      'mount.tsx',
      ...readdirSync(resolve(root, 'app/src/screens')).map((f) => `screens/${f}`),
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
const groupsText = readFileSync(resolve(root, 'app/src-tauri/src/command_names.rs'), 'utf8')
function group(name: string) {
  return [...groupsText.split(`pub const ${name}:`)[1]!.split('];')[0]!.matchAll(/"([a-z_]+)"/g)].map(m => m[1]!).sort()
}
it('audits every native invoke in production sources and the shared window transport', () => {
  const dir = resolve(root, 'app/src')
  const files = readdirSync(dir, { recursive: true, encoding: 'utf8' }).filter(f => /\.tsx?$/.test(f) && !f.endsWith('fake.ts'))
  const seen = files.flatMap(file => literalCalls(readFileSync(resolve(dir, file), 'utf8'), file))
  expect(seen.sort()).toEqual([...calls].sort())
  const shared = literalCalls(readFileSync(resolve(root, 'packages/agent-client/src/relay/appWindow.ts'), 'utf8'), 'appWindow.ts')
  expect(shared.sort()).toEqual(group('AGENT_LOCAL'))
  expect(seen.filter(c => !permitted.has(c))).toEqual([])
  expect(() => literalCalls('ipc(command)', 'bad.ts')).toThrow()
})
it('lists every provisional command explicitly and refuses every call before IPC', async () => {
  expect(Object.keys(ARRIVES_LATER).sort()).toEqual([
    'accounts_add', 'accounts_cancel_sign_in', 'accounts_remove', 'accounts_set_prices', 'accounts_set_tools',
    'accounts_sign_in', 'accounts_status', 'accounts_usage', 'settings_reset_storage',
  ])
  const f = createFakeApi()
  const ipc = vi.fn<Invoke>()
  const api = createTauriApi(f.api.agent, f.api, ipc as Invoke)
  const pending = [
    () => api.addAccount({ provider: 'ollama', name: 'Local' }), () => api.signIn('a'), () => api.cancelSignIn('a'),
    () => api.accountStatus('a'), () => api.removeAccount('a'), () => api.setAccountTools('a', 'on'),
    () => api.setAccountPrices('a', {}), () => api.accountUsage({ from: 0, to: 1 }), () => api.resetStorage(),
    () => api.onSignIn(() => {}),
  ]
  for (const call of pending) await expect(call()).rejects.toThrow('not available')
  expect(ipc).not.toHaveBeenCalled()
  for (const command of Object.keys(ARRIVES_LATER)) {
    expect(calls).not.toContain(command)
    expect(source).toContain(`unavailableCommand('${command}')`)
  }
})
it('cross-checks each screen API reference against its native window command groups', () => {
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
    Home: ['PICKER'], Agent: ['AGENT_LOCAL'], Settings: ['APP_WINDOWS'],
    Logs: ['LOGS'], Confirm: ['CONFIRM'], Standalone: ['STANDALONE_PAGE'],
  })) {
    const code = readFileSync(resolve(root, `app/src/screens/${screen}.tsx`), 'utf8')
    const allowed = new Set(groups.flatMap(group))
    for (const match of code.matchAll(/\bapi\.([A-Za-z]+)/g)) {
      for (const command of methods.get(match[1]!) ?? []) expect(allowed.has(command), `${screen}: ${command}`).toBe(true)
    }
  }
})

it('keeps every pending protocol callback unavailable without a fabricated IPC call', async () => {
  const { pendingAgentSettings } = await import('../src/platform/tauri')
  expect(Object.keys(pendingAgentSettings).sort()).toEqual([
    'adoptRunner', 'clearDefaultFolder', 'detectRunners', 'getAgentSettings', 'pickDefaultFolder',
    'registerFolder', 'removeFolder', 'setRole', 'setSession', 'testAccount', 'updateFolder',
  ])
  for (const callback of Object.values(pendingAgentSettings))
    await expect((callback as () => Promise<unknown>)()).rejects.toThrow('not available')
})
