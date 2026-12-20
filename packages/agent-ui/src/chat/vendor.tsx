// The marks of the companies whose agents a conversation can run on (`vendor-logos/`, README there),
// drawn in `currentColor` through a mask so they take the colour around them like an icon does.
const vendorLogos = {
  claude: new URL('./vendor-logos/claude.svg', import.meta.url).href,
  openai: new URL('./vendor-logos/openai.svg', import.meta.url).href,
  google: new URL('./vendor-logos/google.svg', import.meta.url).href,
} as const

export type Vendor = keyof typeof vendorLogos

/**
 * The company behind an agent program, by its type (`claude`, `codex`, `gemini`, `antigravity`,
 * `claude-code`, `claude-desktop`). `undefined` for anything else — a server's protocol says nothing
 * of who made the model behind it.
 */
export function vendorOf(type: string | undefined): Vendor | undefined {
  switch (type) {
    case 'claude':
    case 'claude-code':
    case 'claude-desktop':
      return 'claude'
    case 'codex':
      return 'openai'
    case 'gemini':
    case 'antigravity':
      return 'google'
    default:
      return undefined
  }
}

/** A company's mark, 16px by default (CSS `.aui-vendor-icon`), hidden from screen readers. */
export function VendorMark({ vendor }: { vendor: Vendor }) {
  const image = `url("${vendorLogos[vendor]}")`
  return <span aria-hidden="true" data-vendor={vendor} className="aui-vendor-icon" style={{ maskImage: image, WebkitMaskImage: image }} />
}
