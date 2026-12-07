import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { App } from '../../src/base/App'
import { createFakeApi } from '../../src/base/platform/fake'
import { createTauriApi, type Invoke } from '../../src/base/platform/tauri'

vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: vi.fn() }))

const product = __BRAND__.productName
const open = async (lang: 'en' | 'ko' = 'en') => {
  const f = createFakeApi({ lang, state: 'ready', stepMs: 0 })
  render(<App api={f.api} lang={lang} screen="settings" />)
  fireEvent.click(await screen.findByRole('button', { name: lang === 'en' ? 'AI agents' : 'AI 에이전트' }))
  return f
}
const card = async () => within((await screen.findByText('Agents on this computer')).closest('.stack') as HTMLElement)
const toggle = async () => (await card()).getByRole('switch', { name: `Let agents on this computer use ${product}'s features` })

describe('agents on this computer settings card', () => {
  it('is off by default, says what it does, and lists only what is still added', async () => {
    await open()
    const c = await card()
    expect(c.getByText(/asked on this computer when an agent first uses them, and every time it wants to change something/)).toBeTruthy()
    expect(((await toggle()) as HTMLInputElement).checked).toBe(false)
    // Off: Codex (still pointing at an older copy) is listed so it can be removed; nothing can be added.
    expect(c.getByRole('group', { name: 'Codex' })).toBeTruthy()
    expect(c.queryByRole('group', { name: 'Claude Code' })).toBeNull()
    expect(c.queryByRole('button', { name: 'Add' })).toBeNull()
    expect(c.queryByRole('button', { name: 'Update' })).toBeNull()
  })
  it('when on, offers each installed agent and hides the ones not here', async () => {
    const f = await open()
    fireEvent.click(await toggle())
    const c = await card()
    const claude = within(await c.findByRole('group', { name: 'Claude Code' }))
    expect(f.calls).toContainEqual({ name: 'externalAgentsSetEnabled', args: true })
    expect(claude.getByText('Not added yet')).toBeTruthy()
    const codex = within(c.getByRole('group', { name: 'Codex' }))
    expect(codex.getByText('Needs an update')).toBeTruthy()
    expect(codex.getByRole('button', { name: 'Update' })).toBeTruthy()
    expect(codex.getByRole('button', { name: 'Remove' })).toBeTruthy()
    expect(c.queryByRole('group', { name: 'Gemini CLI' })).toBeNull()
    expect(c.queryByRole('group', { name: 'Claude Desktop' })).toBeNull()

    fireEvent.click(claude.getByRole('button', { name: 'Add' }))
    await waitFor(() => expect(claude.getByText('Added')).toBeTruthy())
    expect(f.calls).toContainEqual({ name: 'externalAgentsRegister', args: 'claude-code' })
    fireEvent.click(claude.getByRole('button', { name: 'Remove' }))
    await waitFor(() => expect(claude.getByText('Not added yet')).toBeTruthy())
    expect(f.calls).toContainEqual({ name: 'externalAgentsUnregister', args: 'claude-code' })
  })
  it('says so when no agent is here', async () => {
    const f = createFakeApi({ lang: 'en', state: 'ready', stepMs: 0 })
    f.setExternalAgents({
      enabled: true,
      agents: [{ agent: 'gemini', name: 'Gemini CLI', status: 'not_installed' }],
    })
    render(<App api={f.api} lang="en" screen="settings" />)
    fireEvent.click(await screen.findByRole('button', { name: 'AI agents' }))
    await screen.findByText('No agents were found on this computer.')
  })
  it('words a refusal for a person, not with its code', async () => {
    const f = createFakeApi({ lang: 'en', state: 'ready', stepMs: 0 })
    f.setExternalAgents({ enabled: true, agents: [{ agent: 'claude-desktop', name: 'Claude Desktop', status: 'not_registered' }] })
    const register = vi.fn(async () => {
      throw { code: 'AGENT_CONFIG_INVALID', message: 'expected value at line 1' }
    })
    render(<App api={{ ...f.api, externalAgentsRegister: register }} lang="en" screen="settings" />)
    fireEvent.click(await screen.findByRole('button', { name: 'AI agents' }))
    const row = within(await screen.findByRole('group', { name: 'Claude Desktop' }))
    fireEvent.click(row.getByRole('button', { name: 'Add' }))
    await screen.findByText(/settings file could not be read, so it was left as it is/)
    expect(screen.queryByText(/expected value/)).toBeNull()
  })
  it('is in Korean too', async () => {
    await open('ko')
    await screen.findByText('이 컴퓨터의 에이전트')
    expect(screen.getByRole('switch', { name: `이 컴퓨터의 에이전트가 ${product}의 기능을 쓰게 하기` })).toBeTruthy()
  })
  it('names the agent only, never a path', async () => {
    const f = createFakeApi()
    const ipc = vi.fn<Invoke>().mockResolvedValue({ enabled: true, agents: [] })
    const api = createTauriApi(f.api.agent, f.api, ipc as Invoke, { signIn: async () => () => {} })
    await api.externalAgentsStatus()
    await api.externalAgentsSetEnabled(true)
    await api.externalAgentsRegister('codex')
    await api.externalAgentsUnregister('claude-desktop')
    expect(ipc.mock.calls).toEqual([
      ['external_agents_status'],
      ['external_agents_set_enabled', { on: true }],
      ['external_agents_register', { agent: 'codex' }],
      ['external_agents_unregister', { agent: 'claude-desktop' }],
    ])
  })
})
