// The account rows with P4's account fields (README §3.2 러너): billing only when the app said it,
// the tools label, and the badge for a runner that runs without asking.
import { describe, expect, it } from 'vitest'
import { screen } from '@testing-library/react'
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
