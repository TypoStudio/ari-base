// The notes window's entry: the sample's screen, mounted through the base, watches the agent's work
// over this window's IPC.
import { afterEach, expect, it, vi } from 'vitest'
import { waitFor } from '@testing-library/react'

const ipc = vi.hoisted(() => vi.fn(async (_command: string, _args?: unknown): Promise<unknown> => undefined))
vi.mock('@tauri-apps/api/core', () => ({ isTauri: () => true, invoke: ipc }))
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ listen: async () => () => {} }),
}))

afterEach(() => {
  ipc.mockClear()
  document.body.innerHTML = ''
})

it('the notes window asks the app over this window IPC, and lists its notes', async () => {
  document.body.innerHTML = '<div id="root"></div>'
  await import('../../src/notes/main')
  await waitFor(() => expect(ipc.mock.calls.map(([c]) => c)).toContain('agent_window_status'))
  await waitFor(() => expect(ipc).toHaveBeenCalledWith('notes_list', { query: null }))
})
