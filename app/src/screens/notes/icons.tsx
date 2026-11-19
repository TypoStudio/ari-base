// The memo header's glyphs, which Astryx's semantic icon set does not have, for `<Icon icon={…} />`.
// 24×24, stroke = currentColor, in the outline weight of the theme's icons.
import type { SVGProps } from 'react'

const glyph = (d: string, fill = 'none') =>
  function Glyph(props: SVGProps<SVGSVGElement>) {
    return (
      <svg viewBox="0 0 24 24" fill={fill} stroke="currentColor" strokeWidth={1.75} strokeLinecap="round" strokeLinejoin="round" aria-hidden {...props}>
        <path d={d} />
      </svg>
    )
  }

const PIN = 'M9 3h6M10 3v6l-3 4h10l-3-4V3M12 13v8'
export const PinIcon = glyph(PIN)
/** The pin of a pinned note: filled. */
export const PinnedIcon = glyph(PIN, 'currentColor')
export const TrashIcon = glyph('M4 7h16M10 11v6M14 11v6M6 7l1 12a2 2 0 0 0 2 2h6a2 2 0 0 0 2-2l1-12M9 7V4h6v3')
/** Bringing a file in: an arrow down into a tray. */
export const ImportIcon = glyph('M12 3v12M7 10l5 5 5-5M4 17v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2')
export const FolderIcon = glyph('M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z')
