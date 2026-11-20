// Opened in an ordinary browser: no IPC, so no token and no agent. The agent-dependent parts give
// way to one "open this in the app" notice.
import { describe, expect, test, vi } from 'vitest'
import { screen } from '@testing-library/react'
import { createAppAgent } from '../../src/base/agent/app'
import { renderApp } from './helpers'

describe('in an ordinary browser (the real adapter, which finds no app IPC)', () => {
  test('the dashboard shows the notice instead of tiles and runners', async () => {
    const agent = createAppAgent()
    expect(agent.inApp).toBe(false)
    renderApp(agent)
    expect(screen.getByText('앱에서 여십시오')).toBeTruthy()
    expect(screen.getByText(new RegExp(`${__BRAND__.productName} 앱의 창에서`))).toBeTruthy()
    expect(screen.queryByRole('heading', { name: '러너' })).toBeNull()
    expect(screen.queryByRole('link', { name: /응답 필요/ })).toBeNull()
  })

  test.each(['/sessions', '/sessions?state=running', '/sessions/abc'])('%s shows the notice', (path) => {
    renderApp(createAppAgent(), path)
    expect(screen.getByText('앱에서 여십시오')).toBeTruthy()
    expect(screen.queryByTestId('session-list')).toBeNull()
  })

  test('English', () => {
    renderApp(createAppAgent(), '/', 'en')
    expect(screen.getByText('Open this in the app')).toBeTruthy()
  })
})

test('inside an app window the real adapter says so (its lists stay empty until the stores exist)', () => {
  vi.stubGlobal('__TAURI__', { core: { invoke: async () => null } })
  expect(createAppAgent().inApp).toBe(true)
  vi.stubGlobal('__TAURI__', undefined)
})
