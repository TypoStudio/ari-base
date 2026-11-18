// What agent-written Markdown may do with a URL (security review S-07, §4.3).
//
// Agent output is attacker-influenced: a prompt-injected model can write a link or an image whose
// URL carries data out. Astryx's Markdown keeps every URL its block-list allows — remote images load
// with no click, and file:, vscode:, tauri: links navigate the webview. So this is an allow-list:
//  - a link opens only when it is absolute http(s), and only through the host's callback (the app
//    hands it to the system browser); the webview never navigates;
//  - an image loads by itself only from this page's own origin, a blob: URL, or a URL the host
//    says is one of the conversation's attachments; anything else waits for a click.

export interface UrlPolicyContext {
  /** The page's origin, e.g. `tauri://localhost` or `http://127.0.0.1:24123`. */
  origin: string
  /**
   * True for URLs the host serves the conversation's own attachments from. Gets the parsed URL —
   * compare `protocol` and `host`, not a string prefix (`http://127.0.0.1:24123.evil.example`).
   * Only http(s), blob: and the page's own scheme can be accepted this way.
   */
  isAttachmentUrl?: (url: URL) => boolean
}

function parse(url: string, base: string): URL | null {
  try {
    return new URL(url, base)
  } catch {
    return null
  }
}

/** The URL to hand to the host's opener, or null when the link must render as plain text. */
export function safeLinkHref(href: string): string | null {
  // Relative links would resolve against the app's own pages; only absolute web links open.
  if (!/^https?:\/\//i.test(href.trim())) return null
  const u = parse(href.trim(), 'http://invalid.invalid')
  if (!u || (u.protocol !== 'http:' && u.protocol !== 'https:') || !u.hostname) return null
  // Credentials in the URL are a phishing tell and never needed here.
  if (u.username || u.password) return null
  return u.href
}

export type ImageDecision = { load: 'direct'; src: string } | { load: 'click'; src: string; host: string } | { load: 'never' }

export function imageDecision(src: string, ctx: UrlPolicyContext): ImageDecision {
  const raw = src.trim()
  if (!raw) return { load: 'never' }
  const page = parse(ctx.origin + '/', 'http://invalid.invalid')
  const u = parse(raw, ctx.origin + '/')
  if (!u) return { load: 'never' }
  if (u.protocol === 'blob:') return { load: 'direct', src: u.href }
  // Compared by scheme and host, not `URL.origin`: for a custom scheme such as the bundled screens'
  // `tauri://localhost` the origin is the opaque "null", which would make nothing same-origin.
  const samePage = !!page && u.protocol === page.protocol && u.host === page.host && u.host !== ''
  const web = u.protocol === 'http:' || u.protocol === 'https:'
  if ((web || samePage) && ctx.isAttachmentUrl?.(u)) return { load: 'direct', src: u.href }
  if (samePage) return { load: 'direct', src: u.href }
  if (web) return { load: 'click', src: u.href, host: u.host }
  // file:, data:, other custom schemes: nothing to load, from a click or otherwise.
  return { load: 'never' }
}
