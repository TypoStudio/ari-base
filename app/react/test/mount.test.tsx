import { afterEach, describe, expect, it, vi } from 'vitest'
import { waitFor } from '@testing-library/react'

const ipc = vi.hoisted(() => vi.fn(async (_command: string, _args?: unknown): Promise<unknown> => undefined))
vi.mock('@tauri-apps/api/core', () => ({ isTauri: () => true, invoke: ipc }))
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ listen: async () => () => {}, onCloseRequested: async () => () => {} }),
}))
const { mount } = await import('../src/mount')

afterEach(() => {
  ipc.mockClear()
  document.body.innerHTML = ''
})
const agentCalls = () => ipc.mock.calls.map(([command]) => command).filter((c) => c.startsWith('agent_'))

describe('bundled entry', () => {
  it.each(['confirm', 'logs', 'settings', 'standalone'] as const)('%s never attaches to the agent', async (screen) => {
    document.body.innerHTML = '<div id="root"></div>'
    mount(screen)
    await waitFor(() => expect(ipc).toHaveBeenCalledWith('ui_booted'))
    expect(agentCalls()).toEqual([])
  })
  it('the agent tab asks the app over this window IPC', async () => {
    document.body.innerHTML = '<div id="root"></div>'
    mount('agent')
    await waitFor(() => expect(agentCalls()).toContain('agent_window_status'))
  })
})
