// The account rows with P4's account fields (README §3.2 러너): billing only when the app said it,
// the tools label, and the badge for a runner that runs without asking.
import { describe, expect, it, vi } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { renderUi } from '../../test/render'
import { toAccountView } from '../adapter/viewModels'
import { AccountSettings } from './AccountSettings'

describe('AccountSettings', () => {
  it('sets a default from the agent list', () => {
    const choose = vi.fn()
    renderUi(<AccountSettings roleDefaults={{}} accounts={[
      { id: 'a', kind: 'cli', provider: 'claude', label: 'Agent A', models: [] },
      { id: 'b', kind: 'http', provider: 'ollama', label: 'Agent B', models: [] },
    ]} defaultAccountId="a" onDefaultAccountChange={choose} />)
    expect(within(screen.getByText('Agent A').closest('li')!).getByText('기본 에이전트')).toBeTruthy()
    // "Make default" is an entry of the row's overflow menu.
    fireEvent.click(within(screen.getByText('Agent B').closest('li')!).getByRole('button', { name: '더보기' }))
    fireEvent.click(screen.getByRole('menuitem', { name: '기본으로 설정' }))
    expect(choose).toHaveBeenCalledWith('b')
    expect(screen.queryByText('역할별 기본값')).toBeNull()
  })
  it('shows the model button and test beside the row, the rest in the overflow menu, and confirms removal', () => {
    const remove = vi.fn()
    renderUi(<AccountSettings roleDefaults={{}} accounts={[{ id: 'r', kind: 'cli', provider: 'claude', label: 'Work', models: [], billing: 'subscription', protocol: 'stream-json' }]} onEditModels={vi.fn()} onTestAccount={vi.fn()} onEditName={vi.fn()} onEditEnv={vi.fn()} onSignIn={vi.fn()} onRemoveAccount={remove} />)
    const item = screen.getAllByText('Work')[0]!.closest('li')!
    expect(within(item).getAllByRole('button').map((b) => b.textContent || b.getAttribute('aria-label'))).toEqual(['모델 · 사고모드 · 권한', '테스트', '더보기'])
    fireEvent.click(within(item).getByRole('button', { name: '더보기' }))
    expect(screen.getAllByRole('menuitem').map((m) => m.textContent)).toEqual(['이름 변경', '환경변수 편집', '다시 로그인', '제거'])
    fireEvent.click(screen.getByRole('menuitem', { name: '제거' }))
    expect(remove).not.toHaveBeenCalled()
    fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: '제거' }))
    expect(remove).toHaveBeenCalledWith('r')
  })
  it('draws the projection’s account fields, and no billing badge for an app that does not say', () => {
    renderUi(
      <AccountSettings
        roleDefaults={{}}
        accounts={[
          toAccountView({ kind: 'cli', id: 'rnr_a', type: 'aider', name: '에이더', binary: '', argsTemplate: [], stdinMode: 'stdin', models: [], cwdRequired: true, billing: 'metered', tools: 'none', oneshot: 'unrestricted' }),
          toAccountView({ kind: 'http', id: 'rnr_b', type: 'ollama', name: '올라마', baseUrl: '', models: [] }),
        ]}
      />,
    )
    expect(screen.getAllByText('에이더').length).toBeGreaterThan(0)
    expect(screen.getAllByText('종량').length).toBeGreaterThan(0)
    expect(screen.getByText(/대화만 가능/)).toBeTruthy()
    expect(screen.getByText('묻지 않고 실행')).toBeTruthy()
    expect(screen.queryByText('로컬')).toBeNull()
    expect(document.body.textContent).not.toContain('billing.undefined')
    expect(screen.queryByText('질문이 이 컴퓨터의 다른 사용자에게 보임')).toBeNull()
  })

  it('lists the models by the names a person is shown, and counts the ones past six', () => {
    const models = ['hf-bartowski-qwen4-35b-a3b-gguf-b82f26f2', 'plain-model', 'c', 'd', 'e', 'f', 'g', 'h']
    renderUi(
      <AccountSettings
        roleDefaults={{}}
        accounts={[toAccountView({ kind: 'http', id: 'rnr_l', type: 'openai-compat', name: '내장 모델', baseUrl: '', models, modelLabels: { 'hf-bartowski-qwen4-35b-a3b-gguf-b82f26f2': 'Qwen4-35B-A3B' } })]}
      />,
    )
    const list = within(screen.getByRole('list', { name: '모델 8개' }))
    expect(list.getByText('Qwen4-35B-A3B')).toBeTruthy()
    expect(list.getByText('plain-model')).toBeTruthy()
    expect(list.queryByText('g')).toBeNull()
    expect(list.getByText('외 2개')).toBeTruthy()
    expect(document.body.textContent).not.toContain('hf-bartowski')
  })

  it('says when a runner’s prompt is an argument other users of the computer can read (S-36)', () => {
    renderUi(
      <AccountSettings
        roleDefaults={{}}
        accounts={[
          toAccountView({ kind: 'cli', id: 'rnr_c', type: 'cursor-agent', name: '커서', binary: '', argsTemplate: [], stdinMode: 'stdin', models: [], cwdRequired: true, oneshot: 'unrestricted', promptInArgv: true }),
        ]}
      />,
    )
    expect(screen.getByText('질문이 이 컴퓨터의 다른 사용자에게 보임')).toBeTruthy()
  })

  it('offers the tools switch only on an HTTP account whose tools are opt-in, showing its state', () => {
    const onToolsChange = vi.fn()
    const http = (id: string, type: string, name: string, tools: 'always' | 'per-model' | 'opt-in' | 'none') =>
      toAccountView({ kind: 'http', id, type, name, baseUrl: '', models: [], tools } as Parameters<typeof toAccountView>[0])
    renderUi(
      <AccountSettings
        roleDefaults={{}}
        accounts={[
          http('rnr_off', 'openai-compat', '꺼진 프록시', 'none'),
          http('rnr_on', 'anthropic', '켜진 프록시', 'opt-in'),
          http('rnr_api', 'anthropic', 'API', 'always'),
          http('rnr_ollama', 'ollama', '올라마', 'per-model'),
          toAccountView({ kind: 'cli', id: 'rnr_cli', type: 'aider', name: '에이더', binary: '', argsTemplate: [], stdinMode: 'stdin', models: [], cwdRequired: true, tools: 'none' }),
        ]}
        onToolsChange={onToolsChange}
      />,
    )
    const switches = screen.getAllByRole('switch', { name: '앱 도구 사용' }) as HTMLInputElement[]
    expect(switches).toHaveLength(2)
    expect(switches.map((s) => s.checked)).toEqual([false, true])
    expect(screen.getAllByText(/쓰기는 먼저 승인해야 합니다/)).toHaveLength(2)
    fireEvent.click(switches[0]!)
    expect(onToolsChange).toHaveBeenCalledWith('rnr_off', true)
    fireEvent.click(switches[1]!)
    expect(onToolsChange).toHaveBeenCalledWith('rnr_on', false)
  })
})

// `setWorkspaceDefaults`: an absent field is left as stored, `''` clears it. The edit dialog must
// say which one it means — a host passes the patch on as it is.
describe('subscription limits', () => {
  const account = { id: 'sub', provider: 'codex', kind: 'cli' as const, label: 'Subscription', models: [], billing: 'subscription' as const }
  it('shows only provider-reported limits and reset time instead of token and cost totals', () => {
    const reset = Date.UTC(2026, 10, 21, 12)
    renderUi(<AccountSettings roleDefaults={{}} accounts={[{ ...account, usage: { inputTokens: 100, outputTokens: 200, costMicros: 500 }, quota: { updatedAt: reset, windows: [{ label: '5h', usedPercent: 25, resetsAt: reset }, { label: '7d', usedPercent: 125, remainingPercent: 0 }] } }]} />)
    expect(screen.getByText(/^사용 한도 ·/).textContent).toContain(new Date(reset).toLocaleString('ko', { dateStyle: 'medium', timeStyle: 'short' }))
    expect(screen.getByText(/5h · 25% 사용/).textContent).toContain(new Date(reset).toLocaleString('ko', { dateStyle: 'medium', timeStyle: 'short' }))
    expect(screen.getByText(/7d · 125% 사용 · 0% 남음/)).toBeTruthy()
    expect(screen.getAllByRole('progressbar').map((bar) => bar.getAttribute('value'))).toEqual(['25', '100'])
    expect(document.body.textContent).not.toContain('100 ·')
    expect(document.body.textContent).not.toContain('비용')
  })
  it('shows unknown rather than zero when no valid provider data is available', () => {
    renderUi(<AccountSettings roleDefaults={{}} accounts={[{ ...account, quota: { windows: [{ label: '5h', usedPercent: NaN }] } }]} />)
    expect(screen.queryByText(/사용 한도/)).toBeNull()
    expect(screen.queryByRole('progressbar')).toBeNull()
  })
})

describe('the work folder dialog', () => {
  const accounts = [
    toAccountView({ kind: 'http', id: 'rnr_a', type: 'ollama', name: '계정 A', baseUrl: '', models: ['m1'] }),
    toAccountView({ kind: 'http', id: 'rnr_b', type: 'ollama', name: '계정 B', baseUrl: '', models: ['b1'] }),
  ]
  async function save(folder: Record<string, unknown>, edit: () => Promise<void> | void) {
    const onFolderChange = vi.fn()
    renderUi(
      <AccountSettings
        roleDefaults={{}}
        accounts={accounts}
        folders={[{ id: 'wks_1', key: 'repo', label: 'repo', hasRoot: true, ...folder }]}
        onFolderChange={onFolderChange}
      />,
    )
    fireEvent.click(screen.getByRole('button', { name: '편집' }))
    await screen.findByRole('dialog')
    await edit()
    fireEvent.click(screen.getByRole('button', { name: '저장' }))
    await waitFor(() => expect(onFolderChange).toHaveBeenCalled())
    return onFolderChange.mock.calls[0]![1] as Record<string, unknown>
  }

  /** Picks an option of the dialog's account selector. */
  async function pick(option: string) {
    const box = within(screen.getByRole('dialog')).getByRole('combobox', { name: '기본 AI 에이전트' })
    fireEvent.click(box)
    await waitFor(() => expect(box.getAttribute('aria-expanded')).toBe('true'))
    const list = document.getElementById(box.getAttribute('aria-controls')!)!
    fireEvent.click(within(list).getByRole('option', { name: option }))
  }

  it('emptying the instructions box and saving sends a clear, not "leave as stored"', async () => {
    const patch = await save({ extraPrompt: '항상 영어로 답하라' }, async () => {
      fireEvent.change(await screen.findByDisplayValue('항상 영어로 답하라'), { target: { value: '' } })
    })
    expect(patch.extraPrompt).toBe('')
  })

  it('choosing the default account clears the stored account, model and effort', async () => {
    const patch = await save({ defaultAccountId: 'rnr_a', defaultModel: 'm1' }, async () => {
      await pick('기본 AI 에이전트')
    })
    expect(patch).toMatchObject({ defaultAccountId: '', defaultModel: '', defaultEffort: '' })
  })

  it('moving to another account clears the old account’s model', async () => {
    const patch = await save({ defaultAccountId: 'rnr_a', defaultModel: 'm1' }, async () => {
      await pick('계정 B')
    })
    expect(patch).toMatchObject({ defaultAccountId: 'rnr_b', defaultModel: '' })
  })

  it('leaves instructions it was not shown, and the user did not touch, as stored', async () => {
    const patch = await save({ defaultAccountId: 'rnr_a' }, () => {})
    expect(patch).not.toHaveProperty('extraPrompt')
  })
})
