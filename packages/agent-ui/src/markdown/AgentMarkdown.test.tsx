// S-07: hostile Markdown must not navigate the webview, reach non-web schemes, load remote images
// without a click, or mint element ids in the page.
import { describe, expect, test, vi } from 'vitest'
import { fireEvent, screen } from '@testing-library/react'
import { renderUi } from '../../test/render'
import { AgentMarkdown } from './AgentMarkdown'
import { imageDecision, safeLinkHref } from './urlPolicy'

const ORIGIN = 'http://127.0.0.1:24123'

describe('safeLinkHref', () => {
  test.each([
    ['https://example.com/a?b=1', 'https://example.com/a?b=1'],
    ['HTTP://Example.com', 'http://example.com/'],
  ])('opens %s', (href, out) => expect(safeLinkHref(href)).toBe(out))

  test.each([
    'file:///etc/passwd',
    'vscode://file/x',
    'tauri://localhost/settings',
    'javascript:alert(1)',
    'data:text/html,<script>alert(1)</script>',
    'mailto:a@b.c',
    '/admin',
    '#top',
    '//evil.example/x',
    'https://user:pw@example.com/',
    'https://',
  ])('refuses %s', (href) => expect(safeLinkHref(href)).toBeNull())
})

describe('imageDecision', () => {
  const ATT = 'https://files.example'
  const ctx = { origin: ORIGIN, isAttachmentUrl: (u: URL) => `${u.protocol}//${u.host}` === ATT && u.pathname.startsWith('/att/') }
  test('same origin, blob: and attachment URLs draw directly', () => {
    expect(imageDecision('/img/a.png', ctx)).toEqual({ load: 'direct', src: `${ORIGIN}/img/a.png` })
    expect(imageDecision(`${ORIGIN}/x.png`, ctx).load).toBe('direct')
    expect(imageDecision('blob:http://127.0.0.1:24123/1234', ctx).load).toBe('direct')
    expect(imageDecision(`${ATT}/att/7`, ctx).load).toBe('direct')
  })
  test('the bundled screens\' custom scheme counts as same origin (its URL.origin is "null")', () => {
    const tauri = { origin: 'tauri://localhost' }
    expect(imageDecision('/a.png', tauri)).toEqual({ load: 'direct', src: 'tauri://localhost/a.png' })
    expect(imageDecision('tauri://other/a.png', tauri).load).toBe('never')
  })
  test('the attachment check sees a parsed URL, so a look-alike host is not an attachment', () => {
    expect(imageDecision('https://files.example.evil.example/att/7', ctx).load).toBe('click')
    // A host saying yes to anything still cannot open file: or data:.
    const yes = { origin: ORIGIN, isAttachmentUrl: () => true }
    expect(imageDecision('file:///etc/passwd', yes).load).toBe('never')
    expect(imageDecision('data:image/png;base64,AAAA', yes).load).toBe('never')
  })
  test('another origin waits for a click; protocol-relative is another origin', () => {
    expect(imageDecision('https://attacker.example/p.png?leak=1', ctx)).toEqual({ load: 'click', src: 'https://attacker.example/p.png?leak=1', host: 'attacker.example' })
    expect(imageDecision('//attacker.example/p.png', ctx).load).toBe('click')
    expect(imageDecision('http://127.0.0.1:9999/p.png', ctx).load).toBe('click')
  })
  test('other schemes never load', () => {
    expect(imageDecision('file:///etc/passwd', ctx).load).toBe('never')
    expect(imageDecision('tauri://localhost/a.png', ctx).load).toBe('never')
  })
})

describe('AgentMarkdown with hostile input', () => {
  test('a click allows that image only: a new remote src in the same place waits for its own click', () => {
    const { container, rerender } = renderUi(<AgentMarkdown>{'![a](https://one.example/a.png)'}</AgentMarkdown>, { policy: { origin: ORIGIN } })
    fireEvent.click(screen.getByRole('button', { name: '불러오기' }))
    expect(container.querySelector('img')?.getAttribute('src')).toBe('https://one.example/a.png')
    rerender(<AgentMarkdown>{'![a](https://two.example/b.png)'}</AgentMarkdown>)
    expect(container.querySelector('img')).toBeNull()
    expect(screen.getByTestId('image-gate').textContent).toContain('two.example')
  })

  test('links cannot be dragged out or opened from the context menu', () => {
    renderUi(<AgentMarkdown>{'[web](https://example.com/)'}</AgentMarkdown>, { policy: { origin: ORIGIN } })
    const a = screen.getByText('web').closest('a')!
    expect(a.getAttribute('draggable')).toBe('false')
    const menu = new MouseEvent('contextmenu', { bubbles: true, cancelable: true })
    a.dispatchEvent(menu)
    expect(menu.defaultPrevented).toBe(true)
  })

  const hostile = [
    '# root',
    '',
    '[web](https://example.com/report) [file](file:///etc/passwd) [app](tauri://localhost/x) [rel](/admin) [js](javascript:alert(1))',
    '',
    'bare https://example.org/path',
    '',
    '![pixel](https://attacker.example/p.png?leak=secret)',
    '',
    '![own](/own.png)',
    '',
    '<img src="https://attacker.example/raw.png"><script>window.__pwned = 1</script>',
  ].join('\n')

  test('only http(s) links are anchors, and a click goes to the host instead of navigating', () => {
    const onOpenLink = vi.fn()
    const { container } = renderUi(<AgentMarkdown>{hostile}</AgentMarkdown>, { policy: { onOpenLink, origin: ORIGIN } })
    const hrefs = Array.from(container.querySelectorAll('a')).map((a) => a.getAttribute('href'))
    expect(hrefs.every((h) => /^https?:\/\//.test(h ?? ''))).toBe(true)
    expect(hrefs).toContain('https://example.com/report')
    expect(hrefs).toContain('https://example.org/path')
    for (const text of ['file', 'app', 'rel']) expect(screen.getByText(text).closest('a')).toBeNull()
    expect(container.querySelector('a[href^="javascript"], a[href^="file"], a[href^="tauri"]')).toBeNull()

    const link = screen.getByText('web')
    const click = new MouseEvent('click', { bubbles: true, cancelable: true })
    link.dispatchEvent(click)
    expect(click.defaultPrevented).toBe(true)
    expect(onOpenLink).toHaveBeenCalledWith('https://example.com/report')
    // Middle click: still no navigation, still the host's opener.
    const aux = new MouseEvent('auxclick', { bubbles: true, cancelable: true, button: 1 })
    link.dispatchEvent(aux)
    expect(aux.defaultPrevented).toBe(true)
    expect(onOpenLink).toHaveBeenCalledTimes(2)
  })

  test('a remote image is a placeholder until clicked; a same-origin one draws', () => {
    const { container } = renderUi(<AgentMarkdown>{hostile}</AgentMarkdown>, { policy: { origin: ORIGIN } })
    const srcs = () => Array.from(container.querySelectorAll('img')).map((i) => i.getAttribute('src'))
    expect(srcs()).toEqual([`${ORIGIN}/own.png`])
    expect(screen.getByTestId('image-gate').textContent).toContain('attacker.example')
    fireEvent.click(screen.getByRole('button', { name: '불러오기' }))
    expect(srcs()).toContain('https://attacker.example/p.png?leak=secret')
  })

  test('raw HTML stays text and agent headings get no element id', () => {
    const { container } = renderUi(<AgentMarkdown>{hostile}</AgentMarkdown>, { policy: { origin: ORIGIN } })
    expect(container.querySelector('script, img[src*="raw.png"]')).toBeNull()
    expect(container.querySelector('h1')?.textContent).toBe('root')
    expect(container.querySelector('[id="root"]')).toBeNull()
    expect(Array.from(container.querySelectorAll('h1,h2,h3,h4,h5,h6')).some((h) => h.id)).toBe(false)
  })
})

test('pressing "load image" on a gated image inside a link loads the image without opening the link', () => {
  const onOpenLink = vi.fn()
  const { container } = renderUi(<AgentMarkdown>{'[![chart](https://evil.example/pixel.png)](https://phish.example/login)'}</AgentMarkdown>, {
    policy: { origin: ORIGIN, onOpenLink },
  })
  expect(container.querySelector('a [data-testid="image-gate"]')).not.toBeNull()
  fireEvent.click(screen.getByRole('button', { name: '불러오기' }))
  expect(container.querySelector('img')?.getAttribute('src')).toBe('https://evil.example/pixel.png')
  expect(onOpenLink).not.toHaveBeenCalled()
})
