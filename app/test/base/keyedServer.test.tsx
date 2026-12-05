// A local server that answers only that it wants a key (an API proxy on 127.0.0.1:8317): the
// settings' detected list offers it to add with a key, and the guide window lists it as needing one.
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { App, type ScreenName } from '../../src/base/App'
import { createFakeApi, type FakeState } from '../../src/base/platform/fake'
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: vi.fn() }))

const click = async (name: string) => fireEvent.click(await screen.findByRole('button', { name }))
const proxy = {
  kind: 'http' as const,
  type: 'openai-compat' as const,
  displayName: 'Local API proxy (127.0.0.1:8317)',
  baseUrl: 'http://127.0.0.1:8317/v1',
  models: [],
  needsKey: true,
}

function show(page: ScreenName, state: FakeState, setup?: (f: ReturnType<typeof createFakeApi>) => void) {
  const fake = createFakeApi({ lang: 'en', state, stepMs: 0 })
  setup?.(fake)
  render(<App api={fake.api} lang="en" screen={page} />)
  return fake
}

describe('a detected server that needs a key', () => {
  it('is offered under Add AI agent and added with its address prefilled and a key', async () => {
    const f = show('settings', 'empty')
    const add = vi.spyOn(f.api, 'addAccount')
    await click('AI agents')
    await click('Add AI agent')
    await click('Look again')
    await screen.findByText(/Found — needs a key/)
    await click('Add with a key')
    const endpoint = (await screen.findByRole('textbox', { name: 'Endpoint' })) as HTMLInputElement
    expect(endpoint.value).toBe('http://127.0.0.1:8317/v1')
    expect((screen.getByRole('textbox', { name: 'Display name' }) as HTMLInputElement).value).toBe(proxy.displayName)
    expect(screen.getByText(/only through its OpenAI-compatible endpoint \(\/v1\) and its Anthropic endpoint/)).toBeTruthy()
    fireEvent.change(screen.getByLabelText('API key'), { target: { value: 'sk-local' } })
    await click('Save')
    await waitFor(() =>
      expect(add).toHaveBeenCalledWith({
        provider: 'openai-compat',
        name: proxy.displayName,
        endpoint: 'http://127.0.0.1:8317/v1',
        credential: 'sk-local',
      }),
    )
    // Adding it is the settings window's account add, never `runners.add` without the key.
    expect(f.calls.some((c) => c.name === 'adoptRunner')).toBe(false)
  })

  it('gets the app tools switch once added, which turns its tools on and off', async () => {
    const f = show('settings', 'empty')
    const tools = vi.spyOn(f.api, 'setAccountTools')
    await click('AI agents')
    await click('Add AI agent')
    await click('Look again')
    await click('Add with a key')
    fireEvent.change(await screen.findByLabelText('API key'), { target: { value: 'sk-local' } })
    await click('Save')
    const toggle = (await screen.findByRole('switch', { name: 'Use app tools' })) as HTMLInputElement
    expect(toggle.checked).toBe(false)
    expect(screen.getByText(/Writes require approval/)).toBeTruthy()
    fireEvent.click(toggle)
    await waitFor(() => expect(tools).toHaveBeenCalledWith(expect.stringMatching(/^run_/), 'on'))
    await waitFor(() => expect((screen.getByRole('switch', { name: 'Use app tools' }) as HTMLInputElement).checked).toBe(true))
    fireEvent.click(screen.getByRole('switch', { name: 'Use app tools' }))
    await waitFor(() => expect(tools).toHaveBeenLastCalledWith(expect.stringMatching(/^run_/), 'off'))
  })

  it('is listed by the guide window as needing a key, which leads to the settings window', async () => {
    const f = show('guide', 'no-runner', (f) => vi.spyOn(f.api.agent, 'probeRunners').mockResolvedValue([proxy]))
    await screen.findByText(proxy.displayName)
    expect(screen.getByText('Needs a key to use')).toBeTruthy()
    expect(screen.queryByRole('button', { name: 'Use this' })).toBeNull()
    await click('Add its key in Settings')
    await waitFor(() => expect(f.calls.some((c) => c.name === 'closeRunnerGuide')).toBe(true))
    expect(f.calls.filter((c) => c.name === 'openWindow').map((c) => c.args)).toEqual([{ window: 'settings', section: 'accounts' }])
    expect(f.calls.some((c) => c.name === 'useFound')).toBe(false)
  })

  it('is listed beside a server that can be used at once', async () => {
    const ollama = { kind: 'http' as const, type: 'ollama' as const, displayName: 'Ollama', baseUrl: 'http://localhost:11434/v1', models: ['llama3'] }
    show('guide', 'no-runner', (f) => vi.spyOn(f.api.agent, 'probeRunners').mockResolvedValue([proxy, ollama]))
    // The row's name (the "Use this" button's tooltip may say it too).
    await screen.findByText('Ollama', { selector: 'strong' })
    expect(screen.getByText('AI server on this computer · 1 model: llama3')).toBeTruthy()
    expect(screen.getAllByRole('button', { name: 'Use this' })).toHaveLength(1)
    expect(screen.getByRole('button', { name: 'Add its key in Settings' })).toBeTruthy()
  })
})
