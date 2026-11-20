import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { App } from '../../src/base/App'
import { createFakeApi } from '../../src/base/platform/fake'
import type { ConfirmView } from '../../src/base/platform/api'
const question: ConfirmView = {
  id: 45,
  deploymentId: 'https://origin.example',
  summary: '<img src=x onerror=alert(1)>',
  detail:
    'Conversation\tconv_123\nFolder\twork/example  with  spaces\nMode\tbypassPermissions\n\nTool\t<script>bad()</script>\n  trailing  ',
  isElevation: true,
}
function show() {
  const f = createFakeApi({ lang: 'en' })
  f.replaceQuestion(question)
  return f
}
describe('native confirmation binding', () => {
  it('renders every app-supplied character as plain text', async () => {
    const f = show()
    const { container } = render(<App api={f.api} lang="en" screen="confirm" />)
    expect((await screen.findByTestId('confirm-detail')).textContent).toBe(question.detail)
    expect(screen.getByRole('heading').textContent).toBe(question.summary)
    expect(screen.getByTestId('confirm-origin').textContent).toBe(question.deploymentId)
    expect(container.querySelector('img, script, iframe')).toBeNull()
    expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Deny' }))
  })
  it('binds an allow to the shown id and locks duplicate clicks', async () => {
    const f = show()
    let finish!: () => void
    const answer = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          finish = resolve
        }),
    )
    render(<App api={{ ...f.api, confirmAnswer: answer }} lang="en" screen="confirm" />)
    const allow = await screen.findByRole('button', { name: 'Allow' })
    await screen.findByTestId('confirm-detail')
    fireEvent.click(allow)
    fireEvent.click(allow)
    fireEvent.click(screen.getByRole('button', { name: 'Deny' }))
    expect(answer.mock.calls).toEqual([[45, true]])
    await act(async () => finish())
    await screen.findByText('This question is closed')
  })
  it('never answers a replacement question even if Rust changes its pending slot', async () => {
    const f = show()
    const pending = vi.fn(f.api.confirmPending)
    const answer = vi.fn(f.api.confirmAnswer)
    render(<App api={{ ...f.api, confirmPending: pending, confirmAnswer: answer }} lang="en" screen="confirm" />)
    await screen.findByTestId('confirm-detail')
    f.replaceQuestion({ ...question, id: 99 })
    fireEvent.click(screen.getByRole('button', { name: 'Allow' }))
    await waitFor(() => expect(answer).toHaveBeenCalledWith(45, true))
    expect((await f.api.confirmPending())?.id).toBe(99)
    expect(pending).toHaveBeenCalledTimes(1)
    expect(f.calls).not.toContainEqual({ name: 'confirmAnswer', args: { id: 99, approved: true } })
  })
  it('never listens for the close request, which would keep the native window from closing', () => {
    // Tauri prevents the close whenever a page listens to it, and the confirm window may not
    // destroy itself. Rust's deny_if_current refuses on close.
    const sources = ['src/base/platform/tauri.ts', 'src/base/screens/Confirm.tsx', 'src/base/mount.tsx'].map((p) =>
      readFileSync(resolve(import.meta.dirname, '../..', p), 'utf8'),
    )
    for (const source of sources) expect(source).not.toMatch(/onCloseRequested|close-requested|CLOSE_REQUESTED/)
  })
  it('Escape refuses the displayed question', async () => {
    const f = show()
    render(<App api={f.api} lang="en" screen="confirm" />)
    await screen.findByTestId('confirm-detail')
    fireEvent.keyDown(screen.getByRole('button', { name: 'Deny' }), { key: 'Escape' })
    await waitFor(() => expect(f.calls).toContainEqual({ name: 'confirmAnswer', args: { id: 45, approved: false } }))
  })
  it('keeps the same question when an answer fails', async () => {
    const f = show()
    const answer = vi.fn().mockRejectedValueOnce(new Error('offline')).mockResolvedValueOnce(undefined)
    render(<App api={{ ...f.api, confirmAnswer: answer }} lang="en" screen="confirm" />)
    await screen.findByTestId('confirm-detail')
    fireEvent.click(screen.getByRole('button', { name: 'Allow' }))
    await screen.findByRole('alert')
    expect(screen.getByTestId('confirm-detail').textContent).toBe(question.detail)
    fireEvent.click(screen.getByRole('button', { name: 'Deny' }))
    await screen.findByText('This question is closed')
    expect(answer.mock.calls).toEqual([
      [45, true],
      [45, false],
    ])
  })
  it.each(['empty', 'error'] as const)('cannot approve an %s question', async (state) => {
    const f = createFakeApi({ state })
    render(<App api={f.api} lang="en" screen="confirm" />)
    await waitFor(() => expect(screen.queryByText('Loading…')).toBeNull())
    const allow = screen.getByRole('button', { name: 'Allow' }) as HTMLButtonElement
    expect(allow.getAttribute('aria-disabled')).toBe('true')
    fireEvent.click(allow)
    expect(f.calls.some((c) => c.name === 'confirmAnswer')).toBe(false)
  })
  it('refuses an id that JavaScript cannot return exactly', async () => {
    const f = show()
    f.replaceQuestion({ ...question, id: Number.MAX_SAFE_INTEGER + 1 })
    render(<App api={f.api} lang="en" screen="confirm" />)
    await screen.findByRole('alert')
    expect(screen.queryByTestId('confirm-detail')).toBeNull()
    expect(screen.getByRole('button', { name: 'Allow' }).getAttribute('aria-disabled')).toBe('true')
  })
})
