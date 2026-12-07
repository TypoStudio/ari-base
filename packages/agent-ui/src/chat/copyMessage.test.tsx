// What the copy button puts on the clipboard as HTML: the message's structure, not the screen's.
import { expect, test, vi } from 'vitest'
import { renderUi } from '../../test/render'
import { AgentMarkdown } from '../markdown/AgentMarkdown'
import { copyMessage, renderedHtml } from './copyMessage'

const md = '# 제목\n줄1\n줄2\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```ts\nconst a = 1\nconst b = 2\n```\n\n- [x] 끝남\n- 하나\n\n> 인용\n\n[링크](https://example.com)'

test('rendered Markdown is copied as clean HTML: paragraphs, tables, plain code blocks, task boxes', () => {
  const { container } = renderUi(
    <div data-testid="body">
      <AgentMarkdown hardBreaks>{md}</AgentMarkdown>
    </div>,
  )
  const html = renderedHtml(container.querySelector('[data-testid="body"]')!)
  expect(html).not.toMatch(/class=|style=|id=|role=|<button|<svg|<template/)
  expect(html).toContain('<h1>제목</h1>')
  expect(html).toContain('<p>줄1<br>줄2</p>')
  expect(html).toContain('<th>a</th>')
  expect(html).toContain('<pre><code data-language="ts">const a = 1\nconst b = 2</code></pre>')
  expect(html).toMatch(/<li><input type="checkbox" disabled="" checked=""> .*끝남/)
  expect(html.match(/끝남/g)).toHaveLength(1)
  expect(html).toContain('<blockquote><p>인용</p></blockquote>')
  expect(html).toContain('<a href="https://example.com/"')
})

test('copying goes through the copy command first, with HTML and the Markdown as plain text', async () => {
  const data: Record<string, string> = {}
  const exec = vi.fn((cmd: string) => {
    const e = new Event('copy', { cancelable: true }) as Event & { clipboardData: unknown }
    e.clipboardData = { setData: (type: string, v: string) => void (data[type] = v) }
    document.dispatchEvent(e)
    return cmd === 'copy'
  })
  const had = Object.getOwnPropertyDescriptor(document, 'execCommand')
  Object.defineProperty(document, 'execCommand', { configurable: true, value: exec })
  try {
    const el = document.createElement('div')
    el.innerHTML = '<div role="paragraph" class="x">줄1<br>줄2</div>'
    await copyMessage(el, '줄1\n줄2')
    expect(exec).toHaveBeenCalledWith('copy')
    expect(data['text/html']).toBe('<p>줄1<br>줄2</p>')
    expect(data['text/plain']).toBe('줄1\n줄2')
  } finally {
    if (had) Object.defineProperty(document, 'execCommand', had)
    else Reflect.deleteProperty(document, 'execCommand')
  }
})
