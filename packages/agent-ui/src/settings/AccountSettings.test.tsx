// The account rows with P4's account fields (README §3.2 러너): billing only when the app said it,
// the tools label, and the badge for a runner that runs without asking.
import { describe, expect, it, vi } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { renderUi } from '../../test/render'
import { toAccountView } from '../adapter/viewModels'
import { AccountSettings } from './AccountSettings'

describe('AccountSettings', () => {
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
    expect(screen.getByText(/도구 없음/)).toBeTruthy()
    expect(screen.getByText('묻지 않고 실행')).toBeTruthy()
    expect(screen.queryByText('로컬')).toBeNull()
    expect(document.body.textContent).not.toContain('billing.undefined')
  })
})

// `setWorkspaceDefaults`: an absent field is left as stored, `''` clears it. The edit dialog must
// say which one it means — a host passes the patch on as it is.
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
    const box = within(screen.getByRole('dialog')).getByRole('combobox', { name: '기본 계정' })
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
      await pick('기본 계정')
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
