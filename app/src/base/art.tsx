// Small pictures that make a screen read at a glance: an icon on a soft tile of a colour (`IconTile`),
// and a row that puts such a tile before its words and a control after them (`IconRow`). For a card's
// heading, a setting, an item in a list, an empty screen — so a screen is not words alone.
//
// The tile is a picture, not a button: it is hidden from screen readers, and the words beside it say
// what it means. Popups use `NoticeArt` (`notice.tsx`), the same tile with the popup's mark.
import type { ReactNode } from 'react'
import { VendorMark, type Vendor } from '@ari/agent-ui'
import { Icon, type IconType } from '@astryxdesign/core/Icon'

/**
 * The tile's colour. The meanings first — `neutral` (grey), `accent` (the theme's colour), `info`,
 * `success`, `warning`, `danger` — then plain hues for telling several rows apart.
 */
export type ArtTone =
  | 'neutral'
  | 'accent'
  | 'info'
  | 'success'
  | 'warning'
  | 'danger'
  | 'blue'
  | 'teal'
  | 'green'
  | 'purple'
  | 'orange'
  | 'pink'

/** `xs` 24px (in a line of text), `sm` 32px (a heading, a row), `md` 40px (a list item), `lg` 56px (an empty screen, a window's top). */
export type ArtSize = 'xs' | 'sm' | 'md' | 'lg'

export interface IconTileProps {
  /** The picture. Leave it out to draw `children` (a logo) on the tile instead. */
  icon?: IconType | undefined
  tone?: ArtTone
  size?: ArtSize
  /** Drawn on the tile in place of `icon`, in the tone's colour (`currentColor`). */
  children?: ReactNode
  className?: string
}

/** An icon on a soft rounded tile of the tone's colour, the icon in the tone's strong colour. */
export function IconTile({ icon, tone = 'neutral', size = 'sm', children, className }: IconTileProps) {
  return (
    <span className={['icon-tile', className].filter(Boolean).join(' ')} data-tone={tone} data-size={size} aria-hidden="true">
      {children ?? (icon ? <Icon icon={icon} color="inherit" /> : null)}
    </span>
  )
}

export interface IconRowProps {
  /** The tile's picture; or `art` for a picture of one's own. */
  icon?: IconType | undefined
  tone?: ArtTone
  size?: ArtSize
  art?: ReactNode
  /** The row's words: a title and a line under it, a switch, a heading. */
  children: ReactNode
  /** What goes at the end of the row: a button, a badge. */
  end?: ReactNode
  /** `center` (default) for a row of one or two lines; `start` when the words run long. */
  align?: 'center' | 'start'
  className?: string
}

/** A tile, then the row's words, then what goes at its end. */
export function IconRow({ icon, tone, size, art, children, end, align = 'center', className }: IconRowProps) {
  return (
    <div className={['icon-row', className].filter(Boolean).join(' ')} data-align={align}>
      {art ?? <IconTile icon={icon} tone={tone} size={size} />}
      <div className="icon-row-body">{children}</div>
      {end !== undefined && end !== null && end !== false && <div className="icon-row-end">{end}</div>}
    </div>
  )
}

/** Each company's tile colour, near its own. */
const VENDOR_TONE: Record<Vendor, ArtTone> = { claude: 'orange', openai: 'neutral', google: 'blue' }

/** The mark of the company behind an agent (`vendorOf` from `@ari/agent-ui`) on a tile of its colour. */
export function VendorTile({ vendor, size = 'md' }: { vendor: Vendor; size?: ArtSize }) {
  return (
    <IconTile tone={VENDOR_TONE[vendor]} size={size}>
      <VendorMark vendor={vendor} />
    </IconTile>
  )
}
