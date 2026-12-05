// The guide window (`Guide`, `agent_setup`): the built-in model first — every state of its card, the
// download this window starts and the model it then uses — then what was found with one press, then
// Claude Code's sign-in; closing itself once something became usable; and the settings window's way
// back to it.
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { App, type ScreenName } from '../../src/base/App'
import { createFakeApi, type FakeState } from '../../src/base/platform/fake'
import { createTauriApi, type Invoke } from '../../src/base/platform/tauri'
import type { LocalModelStatus } from '../../src/base/platform/dto'
import { minutesLeft } from '../../src/base/screens/Guide'
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: vi.fn() }))

type Fake = ReturnType<typeof createFakeApi>
const click = async (name: string) => fireEvent.click(await screen.findByRole('button', { name }))
// The card asks for the built-in model's status once a second while a download runs.
const poll = { timeout: 4000 }
const claude = { kind: 'cli' as const, type: 'claude' as const, displayName: 'Claude Code', binaryPath: '', versionOutput: '2.1.0 (Claude Code)' }
const ollama = { kind: 'http' as const, type: 'ollama' as const, displayName: 'Ollama', baseUrl: 'http://localhost:11434/v1', models: ['llama3', 'phi'] }
const GIB = 2 ** 30
const GET = 'Get the built-in model · 5.5 GB'
const pinned = (patch: Partial<NonNullable<LocalModelStatus['selected']>> = {}): NonNullable<LocalModelStatus['selected']> => ({
  kind: 'pinned', id: 'gemma-4-e4b', label: 'Gemma 4 E4B', bytes: 5.1 * GIB, ctx: 32768, tools: 'yes', source: 'pinned', missing: false, ...patch,
})

function show(page: ScreenName, options: { state?: FakeState; lang?: 'ko' | 'en'; before?: (f: Fake) => void } = {}) {
  const lang = options.lang ?? 'en'
  const fake = createFakeApi({ lang, state: options.state ?? 'no-runner', stepMs: 0 })
  options.before?.(fake)
  render(<App api={fake.api} lang={lang} screen={page} />)
  return fake
}
const named = (f: Fake, name: string) => f.calls.filter((c) => c.name === name)
const card = async () => within((await screen.findByRole('heading', { name: 'Run only on my computer' })).closest('.stack') as HTMLElement)
const off = (name: string) => {
  const button = screen.getByRole('button', { name }) as HTMLButtonElement
  return button.disabled || button.getAttribute('aria-disabled') === 'true'
}

describe('the window', () => {
  it('shows the built-in model first, then what is on this computer, then signing in', async () => {
    show('guide', { before: (f) => vi.spyOn(f.api.agent, 'probeRunners').mockResolvedValue([ollama]) })
    await screen.findByRole('button', { name: GET })
    await screen.findByRole('list', { name: 'Found on this computer' })
    expect(screen.getByRole('heading', { level: 2 }).textContent).toBe('Set up an AI agent')
    expect(screen.getAllByRole('heading', { level: 3 }).map((h) => h.textContent)).toEqual([
      'Run only on my computer',
      'Already on this computer',
      'Sign in and use',
    ])
  })

  it('closes itself when something becomes usable while it is open, and stays when opened while one is', async () => {
    const ready = show('guide', { state: 'ready' })
    await screen.findByRole('heading', { name: 'Set up an AI agent' })
    await act(async () => {})
    act(() => void window.dispatchEvent(new Event('focus')))
    await act(async () => {})
    expect(named(ready, 'closeRunnerGuide')).toHaveLength(0)
    document.body.innerHTML = ''

    const f = show('guide')
    await screen.findByRole('heading', { name: 'Set up an AI agent' })
    await act(async () => {})
    expect(named(f, 'closeRunnerGuide')).toHaveLength(0)
    f.connectRunner()
    act(() => void window.dispatchEvent(new Event('focus')))
    await waitFor(() => expect(named(f, 'closeRunnerGuide')).toHaveLength(1))
  })

  it('is dismissed for now with Not now', async () => {
    const f = show('guide')
    await click('Not now')
    await waitFor(() => expect(named(f, 'closeRunnerGuide')).toHaveLength(1))
    expect(named(f, 'localModelDownload')).toHaveLength(0)
  })
})

describe('what is already on this computer', () => {
  it('lists servers before programs and uses one with one press, then closes', async () => {
    const f = show('guide', { before: (f) => vi.spyOn(f.api.agent, 'probeRunners').mockResolvedValue([claude, ollama]) })
    const list = await screen.findByRole('list', { name: 'Found on this computer' })
    const rows = within(list).getAllByRole('listitem')
    expect(rows.map((r) => r.textContent)).toEqual([expect.stringContaining('Ollama'), expect.stringContaining('Claude Code')])
    expect(within(rows[0]!).getByText('AI server on this computer · 2 models: llama3, phi')).toBeTruthy()
    expect(within(rows[1]!).getByText('AI agent program')).toBeTruthy()
    // No path, no address, no "runner" or "CLI" on screen.
    expect(document.body.textContent).not.toMatch(/localhost|11434|runner|\bCLI\b|HTTP/)
    fireEvent.click(within(rows[1]!).getByRole('button', { name: 'Use this' }))
    await waitFor(() => expect(named(f, 'closeRunnerGuide')).toHaveLength(1))
    expect(named(f, 'useFound').map((c) => c.args)).toEqual(['cli:claude'])
  })

  it('marks one used before, and says why a press did not work and stays open', async () => {
    const f = show('guide', {
      before: (f) => {
        f.setup.offers = [{ key: 'server:ollama', kind: 'server', name: 'Ollama', models: 1, modelNames: ['llama3'], needsKey: false, usedBefore: true }]
        f.setup.useFoundError = { code: 'NOT_FOUND', message: 'gone' }
      },
    })
    await screen.findByText('Used before')
    await click('Use this')
    await screen.findByText('It is no longer on this computer. Press “Check again”.')
    expect(named(f, 'closeRunnerGuide')).toHaveLength(0)
  })

  it('sends one that needs a key to the settings window', async () => {
    const f = show('guide', {
      lang: 'ko',
      before: (f) => (f.setup.offers = [{ key: 'server:openai-compat', kind: 'server', name: 'Proxy', models: 0, modelNames: [], needsKey: true, usedBefore: false }]),
    })
    await screen.findByText('키가 있어야 쓸 수 있습니다')
    expect(screen.queryByRole('button', { name: '이것 쓰기' })).toBeNull()
    await click('설정에서 키 넣기')
    await waitFor(() => expect(named(f, 'closeRunnerGuide')).toHaveLength(1))
    expect(named(f, 'openWindow').map((c) => c.args)).toEqual([{ window: 'settings', section: 'accounts' }])
  })
})

describe('sign in and use', () => {
  it('says what it needs, offers the one-press install, opens the vendor’s page and looks again', async () => {
    let found: (typeof claude)[] = []
    const f = show('guide', { before: (f) => vi.spyOn(f.api.agent, 'probeRunners').mockImplementation(async () => found) })
    await screen.findByText(/This needs a paid Claude plan \(Pro or Max\) and Claude Code installed from Anthropic/)
    expect(screen.getByRole('button', { name: 'Install Claude Code' })).toBeTruthy()
    expect(document.body.textContent).toContain('claude.ai/install.sh')
    await click('Open the install page')
    await waitFor(() => expect(named(f, 'openInstallPage').map((c) => c.args)).toEqual(['claude-code']))
    found = [claude]
    await click('Check again')
    await screen.findByText('Claude Code is on this computer. If it is new, sign in first, then press “Use this” next to it above.')
    expect(screen.getByRole('button', { name: 'Use this' })).toBeTruthy()
    await click('Open sign-in window')
    await screen.findByText('Finish signing in through the browser in the window that opened, then press “Use this” next to Claude Code above.')
    expect(named(f, 'signInClaudeCode')).toHaveLength(1)
  })

  it('reads in Korean', async () => {
    show('guide', { lang: 'ko' })
    await screen.findByRole('heading', { name: '로그인해서 쓰기' })
    expect(screen.getByRole('button', { name: '설치 안내 열기' })).toBeTruthy()
    expect(screen.getByRole('button', { name: '다시 확인' })).toBeTruthy()
    expect(screen.getByRole('button', { name: '나중에' })).toBeTruthy()
  })
})

describe('run only on my computer', () => {
  it('says what it downloads and why, then downloads the recommended model', async () => {
    const f = show('guide')
    const c = await card()
    await c.findByText('Gemma 4 E4B · 5.5 GB')
    expect(c.getByText(/No account is needed/)).toBeTruthy()
    expect(c.getByText(/This computer has 16 GB of memory, so it picked this model/)).toBeTruthy()
    expect(c.getByText(/Free disk: 214\.7 GB/)).toBeTruthy()
    expect(c.getByText(/pause the download and continue it later/)).toBeTruthy()
    expect(c.getByText(/slower and less capable than an AI running in the cloud/)).toBeTruthy()
    await click(GET)
    await waitFor(() => expect(named(f, 'localModelDownload').map((c) => c.args)).toEqual(['gemma-4-e4b']))
    await screen.findByRole('progressbar', { name: 'Downloading the AI engine' })
  })

  it('shows the model download’s progress, pauses it and continues from where it stopped', async () => {
    const f = show('guide')
    await click(GET)
    await screen.findByRole('progressbar', { name: 'Downloading the AI engine' })
    act(() => f.setLocalModel({ phase: { state: 'downloading', what: 'model', received: 2 * GIB, total: 5.1 * GIB } }))
    await screen.findByRole('progressbar', { name: 'Downloading the model: Gemma 4 E4B' }, poll)
    expect(screen.getByText('2.1 GB / 5.5 GB')).toBeTruthy()
    await click('Pause')
    await screen.findByText('The download of Gemma 4 E4B stopped at 2.1 GB of 5.5 GB. Continuing picks up where it stopped.')
    expect(named(f, 'localModelCancel')).toHaveLength(1)
    await click('Continue')
    await screen.findByRole('progressbar', { name: 'Downloading the model: Gemma 4 E4B' })
    expect(named(f, 'localModelDownload').map((c) => c.args)).toEqual(['gemma-4-e4b', 'gemma-4-e4b'])
    expect(named(f, 'useBuiltInModel')).toHaveLength(0)
  })

  it('uses the model a download it started ends with, and closes', async () => {
    const f = show('guide')
    await click(GET)
    await screen.findByRole('progressbar', { name: 'Downloading the AI engine' })
    expect(named(f, 'closeRunnerGuide')).toHaveLength(0)
    act(() => f.setLocalModel({ selected: pinned(), downloaded: { id: 'gemma-4-e4b', label: 'Gemma 4 E4B', bytes: 5.1 * GIB }, phase: { state: 'ready' } }))
    await waitFor(() => expect(named(f, 'closeRunnerGuide')).toHaveLength(1), poll)
    expect(named(f, 'useBuiltInModel')).toHaveLength(1)
  })

  it('does not use by itself a download it did not start', async () => {
    const f = show('guide', { state: 'installing' })
    await screen.findByRole('progressbar', { name: 'Downloading the model' })
    act(() => f.setLocalModel({ selected: pinned(), phase: { state: 'ready' } }))
    await (await card()).findByText('Ready', {}, poll)
    expect(named(f, 'useBuiltInModel')).toHaveLength(0)
    expect(named(f, 'closeRunnerGuide')).toHaveLength(0)
  })

  it('continues a paused download', async () => {
    const f = show('guide', {
      before: (f) => f.setLocalModel({ paused: { id: 'gemma-4-e4b', label: 'Gemma 4 E4B', received: 1 * GIB, total: 5.1 * GIB, kind: 'pinned' } }),
    })
    await screen.findByText('The download of Gemma 4 E4B stopped at 1.1 GB of 5.5 GB. Continuing picks up where it stopped.')
    expect(screen.queryByRole('button', { name: GET })).toBeNull()
    await click('Continue')
    await waitFor(() => expect(named(f, 'localModelDownload').map((c) => c.args)).toEqual(['gemma-4-e4b']))
    await screen.findByRole('progressbar', { name: 'Downloading the model: Gemma 4 E4B' })
  })

  it('offers the model once it is here, and uses it with one press', async () => {
    const f = show('guide', { state: 'ready' })
    const c = await card()
    await c.findByText('Gemma 4 E4B · 5.5 GB')
    expect(c.getByText('Ready')).toBeTruthy()
    fireEvent.click(c.getByRole('button', { name: 'Use this' }))
    await waitFor(() => expect(named(f, 'closeRunnerGuide')).toHaveLength(1))
    expect(named(f, 'useBuiltInModel')).toHaveLength(1)
    expect(named(f, 'localModelDownload')).toHaveLength(0)
  })

  it('says Running while it serves', async () => {
    show('guide', { state: 'running' })
    await (await card()).findByText('Running')
  })

  it('uses a model downloaded earlier without a new download', async () => {
    const f = show('guide', { before: (f) => f.setLocalModel({ downloaded: { id: 'gemma-4-e4b', label: 'Gemma 4 E4B', bytes: 5.1 * GIB } }) })
    await click('Use the downloaded model')
    await waitFor(() => expect(named(f, 'closeRunnerGuide')).toHaveLength(1))
    expect(named(f, 'localModelUse').map((c) => c.args)).toEqual(['gemma-4-e4b'])
    expect(named(f, 'useBuiltInModel')).toHaveLength(1)
    expect(named(f, 'localModelDownload')).toHaveLength(0)
  })

  it('says a chosen model’s file is gone, and offers the download again', async () => {
    show('guide', { before: (f) => f.setLocalModel({ selected: pinned({ missing: true }) }) })
    await screen.findByText(/The model chosen before \(Gemma 4 E4B\) is gone/)
    expect(screen.getByRole('button', { name: GET })).toBeTruthy()
  })

  it('says what failed and keeps the download', async () => {
    show('guide', { before: (f) => f.setLocalModel({ phase: { state: 'failed', message: 'The engine could not start.' } }) })
    await screen.findByText('The engine could not start.')
    expect(screen.getByRole('button', { name: GET })).toBeTruthy()
  })

  it('says why on a computer that cannot run it: the Rust reason in Korean, a plain sentence in English', async () => {
    const unsupported = (f: Fake) => f.setLocalModel({ supported: false, reason: '이 컴퓨터는 Intel Mac 입니다.', phase: { state: 'unsupported' } })
    show('guide', { lang: 'ko', before: unsupported })
    await screen.findByText('이 컴퓨터에서는 쓸 수 없습니다')
    expect(screen.getByText('이 컴퓨터는 Intel Mac 입니다.')).toBeTruthy()
    expect(screen.getByText('아래의 다른 방법을 쓰십시오.')).toBeTruthy()
    expect(screen.queryByRole('button', { name: /내장 모델 받기/ })).toBeNull()
    document.body.innerHTML = ''

    show('guide', { before: unsupported })
    await screen.findByText('Not available on this computer')
    expect(screen.getByText('The built-in model runs on Apple Silicon Macs and on Windows x64 PCs.')).toBeTruthy()
    expect(screen.queryByText(/Intel Mac/)).toBeNull()
    expect(screen.queryByRole('button', { name: /Get the built-in model/ })).toBeNull()
  })

  it('says plainly when this computer has too little memory', async () => {
    show('guide', {
      before: (f) =>
        f.setLocalModel({
          ramBytes: 4 * GIB,
          models: [
            { id: 'a', label: 'A', bytes: 3.1 * GIB, minRamBytes: 8 * GIB, fits: false, recommended: false, license: 'MIT', page: 'https://huggingface.co/x/a' },
            { id: 'b', label: 'B', bytes: 5.1 * GIB, minRamBytes: 16 * GIB, fits: false, recommended: false, license: 'MIT', page: 'https://huggingface.co/x/b' },
          ],
        }),
    })
    await screen.findByText('This computer’s memory (4 GB) is too little to run the built-in model. The smallest one needs 8 GB.')
    expect(screen.getByText('Use one of the other ways below.')).toBeTruthy()
    expect(screen.queryByRole('button', { name: /Get the built-in model/ })).toBeNull()
  })

  it('keeps the rest of the window working when its status cannot be read', async () => {
    const f = createFakeApi({ lang: 'en', state: 'no-runner', stepMs: 0 })
    f.setup.offers = [{ key: 'server:ollama', kind: 'server', name: 'Ollama', models: 1, modelNames: ['llama3'], needsKey: false, usedBefore: false }]
    const localModelStatus = async (): Promise<LocalModelStatus> => {
      throw { code: 'FAILED', message: 'x' }
    }
    render(<App api={{ ...f.api, localModelStatus }} lang="en" screen="guide" />)
    await (await card()).findByText('Could not finish')
    await click('Use this')
    await waitFor(() => expect(named(f, 'useFound').map((c) => c.args)).toEqual(['server:ollama']))
  })

  it('keeps other presses off while one runs', async () => {
    const f = show('guide', { before: (f) => vi.spyOn(f.api.agent, 'probeRunners').mockResolvedValue([ollama]) })
    let answer: (v: LocalModelStatus) => void = () => {}
    vi.spyOn(f.api, 'localModelDownload').mockImplementation(() => new Promise((done) => (answer = done)))
    await click(GET)
    await waitFor(() => expect(off('Use this')).toBe(true))
    expect(off(GET)).toBe(true)
    await act(async () => answer(await f.api.localModelStatus()))
    await waitFor(() => expect(off('Use this')).toBe(false))
  })

  it('reads in Korean while it downloads', async () => {
    const f = show('guide', { lang: 'ko' })
    await screen.findByRole('heading', { name: '내 컴퓨터에서만 돌리기' })
    await screen.findByText(/이 컴퓨터의 램\(RAM\)이 16 GB 라서/)
    await click('내장 모델 받기 · 5.5 GB')
    await screen.findByRole('progressbar', { name: 'AI 엔진을 받는 중' })
    act(() => f.setLocalModel({ phase: { state: 'downloading', what: 'model', received: 2 * GIB, total: 5.1 * GIB } }))
    await screen.findByRole('progressbar', { name: 'AI 모델을 받는 중: Gemma 4 E4B' }, poll)
    await click('일시중지')
    await screen.findByText('Gemma 4 E4B 받기를 2.1 GB / 5.5 GB 에서 멈췄습니다. 이어서 받으면 받던 곳부터 이어집니다.')
    expect(screen.getByRole('button', { name: '이어서 받기' })).toBeTruthy()
  })

  it('reads in Korean once the model is here', async () => {
    show('guide', { state: 'ready', lang: 'ko' })
    const heading = await screen.findByRole('heading', { name: '내 컴퓨터에서만 돌리기' })
    const c = within(heading.closest('.stack') as HTMLElement)
    await c.findByText('준비됨')
    expect(c.getByRole('button', { name: '이것 쓰기' })).toBeTruthy()
  })

  it('estimates time left only from five seconds of the rate it has had', () => {
    const at = 1_000_000
    expect(minutesLeft({ what: 'model', at, done: 0 }, { what: 'model', at: at + 4000, done: 4e7, total: 3e9 })).toBeNull()
    // 10 MB/s for 10 s; 2.9 GB left: about five minutes.
    expect(minutesLeft({ what: 'model', at, done: 0 }, { what: 'model', at: at + 10_000, done: 1e8, total: 3e9 })).toBe(5)
    expect(minutesLeft({ what: 'engine', at, done: 0 }, { what: 'model', at: at + 10_000, done: 1e8, total: 3e9 })).toBeNull()
  })
})

describe('the settings window', () => {
  it('opens the guide window again', async () => {
    const f = show('settings', { state: 'ready' })
    await click('AI agents')
    await screen.findByRole('heading', { name: 'Setting up an AI agent' })
    await click('Set up an AI agent…')
    await waitFor(() => expect(named(f, 'openWindow').map((c) => c.args)).toContainEqual({ window: 'guide' }))
  })

  it('reads in Korean', async () => {
    show('settings', { state: 'ready', lang: 'ko' })
    await click('AI 에이전트')
    await screen.findByRole('heading', { name: 'AI 에이전트 준비' })
    expect(screen.getByRole('button', { name: 'AI 에이전트 준비하기…' })).toBeTruthy()
  })
})

it('binds the guide window’s commands with their argument shapes', async () => {
  const f = createFakeApi()
  const ipc = vi.fn<Invoke>().mockResolvedValue(undefined)
  const api = createTauriApi(f.api.agent, f.api, ipc as Invoke)
  await api.setupStatus()
  await api.useFound('cli:claude')
  await api.useBuiltInModel()
  await api.openInstallPage('claude-code')
  await api.closeRunnerGuide()
  expect(ipc.mock.calls).toEqual([
    ['setup_status'],
    ['setup_use_found', { key: 'cli:claude' }],
    ['setup_use_built_in'],
    ['setup_open_install_page', { page: 'claude-code' }],
    ['runner_guide_close'],
  ])
})
