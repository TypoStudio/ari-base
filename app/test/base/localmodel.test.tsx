import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { App, type ScreenName } from '../../src/base/App'
import type { LocalModelAdapter, LocalModelStatus } from '../../src/base/platform/dto'
import { createFakeApi, type FakeState } from '../../src/base/platform/fake'
import { accountView } from '../../src/base/platform/accounts'
import { errorText } from '../../src/base/ui'
import { AccountSettings, AgentUiI18nProvider } from '@ari/agent-ui'
import { setModules } from './modules'

function show(page: ScreenName, state: FakeState = 'empty') {
  const fake = createFakeApi({ lang: 'en', state, stepMs: 0 })
  render(<App api={fake.api} lang="en" screen={page} />)
  return fake
}
const settings = async (state: FakeState, patch?: Partial<LocalModelStatus>) => {
  const f = createFakeApi({ lang: 'en', state, stepMs: 0 })
  if (patch) f.setLocalModel(patch)
  const status = vi.fn(f.api.localModelStatus)
  render(<App api={{ ...f.api, localModelStatus: status }} lang="en" screen="settings" />)
  fireEvent.click(await screen.findByRole('button', { name: 'AI agents' }))
  return Object.assign(f, { status })
}
const card = async () => within((await screen.findByText('Built-in model')).closest('.stack') as HTMLElement)

describe('built-in model settings section', () => {
  it('is there with no module turned on', async () => {
    setModules([])
    show('settings', 'empty')
    fireEvent.click(await screen.findByRole('button', { name: 'AI agents' }))
    expect(await screen.findByText('Built-in model')).toBeTruthy()
  })
  it('shows the size before the click, then downloads the chosen model', async () => {
    const f = await settings('empty')
    await screen.findByText('Built-in model')
    const row = within(await screen.findByRole('group', { name: 'Gemma 4 E4B' }))
    const button = row.getByRole('button', { name: 'Download' })
    expect(row.getByText('Size')).toBeTruthy()
    expect(row.getByText('5.5 GB')).toBeTruthy()
    expect(row.queryByText(/licen[cs]e|Apache/i)).toBeNull()
    expect(screen.getByText(/Free disk: 214\.7 GB/)).toBeTruthy()
    fireEvent.click(screen.getByText('Licenses'))
    expect(await screen.findByText('llama.cpp — MIT')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Gemma 4 E4B — Apache-2.0' }))
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'openLink', args: expect.stringContaining('huggingface') }))
    fireEvent.click(button)
    await screen.findByRole('button', { name: 'Pause' })
    expect(f.calls).toContainEqual({ name: 'localModelDownload', args: 'gemma-4-e4b' })
  })
  it('says why when the computer is unsupported, with no buttons', async () => {
    const f = show('settings', 'empty')
    f.setLocalModel({ supported: false, reason: 'Needs Apple Silicon.', phase: { state: 'unsupported' } })
    cleanup()
    render(<App api={f.api} lang="en" screen="settings" />)
    fireEvent.click(await screen.findByRole('button', { name: 'AI agents' }))
    await screen.findByText('Needs Apple Silicon.')
    expect(screen.queryByRole('button', { name: /Download/ })).toBeNull()
  })
  it('shows progress while downloading, polls only then, and pauses', async () => {
    const f = await settings('installing')
    await screen.findByText('Downloading the model')
    expect(screen.getByText('39%')).toBeTruthy()
    expect(screen.getByText(/^2,147 MB \/ 5,476 MB/)).toBeTruthy()
    const status = f.status
    status.mockClear()
    await waitFor(() => expect(status.mock.calls.length).toBeGreaterThanOrEqual(1), { timeout: 2500 })
    expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Pause' }))
    await screen.findByText('Download paused', { exact: false })
    expect(screen.getByText(/2\.1 GB \/ 5\.5 GB received/)).toBeTruthy()
    await act(async () => void (await new Promise((r) => setTimeout(r, 50)))) // the one read when polling stops
    status.mockClear()
    await act(async () => void (await new Promise((r) => setTimeout(r, 1300))))
    expect(status).not.toHaveBeenCalled()
    expect(f.calls.map((c) => c.name)).toContain('localModelCancel')
  })
  it('stops a running model and asks before removing it', async () => {
    const f = await settings('running')
    await screen.findAllByText('Gemma 4 E4B')
    expect(screen.getByText('Running')).toBeTruthy()
    fireEvent.click((await card()).getByRole('button', { name: 'Stop' }))
    await waitFor(() => expect(screen.queryByText('Running')).toBeNull())
    expect(f.calls).toContainEqual({ name: 'localModelStop', args: 'gemma-4-e4b' })
    fireEvent.click((await card()).getByRole('button', { name: 'Remove' }))
    await screen.findByText('Remove Gemma 4 E4B?')
    expect(screen.getByText(/The model file \(5\.\d GB\) is deleted from this computer/)).toBeTruthy()
    expect(f.calls.map((c) => c.name)).not.toContain('localModelRemove')
    fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Cancel' }))
    expect(f.calls.map((c) => c.name)).not.toContain('localModelRemove')
    fireEvent.click((await card()).getByRole('button', { name: 'Remove' }))
    await screen.findByText('Remove Gemma 4 E4B?')
    fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Remove' }))
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'localModelRemove', args: 'gemma-4-e4b' }))
    await screen.findAllByRole('button', { name: /^Download/ })
  })
  it('shows a failure with a way to retry and to remove', async () => {
    const failed = { kind: 'pinned' as const, id: 'gemma-4-e4b', label: 'Gemma 4 E4B', bytes: 5.1e9, ctx: 32768, tools: 'yes' as const, source: 'pinned', missing: false, engine: 'llama' as const, server: 'failed' as const, failure: 'The server could not start.', removal: 'deletes_file' as const, arch: null, quant: 'Q4_K_M', adapters: [] }
    const f = await settings('ready', { phase: { state: 'failed', message: 'The server could not start.' }, added: [failed] })
    await screen.findAllByText('The server could not start.')
    expect((await card()).getByRole('button', { name: 'Remove' })).toBeTruthy()
    fireEvent.click((await card()).getByRole('button', { name: 'Start again' }))
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'localModelStop', args: 'gemma-4-e4b' }))
  })
  it('offers a smaller model only when more than one fits', async () => {
    const f = show('settings', 'empty')
    const status = await f.api.localModelStatus()
    f.setLocalModel({ models: status.models.map((m, i) => ({ ...m, fits: i === 1 })) as LocalModelStatus['models'] })
    cleanup()
    render(<App api={f.api} lang="en" screen="settings" />)
    fireEvent.click(await screen.findByRole('button', { name: 'AI agents' }))
    await screen.findByRole('button', { name: 'Download' })
    expect(screen.getAllByRole('button', { name: 'Download' })).toHaveLength(1)
    expect(screen.getByText('Too large')).toBeTruthy()
  })
  it('maps its error codes to short messages', () => {
    for (const code of ['UNSUPPORTED', 'UNKNOWN_MODEL', 'TOO_LARGE', 'NO_SPACE', 'BUSY', 'FAILED', 'UNUSABLE', 'NOT_GGUF']) {
      const text = errorText({ code, message: 'raw detail' }, false)
      expect(text).not.toBe('raw detail')
      expect(errorText({ code, message: 'raw detail' }, true)).not.toBe(text)
    }
  })
})

describe('a paused download', () => {
  const e4b = { id: 'gemma-4-e4b', label: 'Gemma 4 E4B', received: 3.1e9, total: 14.4e9, kind: 'pinned' } as const
  it('shows what it kept, says Resume in its row, polls nothing, and resumes by its id', async () => {
    const f = await settings('empty', { paused: e4b })
    await screen.findByText('Download paused · 3.1 GB / 14.4 GB received')
    expect(screen.getByText('21%')).toBeTruthy()
    expect(screen.getByText(/pause it and continue later, even after quitting the app/)).toBeTruthy()
    expect(within(screen.getByRole('group', { name: 'Gemma 4 E4B' })).getByRole('button', { name: 'Resume' })).toBeTruthy()
    expect(f.calls.map((c) => c.name).filter((n) => n.startsWith('localModel')).every((n) => n === 'localModelFound' || n === 'localModelHub')).toBe(true)
    f.status.mockClear()
    await act(async () => void (await new Promise((r) => setTimeout(r, 1300))))
    expect(f.status).not.toHaveBeenCalled()
    fireEvent.click(screen.getAllByRole('button', { name: 'Resume' })[0]!)
    await screen.findByRole('button', { name: 'Pause' })
    expect(f.calls).toContainEqual({ name: 'localModelDownload', args: 'gemma-4-e4b' })
    expect(screen.queryByRole('alertdialog')).toBeNull()
    expect(screen.getByText(/^3,100 MB \/ 14,400 MB/)).toBeTruthy()
  })
  it('asks before discarding it', async () => {
    const f = await settings('empty', { paused: e4b })
    fireEvent.click(await screen.findByRole('button', { name: 'Discard' }))
    await screen.findByText('Discard the paused download?')
    expect(screen.getByText(/free disk space/)).toBeTruthy()
    fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Cancel' }))
    expect(names(f)).not.toContain('localModelDiscard')
    fireEvent.click(screen.getByRole('button', { name: 'Discard' }))
    fireEvent.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Discard' }))
    await waitFor(() => expect(names(f)).toContain('localModelDiscard'))
    await waitFor(() => expect(screen.queryByText(/Download paused/)).toBeNull())
  })
  it('asks before downloading another model, which discards it', async () => {
    const f = await settings('empty', { paused: e4b })
    fireEvent.click(within(await screen.findByRole('group', { name: 'Gemma 4 E2B' })).getByRole('button', { name: 'Download' }))
    await screen.findByText('Download another model?')
    expect(screen.getByText('The paused download of Gemma 4 E4B is discarded.')).toBeTruthy()
    expect(names(f)).not.toContain('localModelDownload')
    fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Download' }))
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'localModelDownload', args: 'gemma-4-e2b' }))
  })
  it('shows a download in whole megabytes and its speed once it moves', async () => {
    const f = await settings('ready', { phase: { state: 'downloading', what: 'model', received: 1_000_000_000, total: 32_171_285_376 } })
    await screen.findByText(/^1,000 MB \/ 32,171 MB$/)
    vi.useFakeTimers({ shouldAdvanceTime: true, now: Date.now() + 2000 })
    try {
      act(() => f.setLocalModel({ phase: { state: 'downloading', what: 'model', received: 1_090_000_000, total: 32_171_285_376 } }))
      await vi.advanceTimersByTimeAsync(1100)
      await screen.findByText(/^1,090 MB \/ 32,171 MB · \d+\.\d MB\/s$/)
    } finally {
      vi.useRealTimers()
    }
  })
  it('says the kept bytes are being checked before a resumed download goes on', async () => {
    await settings('ready', { phase: { state: 'downloading', what: 'model', received: 6e9, total: 24e9, checking: true } })
    await screen.findByText('Checking what was already downloaded before going on')
    expect(screen.getByText(/^6,000 MB \/ 24,000 MB/)).toBeTruthy()
  })
  it('says Resume in the Hugging Face row of a paused hub download', async () => {
    await open(await settings('empty', { paused: { id: 'h_qwen', label: 'Qwen3 4B', received: 1e9, total: 2.7e9, kind: 'hub' } }))
    goTab('More models')
    expect(within(await screen.findByRole('group', { name: 'Qwen3 4B' })).getByRole('button', { name: 'Resume' })).toBeTruthy()
  })
})

const open = async (f: Awaited<ReturnType<typeof settings>>) => {
  await screen.findByText('Built-in model')
  await screen.findByText('Already on this computer')
  return f
}
// One group of the model card shows at a time: switch to the one a test works in.
const goTab = (name: 'Recommended' | 'Already on this computer' | 'More models') => fireEvent.click(screen.getAllByText(name)[0]!)
const names = (f: { calls: { name: string }[] }) => f.calls.map((c) => c.name)
const usable = { id: 'f_a', label: 'Llama 3.2 3B', source: 'lmstudio', bytes: 2e9, usable: true, reason: null, ctx: 8192, quant: 'Q4_K_M', engine: 'llama' } as const
const tensors = { id: 'f_b', label: 'qwen2.5:7b', source: 'ollama', bytes: 4.7e9, usable: false, reason: 'ollama_tensors', ctx: null, quant: null, engine: 'llama' } as const
const selected = (kind: 'pinned' | 'found' | 'hub', patch: object = {}) => ({
  kind, id: 'x', label: 'Some model', bytes: 2e9, ctx: 4096, tools: 'unknown' as const, source: 'ollama', missing: false,
  engine: 'llama' as const, server: 'stopped' as const, failure: null,
  removal: kind === 'found' ? ('found_file' as const) : ('deletes_file' as const), arch: null as string | null, quant: null as string | null, adapters: [] as LocalModelAdapter[], ...patch,
})

describe('found and hub models', () => {
  it('shows three groups and never scans or fetches until the Hugging Face tab opens', async () => {
    const f = await open(await settings('empty'))
    expect(screen.getAllByText('Recommended').length).toBeGreaterThan(0)
    expect(screen.getByText('Already on this computer')).toBeTruthy()
    expect(screen.getByText('More models')).toBeTruthy()
    expect(screen.queryByRole('button', { name: 'Search' })).toBeNull()
    goTab('Already on this computer')
    expect(screen.getByRole('button', { name: 'Search' })).toBeTruthy()
    expect(screen.queryByRole('searchbox', { name: 'Search models' })).toBeNull()
    expect(f.calls.filter((c) => c.name === 'localModelFound' || c.name === 'localModelHub').every((c) => c.args === false)).toBe(true)
    expect(screen.queryByText('Llama 3.2 3B')).toBeNull()
    goTab('More models')
    await screen.findByText('Qwen3 4B')
    expect(f.calls.filter((c) => c.name === 'localModelHub' && c.args === true)).toHaveLength(1)
    goTab('Recommended')
    goTab('More models')
    expect(f.calls.filter((c) => c.name === 'localModelHub' && c.args === true)).toHaveLength(1)
  })
  it('lists found models on "Search"; an unusable row has its reason and no button', async () => {
    const f = await open(await settings('empty'))
    f.setLocalModelFound([usable, tensors])
    goTab('Already on this computer')
    fireEvent.click(screen.getByRole('button', { name: 'Search' }))
    await screen.findByText('Llama 3.2 3B')
    expect(f.calls).toContainEqual({ name: 'localModelFound', args: true })
    expect(screen.getByText(/Ollama’s own format/)).toBeTruthy()
    expect(screen.getAllByRole('button', { name: 'Add' })).toHaveLength(1)
    expect(screen.getByRole('button', { name: 'Search again' })).toBeTruthy()
  })
  it('marks an Ollama MLX model as such and lets it be used', async () => {
    const f = await open(await settings('empty'))
    f.setLocalModelFound([{ ...usable, id: 'f_m', label: 'qwen3.8:27b', source: 'ollama', quant: 'MLX', engine: 'mlx' }])
    goTab('Already on this computer')
    fireEvent.click(screen.getByRole('button', { name: 'Search' }))
    await screen.findByText('qwen3.8:27b')
    expect(screen.getByText('Ollama · MLX', { exact: false })).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Add' }))
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'localModelUse', args: 'f_m' }))
  })
  it('says when nothing was found', async () => {
    const f = await open(await settings('empty'))
    f.setLocalModelFound([])
    goTab('Already on this computer')
    fireEvent.click(screen.getByRole('button', { name: 'Search' }))
    await screen.findByText('No models found')
  })
  it('"Add" sends only the id and lists the model as added', async () => {
    const f = await open(await settings('empty'))
    f.setLocalModelFound([usable])
    goTab('Already on this computer')
    fireEvent.click(screen.getByRole('button', { name: 'Search' }))
    fireEvent.click(await screen.findByRole('button', { name: 'Add' }))
    await screen.findByText('Default')
    expect(f.calls).toContainEqual({ name: 'localModelUse', args: 'f_a' })
    expect(screen.queryByText('Not known yet')).toBeNull()
  })
  it('offers a listed model another Ari app already downloaded as "Add", in both tabs, with no search', async () => {
    const base = await createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 }).api.localModelStatus()
    const f = await open(await settings('empty', { models: base.models.map((m) => (m.id === 'gemma-4-e2b' ? { ...m, onDisk: true } : m)) }))
    const row = within(await screen.findByRole('group', { name: 'Gemma 4 E2B' }))
    expect(row.getByText('Downloaded already')).toBeTruthy()
    expect(row.queryByRole('button', { name: 'Download' })).toBeNull()
    goTab('Already on this computer')
    const local = within(await screen.findByRole('group', { name: 'Gemma 4 E2B' }))
    expect(local.getByText('Downloaded by an Ari app')).toBeTruthy()
    fireEvent.click(local.getByRole('button', { name: 'Add' }))
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'localModelDownload', args: 'gemma-4-e2b' }))
  })
  it('"Pick a file…" asks Rust and shows the new row', async () => {
    const f = await open(await settings('empty'))
    goTab('Already on this computer')
    fireEvent.click(screen.getByRole('button', { name: 'Pick a file…' }))
    await screen.findByText('my-model')
    expect(names(f)).toContain('localModelPickFile')
  })
  it('loads the Hugging Face list by itself, with size first, and downloads by id', async () => {
    const f = await open(await settings('empty'))
    expect(screen.queryByText('Qwen3 4B')).toBeNull()
    goTab('More models')
    await screen.findByText('Qwen3 4B')
    expect(f.calls).toContainEqual({ name: 'localModelHub', args: true })
    expect(screen.getByText(/well-known publishers/)).toBeTruthy()
    expect(screen.getByText('May work with the app’s features')).toBeTruthy()
    expect(within(screen.getByRole('group', { name: 'Qwen3 4B' })).getByText('2.7 GB')).toBeTruthy()
    fireEvent.click(within(screen.getByRole('group', { name: 'Qwen3 4B' })).getByRole('button', { name: 'Download' }))
    await screen.findByRole('button', { name: 'Pause' })
    expect(f.calls).toContainEqual({ name: 'localModelDownload', args: 'h_qwen' })
  })
  it('shows empty and offline states of the Hugging Face list', async () => {
    const f = await open(await settings('empty'))
    f.setLocalModelHub('empty')
    goTab('More models')
    await screen.findByText('No new model fits this computer')
    f.setLocalModelHub('offline')
    fireEvent.click(screen.getByRole('button', { name: 'Refresh' }))
    await screen.findByText('Cannot reach huggingface.co.')
    expect(screen.getByRole('button', { name: 'Try again' })).toBeTruthy()
  })
  it('searches Hugging Face as words are typed, and goes back to the list when cleared', async () => {
    const f = await open(await settings('empty'))
    goTab('More models')
    await screen.findByText('Qwen3 4B')
    const box = screen.getByRole('searchbox', { name: 'Search models' })
    fireEvent.change(box, { target: { value: 'ph' } })
    fireEvent.change(box, { target: { value: ' phi  mini ' } })
    await screen.findByText('Phi 5 Mini')
    expect(screen.queryByText('Qwen3 4B')).toBeNull()
    const searches = f.calls.filter((c) => c.name === 'localModelHub' && typeof c.args === 'object')
    expect(searches, 'one search once typing rests').toEqual([{ name: 'localModelHub', args: { refresh: true, query: 'phi  mini' } }])
    fireEvent.change(box, { target: { value: 'nothing-like-it' } })
    await screen.findByText('No result fits this computer')
    fireEvent.change(box, { target: { value: '' } })
    await screen.findByText('Qwen3 4B')
    expect(f.calls.filter((c) => c.name === 'localModelHub' && c.args === true), 'the list is not fetched again').toHaveLength(1)
  })
  it('adds another model beside the one there, without asking', async () => {
    const f = await open(await settings('ready'))
    goTab('More models')
    fireEvent.click(within(await screen.findByRole('group', { name: 'Qwen3 4B' })).getByRole('button', { name: 'Download' }))
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'localModelDownload', args: 'h_qwen' }))
    expect(screen.queryByRole('alertdialog')).toBeNull()
  })
  it('says whether removing deletes the file or only takes it off the list', async () => {
    await open(await settings('ready', { added: [selected('found')] }))
    fireEvent.click((await card()).getByRole('button', { name: 'Remove' }))
    await screen.findByText('Remove Some model?')
    expect(screen.getByText(/already on this computer \(Ollama\), so it is only removed from this list/)).toBeTruthy()
    cleanup()
    await open(await settings('ready', { added: [selected('hub', { source: 'huggingface' })] }))
    fireEvent.click((await card()).getByRole('button', { name: 'Remove' }))
    await screen.findByText(/The model file \(2\.0 GB\) is deleted from this computer/)
    cleanup()
    await open(await settings('ready', { added: [selected('hub', { source: 'huggingface', removal: 'shared_file' })] }))
    fireEvent.click((await card()).getByRole('button', { name: 'Remove' }))
    await screen.findByText(/Another Ari app uses this model file, so it is only removed from this list/)
    cleanup()
    await open(await settings('ready', { added: [selected('pinned', { removal: 'unsure' })] }))
    fireEvent.click((await card()).getByRole('button', { name: 'Remove' }))
    await screen.findByText(/could not be checked, so it is only removed from this list/)
  })
  it('shows the tools badge per value', async () => {
    for (const [tools, text] of [['yes', 'Works with the app’s features'], ['no', 'Chat only'], ['unknown', null]] as const) {
      cleanup()
      await settings('ready', { added: [selected('found', { tools })] })
      if (text) await screen.findAllByText(text)
      else {
        await screen.findByText('Some model')
        expect(screen.queryByText(/Chat only|Works with the app/)).toBeNull()
      }
    }
  })
  it('describes each model by size, with a code hint', async () => {
    const f = await open(await settings('empty'))
    f.setLocalModelFound([
      { ...usable, id: 'f_s', label: 'Tiny', bytes: 2e9 },
      { ...usable, id: 'f_m', label: 'Mid', bytes: 7e9 },
      { ...usable, id: 'f_l', label: 'Large', bytes: 14e9 },
      { ...usable, id: 'f_x', label: 'Huge', bytes: 30e9 },
      { ...usable, id: 'f_c', label: 'Qwen Coder 7B', bytes: 5e9 },
    ])
    goTab('Already on this computer')
    fireEvent.click(screen.getByRole('button', { name: 'Search' }))
    await screen.findByText('Tiny')
    // A headline and one sentence per size tier; the code hint rides on the headline.
    for (const [headline, detail] of [
      ['Light and fast', /Good for short questions/],
      ['A balanced choice', /multi-step requests/],
      ['Smarter, but slower', /complex writing and hard requests/],
      ['The strongest · very slow', /For the hardest work/],
      ['For everyday tasks · for coding', /light everyday work/],
    ] as const) {
      expect(screen.getAllByText(headline).length).toBeGreaterThan(0)
      expect(screen.getAllByText(detail).length).toBeGreaterThan(0)
    }
    expect(screen.getByText(/general guidance based on model size/)).toBeTruthy()
  })
  it('shows each row’s quantisation with its bits, in the open', async () => {
    await open(await settings('ready', { added: [selected('hub', { id: 'h_a', label: 'Added Q', quant: 'UD-Q4_K_XL' }), selected('found', { id: 'f_x', label: 'Blob', quant: null })] }))
    expect(within(await screen.findByRole('group', { name: 'Added Q' })).getByText('UD-Q4_K_XL · 4-bit')).toBeTruthy()
    expect(within(screen.getByRole('group', { name: 'Blob' })).queryByText(/-bit/)).toBeNull()
  })
  it('shows the quantisation of found and listed models in the row, not only in a tooltip', async () => {
    const f = await open(await settings('empty'))
    f.setLocalModelFound([{ ...usable, id: 'f_q', label: 'Eight', quant: 'Q8_0' }, { ...usable, id: 'f_m', label: 'Mlx one', source: 'ollama', quant: 'MLX', engine: 'mlx' }])
    expect(screen.getAllByText('Q4_K_M · 4-bit').length).toBeGreaterThan(0)
    goTab('Already on this computer')
    fireEvent.click(screen.getByRole('button', { name: 'Search' }))
    expect(within(await screen.findByRole('group', { name: 'Eight' })).getByText('Q8_0 · 8-bit')).toBeTruthy()
    expect(within(screen.getByRole('group', { name: 'Mlx one' })).queryByText(/-bit/)).toBeNull()
  })
  it('keeps licenses out of rows and lists the listed models in a disclosure', async () => {
    const f = await open(await settings('empty'))
    f.setLocalModelFound([usable])
    goTab('Already on this computer')
    fireEvent.click(screen.getByRole('button', { name: 'Search' }))
    await screen.findByText('Llama 3.2 3B')
    goTab('More models')
    await screen.findByText('Qwen3 4B')
    for (const row of screen.getAllByRole('group')) expect(within(row).queryByText(/Apache|MIT/)).toBeNull()
    fireEvent.click(screen.getByText('Licenses'))
    await screen.findByText(/terms of use set by/)
    expect(screen.queryByRole('button', { name: /Llama 3\.2 3B —/ })).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Qwen3 4B — Apache-2.0' }))
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'openLink', args: expect.stringContaining('Qwen3-4B') }))
  })
  it('stays quiet when the mount-time cache reads fail', async () => {
      const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
    const fail = async () => {
      throw { code: 'FAILED', message: 'x' }
    }
    render(<App api={{ ...f.api, localModelFound: fail, localModelHub: fail }} lang="en" screen="settings" />)
    fireEvent.click(await screen.findByRole('button', { name: 'AI agents' }))
    await screen.findByText('Already on this computer')
    expect(screen.queryByText('Could not finish')).toBeNull()
  })
  it('lists every model added, the default first, and makes another the default', async () => {
    const e4b = selected('pinned', { id: 'gemma-4-e4b', label: 'Gemma 4 E4B', server: 'running', source: 'pinned' })
    const f = await settings('ready', { added: [selected('found', { id: 'f_a' }), e4b] })
    const first = within(await screen.findByRole('group', { name: 'Some model' }))
    expect(first.getByText('Default')).toBeTruthy()
    expect(first.queryByRole('button', { name: 'Make default' })).toBeNull()
    const row = within(screen.getAllByRole('group', { name: 'Gemma 4 E4B' })[0]!)
    expect(row.getByText('Running')).toBeTruthy()
    expect(row.queryByText('Default')).toBeNull()
    fireEvent.click(row.getByRole('button', { name: 'Make default' }))
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'localModelUse', args: 'gemma-4-e4b' }))
    await waitFor(() => expect(within(screen.getAllByRole('group', { name: 'Gemma 4 E4B' })[0]!).getByText('Default')).toBeTruthy())
  })
  it('says a missing file is gone and offers to remove it', async () => {
    await settings('ready', { added: [selected('found', { missing: true })] })
    await screen.findByText(/gone or has changed/)
    expect((await card()).getByRole('button', { name: 'Remove' })).toBeTruthy()
  })
  it('disables row actions while a trial is starting', async () => {
    await settings('ready', { phase: { state: 'starting' }, added: [selected('pinned', { server: 'starting' })] })
    await screen.findByText('Starting')
    goTab('Already on this computer')
    expect((screen.getByRole('button', { name: 'Search' }) as HTMLButtonElement).getAttribute('aria-disabled')).toBe('true')
    goTab('More models')
    const row = within(await screen.findByRole('group', { name: 'Qwen3 4B' }))
    expect((row.getByRole('button', { name: 'Download' }) as HTMLButtonElement).getAttribute('aria-disabled')).toBe('true')
  })
})

describe('LoRA adapters', () => {
  const lora = (patch: Partial<LocalModelAdapter> = {}): LocalModelAdapter => ({ id: 'gemma-4-e4b.lora-tone-1a2b3c4d', kind: 'hub', label: 'Tone LoRA', bytes: 2e8, source: 'example/tone-lora', missing: false, ...patch })
  const gemma = (patch: object = {}) => selected('pinned', { id: 'gemma-4-e4b', label: 'Gemma 4 E4B', source: 'pinned', arch: 'gemma4', ...patch })
  it('lists a LoRA hub entry with a badge and its base model, and adds it to a chosen model by ids', async () => {
    const f = await open(await settings('ready', { added: [gemma()] }))
    goTab('More models')
    const row = within(await screen.findByRole('group', { name: 'Gemma 4 Tone LoRA' }))
    expect(row.getByText('LoRA')).toBeTruthy()
    expect(row.getByText('Base model: google/gemma-4-e4b')).toBeTruthy()
    expect(row.queryByRole('button', { name: 'Download' })).toBeNull()
    expect((row.getByRole('combobox') as HTMLSelectElement).value).toBe('gemma-4-e4b')
    fireEvent.click(row.getByRole('button', { name: 'Add' }))
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'localModelLoraDownload', args: { model: 'gemma-4-e4b', lora: 'h_lora' } }))
    await waitFor(() => expect(screen.getAllByText('Tone LoRA', { exact: false }).length).toBeGreaterThan(0))
  })
  it('offers no model of another architecture, and says to add a matching one', async () => {
    await open(await settings('ready', { added: [gemma({ arch: 'llama' })] }))
    goTab('More models')
    const row = within(await screen.findByRole('group', { name: 'Gemma 4 Tone LoRA' }))
    expect(row.queryByRole('combobox')).toBeNull()
    expect(row.getByText(/Add a matching base model \(gemma4\) first/)).toBeTruthy()
  })
  it('lists a model’s adapters and removes one after asking', async () => {
    const f = await settings('ready', { added: [gemma({ adapters: [lora(), lora({ id: 'gemma-4-e4b.lora-picked', kind: 'found', label: 'mine', source: 'picked', missing: true })] })] })
    await screen.findByText('Tone LoRA')
    expect(screen.getByText('example/tone-lora')).toBeTruthy()
    expect(screen.getByText('File missing')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Remove LoRA Tone LoRA' }))
    await screen.findByText(/downloaded LoRA file is deleted/)
    fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Remove' }))
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'localModelLoraRemove', args: { model: 'gemma-4-e4b', lora: 'gemma-4-e4b.lora-tone-1a2b3c4d' } }))
  })
  it('picks a LoRA file for a llama.cpp model only', async () => {
    const mlx = selected('found', { id: 'f_mlx', label: 'MLX model', engine: 'mlx' })
    const f = await settings('ready', { added: [gemma(), mlx] })
    await screen.findAllByText('MLX model')
    const buttons = screen.getAllByRole('button', { name: 'Pick a LoRA file…' })
    expect(buttons).toHaveLength(1)
    fireEvent.click(buttons[0]!)
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'localModelLoraPick', args: 'gemma-4-e4b' }))
    await screen.findByText('my-lora')
  })
  it('says a LoRA is downloading', async () => {
    await settings('ready', { phase: { state: 'downloading', what: 'adapter', received: 1, total: 2 }, added: [gemma()] })
    await screen.findByText('Downloading the LoRA')
  })
})

// The guide window's built-in model card (the same `localmodel_*` status) is tested in `agentSetup.test.tsx`.

describe('accounts list', () => {
  it('offers no edit on the built-in model runner, and still does on others', () => {
    const row = (type: string, runnerId: string) =>
      accountView({
        runnerId, kind: 'http', type, name: `${type} runner`, models: ['m'], protocol: null, hasApiKey: false,
        envCount: 0, billing: 'local', managed: false, tools: 'none', ask: true,
      } as never)
    const noop = () => {}
    render(
      <AgentUiI18nProvider lang="en">
        <AccountSettings
          accounts={[row('localmodel', 'rnr_a'), row('ollama', 'rnr_b')]}
          roleDefaults={{}}
          can={{ editAccounts: true }}
          onEditModels={noop}
          onEditName={noop}
          onEditCredential={noop}
          onEditPrices={noop}
          onRemoveAccount={noop}
        />
      </AgentUiI18nProvider>,
    )
    // The built-in row has no overflow entries but "make default" none here; the other has Rename and Remove.
    const menus = screen.getAllByRole('button', { name: 'More' })
    expect(menus).toHaveLength(1)
    fireEvent.click(menus[0]!)
    expect(screen.getAllByRole('menuitem', { name: 'Remove' })).toHaveLength(1)
    expect(screen.getAllByRole('menuitem', { name: 'Rename' })).toHaveLength(1)
    expect(screen.getAllByText('Managed by the app')).toHaveLength(1)
  })
})
