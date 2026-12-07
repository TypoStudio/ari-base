// Copying a message as it is shown: the rendered HTML for apps that paste rich text (mail, wikis,
// documents), and the Markdown it was written in as the plain-text fallback (editors, terminals).
// The HTML is the rendered element cleaned down to its structure — no classes, styles, ids or
// handlers, and none of the screen's own controls — so it pastes as text, not as this app's look.

/** Attributes kept, by tag. Everything else is dropped. */
const KEEP: Record<string, readonly string[]> = {
  a: ['href', 'title'],
  img: ['src', 'alt', 'title'],
  ol: ['start'],
  td: ['colspan', 'rowspan', 'align'],
  th: ['colspan', 'rowspan', 'align', 'scope'],
  input: ['type', 'checked', 'disabled'],
  code: ['data-language'],
}

/** Elements that are the screen's controls, not the message. */
const DROP = 'button, svg, label[for], [role="button"], [role="tooltip"], [popover], [aria-hidden="true"], [data-copy-skip], script, style, template'

/** The element's content as clean HTML. */
export function renderedHtml(el: Element): string {
  const doc = el.ownerDocument
  const clone = el.cloneNode(true) as Element
  // A code block becomes a plain <pre><code>, its lines as text — not the screen's header, line
  // rows and token spans.
  for (const pre of Array.from(clone.querySelectorAll('pre'))) {
    const code = pre.querySelector('code')
    const rows = code ? Array.from(code.querySelectorAll('[data-line]')) : []
    const text = rows.length ? rows.map((r) => r.textContent ?? '').join('\n') : (code ?? pre).textContent ?? ''
    const out = doc.createElement('code')
    out.textContent = text
    const lang = pre.getAttribute('data-language')
    if (lang && /^[\w+#.-]+$/.test(lang)) out.setAttribute('data-language', lang)
    const fresh = doc.createElement('pre')
    fresh.append(out)
    pre.replaceWith(fresh)
  }
  // A task item: its box, then its text.
  for (const box of Array.from(clone.querySelectorAll('li input[type="checkbox"]')) as HTMLInputElement[]) {
    const li = box.closest('li')!
    const checked = box.checked || box.hasAttribute('checked')
    // The box's own wrapper is the item's first child; the text is in the next.
    li.firstElementChild?.remove()
    const fresh = doc.createElement('input')
    fresh.type = 'checkbox'
    fresh.setAttribute('disabled', '')
    if (checked) fresh.setAttribute('checked', '')
    li.prepend(fresh, ' ')
  }
  clone.querySelectorAll(DROP).forEach((n) => n.remove())
  // Astryx draws a paragraph as a div with the paragraph role; it pastes as a paragraph.
  for (const para of Array.from(clone.querySelectorAll('[role="paragraph"]'))) {
    const p = doc.createElement('p')
    p.append(...Array.from(para.childNodes))
    para.replaceWith(p)
  }
  const walk = (node: Element) => {
    const keep = KEEP[node.tagName.toLowerCase()] ?? []
    for (const { name } of Array.from(node.attributes)) if (!keep.includes(name)) node.removeAttribute(name)
    for (const child of Array.from(node.children)) walk(child)
  }
  for (const child of Array.from(clone.children)) walk(child)
  return clone.innerHTML.trim()
}

/**
 * Copies through the page's own copy command, filling the clipboard in its `copy` event: it runs
 * inside the click, needs no clipboard permission, and works the same in WebKit and Chromium.
 */
function copyByEvent(doc: Document, html: string, plain: string): boolean {
  let filled = false
  const onCopy = (e: ClipboardEvent) => {
    if (!e.clipboardData) return
    e.clipboardData.setData('text/plain', plain)
    if (html) e.clipboardData.setData('text/html', html)
    e.preventDefault()
    filled = true
  }
  doc.addEventListener('copy', onCopy, true)
  try {
    return doc.execCommand('copy') && filled
  } catch {
    return false
  } finally {
    doc.removeEventListener('copy', onCopy, true)
  }
}

/**
 * Puts the message on the clipboard: HTML and plain text together where the webview can, plain
 * text alone where it cannot. Resolves when something was copied; rejects only if nothing was.
 * Call it straight from the click: browsers allow copying only during the user's gesture.
 */
export async function copyMessage(el: Element | null, plain: string): Promise<void> {
  const html = el ? renderedHtml(el) : ''
  const doc = el?.ownerDocument ?? (typeof document !== 'undefined' ? document : undefined)
  if (doc && typeof doc.execCommand === 'function' && copyByEvent(doc, html, plain)) return
  const clip = typeof navigator !== 'undefined' ? navigator.clipboard : undefined
  if (!clip) throw new Error('clipboard unavailable')
  if (html && typeof ClipboardItem !== 'undefined' && typeof clip.write === 'function') {
    try {
      await clip.write([
        new ClipboardItem({
          'text/html': new Blob([html], { type: 'text/html' }),
          'text/plain': new Blob([plain], { type: 'text/plain' }),
        }),
      ])
      return
    } catch {
      // Some webviews refuse rich items; the plain text still goes.
    }
  }
  await clip.writeText(plain)
}
