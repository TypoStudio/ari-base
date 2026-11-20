import { afterEach, describe, expect, it, vi } from 'vitest'
import { waitFor } from '@testing-library/react'

const ipc = vi.hoisted(() => vi.fn(async (_command: string, _args?: unknown): Promise<unknown> => undefined))
vi.mock('@tauri-apps/api/core', () => ({ isTauri: () => true, invoke: ipc }))
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ listen: async () => () => {} }),
}))
const { mount } = await import('../../src/base/mount')

afterEach(() => {
  ipc.mockClear()
  document.body.innerHTML = ''
})
const agentCalls = () => ipc.mock.calls.map(([command]) => command).filter((c) => c.startsWith('agent_'))

describe('bundled entry', () => {
  it.each(['confirm', 'logs', 'standalone', 'guide'] as const)('%s never attaches to the agent', async (screen) => {
    document.body.innerHTML = '<div id="root"></div>'
    mount(screen)
    await waitFor(() => expect(ipc).toHaveBeenCalledWith('ui_booted'))
    expect(agentCalls()).toEqual([])
  })
  it('settings asks once over this window IPC for its account settings, holding no conversation', async () => {
    document.body.innerHTML = '<div id="root"></div>'
    mount('settings')
    await waitFor(() => expect(ipc).toHaveBeenCalledWith('ui_booted'))
    await waitFor(() => expect(agentCalls()).toContain('agent_window_status'))
    // One target only: the settings port's. The conversation agent of this window never asks.
    expect(agentCalls().filter((c) => c === 'agent_window_status')).toHaveLength(1)
    expect(agentCalls().every((c) => ['agent_window_status', 'agent_window_attach', 'agent_loopback_frame'].includes(c))).toBe(true)
  })
  // The memo window too (it watches the agent's work on the open note), and the chat window, which holds the small chat.
  it.each(['agent', 'notes', 'chat'] as const)('the %s window asks the app over this window IPC', async (screen) => {
    document.body.innerHTML = '<div id="root"></div>'
    mount(screen)
    await waitFor(() => expect(agentCalls()).toContain('agent_window_status'))
  })
})
