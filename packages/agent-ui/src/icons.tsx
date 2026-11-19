// The few glyphs Astryx's semantic icon set does not have, as SVG components for `<Icon icon={…} />`.
// 24×24, stroke = currentColor, in the same outline weight as the theme's icons.
import type { SVGProps } from 'react'

const base = (d: string) =>
  function Glyph(props: SVGProps<SVGSVGElement>) {
    return (
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={1.75} strokeLinecap="round" strokeLinejoin="round" aria-hidden {...props}>
        <path d={d} />
      </svg>
    )
  }

export const PaperclipIcon = base('M21 11.5 12.5 20a5 5 0 0 1-7-7l8.5-8.5a3.3 3.3 0 0 1 4.7 4.7L10.2 17.7a1.7 1.7 0 0 1-2.4-2.4L15.5 7.6')
export const MaximizeIcon = base('M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5')
export const RestoreIcon = base('M9 4v5H4M15 4v5h5M9 20v-5H4M15 20v-5h5')
export const RefreshIcon = base('M20 11a8 8 0 1 0-2.3 5.7M20 4v7h-7')
export const PlusIcon = base('M12 5v14M5 12h14')
export const FolderIcon = base('M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z')
export const FileIcon = base('M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8zM14 3v5h5')
export const ShieldIcon = base('M12 3 5 6v6c0 4.5 3 7.5 7 9 4-1.5 7-4.5 7-9V6z')
export const SparkIcon = base('M12 3v4M12 17v4M3 12h4M17 12h4M6.3 6.3l2.8 2.8M14.9 14.9l2.8 2.8M6.3 17.7l2.8-2.8M14.9 9.1l2.8-2.8')
export const BotIcon = base('M12 4v3M7 7h10a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V9a2 2 0 0 1 2-2zM9.5 12v1.5M14.5 12v1.5M3 12v3M21 12v3')
export const ActivityIcon = base('M3 12h4l3-8 4 16 3-8h4')
export const CompactIcon = base('M12 3v6M9 6l3 3 3-3M12 21v-6M9 18l3-3 3 3M4 12h16')
export const PowerIcon = base('M12 4v8M7.5 6.5a7 7 0 1 0 9 0')
