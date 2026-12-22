// The one way agent-written text is rendered (S-07). Every component that shows agent or tool text
// as Markdown goes through here; nothing else in the package imports Astryx's Markdown.
import { createContext, memo, useContext, useMemo, useState, type ReactNode } from 'react'
import { Markdown, type MarkdownComponents } from '@astryxdesign/core/Markdown'
import { Button } from '@astryxdesign/core/Button'
import { useT } from '../i18n/I18n'
import { withCjkEmphasis } from './cjkEmphasis'
import { withHardBreaks } from './hardBreaks'
import { imageDecision, safeLinkHref, type UrlPolicyContext } from './urlPolicy'

export interface AgentLinkPolicy {
  /** Opens an http(s) URL outside the webview (the app passes it to the system browser). */
  onOpenLink?: (url: string) => void
  /** URLs the conversation's own attachments are served from — drawn without a click. */
  isAttachmentUrl?: (url: URL) => boolean
  /** Defaults to `location.origin`. */
  origin?: string
}

const PolicyContext = createContext<AgentLinkPolicy>({})

/** Supplies the link opener and attachment check to every AgentMarkdown below it. */
export function AgentLinkPolicyProvider({ value, children }: { value: AgentLinkPolicy; children: ReactNode }) {
  return <PolicyContext.Provider value={value}>{children}</PolicyContext.Provider>
}

/** The image/link context in force here — for anything else that draws agent-supplied URLs. */
export function useUrlContext(): UrlPolicyContext & { onOpenLink?: (url: string) => void } {
  const p = useContext(PolicyContext)
  return {
    origin: p.origin ?? (typeof location !== 'undefined' ? location.origin : 'null'),
    isAttachmentUrl: p.isAttachmentUrl,
    onOpenLink: p.onOpenLink,
  }
}

function SafeLink({ href, children }: { href: string; children: ReactNode }) {
  const { onOpenLink } = useUrlContext()
  const url = safeLinkHref(href)
  if (!url) return <span className="aui-md-unlinked">{children}</span>
  const open = (e: React.MouseEvent) => {
    // Never let the webview follow it — not on click, middle-click or a modified click.
    e.preventDefault()
    e.stopPropagation()
    if (e.type === 'click' || e.button === 1) onOpenLink?.(url)
  }
  return (
    <a
      className="aui-md-link"
      href={url}
      title={url}
      onClick={open}
      onAuxClick={open}
      // The native "Open Link" menu and dropping the link onto the webview would bypass the opener.
      onContextMenu={(e) => e.preventDefault()}
      draggable={false}
      rel="noopener noreferrer nofollow"
      data-external-link=""
    >
      {children}
    </a>
  )
}

function SafeImage({ src, alt }: { src: string; alt: string }) {
  const t = useT()
  const ctx = useUrlContext()
  const decision = imageDecision(src, ctx)
  // The click allows this URL, not whatever this element shows next.
  const [allowedSrc, setAllowedSrc] = useState<string | null>(null)
  if (decision.load === 'never') return <span className="aui-md-unlinked">[{alt || t('md.image')}]</span>
  if (decision.load === 'direct' || allowedSrc === decision.src) return <img className="aui-md-img" src={decision.src} alt={alt} referrerPolicy="no-referrer" />
  return (
    <span
      className="aui-md-img-gate"
      data-testid="image-gate"
      // Inside a link, the consent click must not also be the link's click.
      onClick={(e) => {
        e.preventDefault()
        e.stopPropagation()
      }}
    >
      <span className="aui-md-img-gate-text">
        {alt ? `${alt} · ` : ''}
        {t('md.remoteImage', { host: decision.host })}
      </span>
      <Button label={t('md.loadImage')} size="sm" variant="secondary" onClick={() => setAllowedSrc(decision.src)} />
    </span>
  )
}

// Astryx gives every heading an `id` slugged from its text. Agent text must not mint element ids in
// the page: they collide with the host's own (`# root` → id="root") and clobber named globals. Same
// look, from the theme's heading tokens, no id.
function SafeHeading({ level, children }: { level: 1 | 2 | 3 | 4 | 5 | 6; children: ReactNode }) {
  const Tag = `h${level}` as const
  return <Tag className={`aui-md-h aui-md-h${level}`}>{children}</Tag>
}

const SAFE_COMPONENTS: Partial<MarkdownComponents> = { link: SafeLink, image: SafeImage, heading: SafeHeading }

export interface AgentMarkdownProps {
  children: string
  isStreaming?: boolean
  density?: 'default' | 'compact'
  /** Every newline is a line break, as typed (a person's own message), instead of Markdown's soft break. */
  hardBreaks?: boolean
  /** Code-fence renderer only; links, images and headings are never overridable. */
  code?: MarkdownComponents['code']
}

export const AgentMarkdown = memo(function AgentMarkdown({ children, isStreaming, density, hardBreaks, code }: AgentMarkdownProps) {
  const components = useMemo(() => (code ? { ...SAFE_COMPONENTS, code } : SAFE_COMPONENTS), [code])
  // Bold and italic beside Korean, Chinese or Japanese text close as they were meant to (cjkEmphasis.ts).
  const text = useMemo(() => withCjkEmphasis(hardBreaks ? withHardBreaks(children) : children), [children, hardBreaks])
  return (
    <Markdown isStreaming={isStreaming} density={density} components={components} autolink="gfm" contentWidth="100%">
      {text}
    </Markdown>
  )
})
