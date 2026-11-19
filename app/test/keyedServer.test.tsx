// A local server that answers only that it wants a key (an API proxy on 127.0.0.1:8317): the
// settings' detected list offers it to add with a key, and the first-run guide names it.
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { App, type ScreenName } from '../src/App'
import { createFakeApi, type FakeState } from '../src/platform/fake'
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
  it('is offered in the accounts section and added with its address prefilled and a key', async () => {
    const f = show('settings', 'empty')
    const add = vi.spyOn(f.api, 'addAccount')
    await click('Accounts and runners')
    await click('Look again')
    await screen.findByText(/Found — needs a key/)
    await click('Add with a key')
    const endpoint = (await screen.findByRole('textbox', { name: 'Endpoint' })) as HTMLInputElement
    expect(endpoint.value).toBe('http://127.0.0.1:8317/v1')
    expect((screen.getByRole('textbox', { name: 'Account name' }) as HTMLInputElement).value).toBe(proxy.displayName)
    expect(screen.getByText(/only through its OpenAI-compatible endpoint \(\/v1\) and its Anthropic endpoint/)).toBeTruthy()
    fireEvent.change(screen.getByLabelText('API key'), { target: { value: 'sk-local' } })
    await click('Save account')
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
    await click('Accounts and runners')
    await click('Look again')
    await click('Add with a key')
    fireEvent.change(await screen.findByLabelText('API key'), { target: { value: 'sk-local' } })
    await click('Save account')
    const toggle = (await screen.findByRole('switch', { name: 'Use app tools' })) as HTMLInputElement
    expect(toggle.checked).toBe(false)
    expect(screen.getByText(/Write tools still ask first/)).toBeTruthy()
    fireEvent.click(toggle)
    await waitFor(() => expect(tools).toHaveBeenCalledWith(expect.stringMatching(/^run_/), 'on'))
    await waitFor(() => expect((screen.getByRole('switch', { name: 'Use app tools' }) as HTMLInputElement).checked).toBe(true))
    fireEvent.click(screen.getByRole('switch', { name: 'Use app tools' }))
    await waitFor(() => expect(tools).toHaveBeenLastCalledWith(expect.stringMatching(/^run_/), 'off'))
  })

  it('is named by the first-run guide when it is all that was found', async () => {
    show('notes', 'no-runner', (f) => vi.spyOn(f.api.agent, 'probeRunners').mockResolvedValue([proxy]))
    await screen.findByRole('heading', { name: 'Set up a runner to start talking' })
    await screen.findByText(/Found Local API proxy \(127\.0\.0\.1:8317\) on this computer — it needs a key/)
  })

  it('is not named by the guide when something else was found too', async () => {
    const ollama = { kind: 'http' as const, type: 'ollama' as const, displayName: 'Ollama', baseUrl: 'http://localhost:11434/v1', models: [] }
    let probe: ReturnType<typeof vi.fn> | undefined
    show('notes', 'no-runner', (f) => (probe = vi.spyOn(f.api.agent, 'probeRunners').mockResolvedValue([proxy, ollama])))
    await screen.findByRole('heading', { name: 'Set up a runner to start talking' })
    // The hook's probe and the guide's own have both answered.
    await waitFor(() => expect(probe?.mock.results.length).toBe(2))
    await Promise.all(probe!.mock.results.map((r) => r.value))
    expect(screen.queryByText(/it needs a key/)).toBeNull()
  })
})
