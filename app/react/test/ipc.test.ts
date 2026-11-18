import { readFileSync, readdirSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it, vi } from 'vitest'
import { ARRIVES_LATER, createTauriApi, PLUGIN_COMMANDS, type Invoke } from '../src/platform/tauri'
import { createFakeApi } from '../src/platform/fake'
const root = resolve(import.meta.dirname, '../../..')
const source = readFileSync(resolve(root, 'app/react/src/platform/tauri.ts'), 'utf8')
const rust = readFileSync(resolve(root, 'app/src-tauri/src/command_names.rs'), 'utf8')
  .split('pub const ALL:')[1]!
  .split('];')[0]!
const current = new Set([...rust.matchAll(/"([a-z_]+)"/g)].map((m) => m[1]))
const permitted = new Set([...current, ...Object.keys(ARRIVES_LATER), ...PLUGIN_COMMANDS])
const calls = [...source.matchAll(/ipc\('([^']+)'/g)].map((m) => m[1]!)
describe('IPC and bundle contract', () => {
  it('every real IPC call names a current command or an explicit future contract', () => {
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
      close: async () => () => {},
    })
    await api.confirmAnswer(31, false)
    await api.openServer('https://example.com', true)
    await api.addAccount({ provider: 'ollama', name: 'Local', endpoint: 'http://localhost:11434/v1' })
    await api.standaloneStart()
    await api.resetStorage()
    expect(ipc.mock.calls).toEqual([
      ['confirm_answer', { id: 31, approved: false }],
      ['open_server_window', { url: 'https://example.com', tabbed: true }],
      ['accounts_add', { input: { provider: 'ollama', name: 'Local', endpoint: 'http://localhost:11434/v1' } }],
      ['standalone_start'],
      ['settings_reset_storage'],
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
      const html = readFileSync(resolve(root, `app/react/${page}.html`), 'utf8')
      expect(html).toContain("script-src 'self'")
      expect(html).toContain("img-src 'self' data:")
      expect(html).toContain('connect-src ipc: http://ipc.localhost;')
      expect(html).not.toContain('unsafe-eval')
      expect(readFileSync(resolve(root, `app/react/src/${page}.tsx`), 'utf8')).toContain(`mount('${page}')`)
    }
  })
  it('production screen sources never consume URL, message or window.name input', () => {
    const files = [
      'App.tsx',
      'mount.tsx',
      ...readdirSync(resolve(root, 'app/react/src/screens')).map((f) => `screens/${f}`),
    ]
    for (const f of files) {
      const code = readFileSync(resolve(root, 'app/react/src', f), 'utf8').replace(/\/\/[^\n]*/g, '')
      expect(code).not.toMatch(/location\.(search|hash)|window\.name|URLSearchParams|addEventListener\(['"]message/)
      expect(code).not.toContain('dangerouslySetInnerHTML')
      expect(code).not.toMatch(/from ['"].*fake/)
    }
  })
})
