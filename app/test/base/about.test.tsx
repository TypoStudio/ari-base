import { fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'
import licenseOriginal from '../../../LICENSE?raw'
import licenseKorean from '../../../LICENSE.ko.md?raw'
import termsOriginal from '../../../TERMS.md?raw'
import termsKorean from '../../../TERMS.ko.md?raw'
import { App } from '../../src/base/App'
import { createFakeApi } from '../../src/base/platform/fake'

const licenseText = `${licenseKorean}\n---\n${licenseOriginal}`
const termsText = `${termsKorean}\n---\n${termsOriginal}`
const brand = __BRAND__
const setBrand = (patch: Partial<typeof brand>) => {
  ;(globalThis as { __BRAND__?: unknown }).__BRAND__ = { ...brand, ...patch }
}
afterEach(() => setBrand({}))
const open = () => {
  const f = createFakeApi({ lang: 'en', state: 'empty', stepMs: 0 })
  render(<App api={f.api} lang="en" screen="settings" />)
  return f
}
const about = async () => within((await screen.findByText('About')).closest('.stack') as HTMLElement)

describe('settings About block', () => {
  it('shows the product name, version and copyright from the brand', async () => {
    open()
    const card = await about()
    await card.findByText(new RegExp(`${brand.productName} · Version 0\\.0\\.0`))
    expect(card.getByText(brand.copyright)).toBeTruthy()
  })
  it.each([
    ['Terms of use', termsText],
    ['License', licenseText],
  ])('opens %s with its text', async (name, text) => {
    open()
    fireEvent.click((await about()).getByRole('button', { name }))
    const dialog = within(await screen.findByRole('dialog'))
    // The dialog re-wraps the file's lines; every word is still there, in order.
    const words = (s: string) => s.split(/\s+/).filter(Boolean).join(' ')
    expect(dialog.getByText((_, el) => el?.tagName === 'PRE' && words(el.textContent ?? '') === words(text))).toBeTruthy()
    // A section title keeps its own line; it is not joined to the paragraph under it.
    if (name === 'Terms of use') expect(dialog.getByText((_, el) => el?.tagName === 'PRE' && /^1\. What this app does$/m.test(el.textContent ?? ''))).toBeTruthy()
    fireEvent.click(dialog.getByRole('button', { name: 'Close' }))
    expect(screen.queryByRole('dialog')).toBeNull()
  })
  it('opens the repository link, and has none when the brand has no address', async () => {
    const f = open()
    fireEvent.click((await about()).getByRole('button', { name: 'GitHub' }))
    expect(f.calls).toContainEqual({ name: 'openLink', args: brand.repoUrl })
    document.body.innerHTML = ''
    setBrand({ repoUrl: null })
    open()
    await about()
    expect(screen.queryByRole('button', { name: 'GitHub' })).toBeNull()
  })
})
