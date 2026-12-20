// Popups that warn or tell something, drawn so they are read at a glance: a picture first (a large
// icon on a tile of the popup's colour, with a small mark of what kind of popup it is), a short title,
// then a few short points, each with an icon of its own, instead of a paragraph. Written for people who
// are not developers: everyday words, one thing a line.
//
// `NoticeDialog` takes the place of the design system's `AlertDialog` (same props, plus `tone`, `icon`,
// `points` and `children`); `NoticeArt` and `NoticePoints` are the same pieces for a dialog of one's own.
import { useId, type ReactNode } from 'react'
import { CircleAlert, CircleCheck, CircleHelp, Info, TriangleAlert } from 'lucide-react'
import { Button } from '@astryxdesign/core/Button'
import { Dialog } from '@astryxdesign/core/Dialog'
import { Heading } from '@astryxdesign/core/Heading'
import { Icon, type IconType } from '@astryxdesign/core/Icon'
import { Layout, LayoutContent, LayoutFooter } from '@astryxdesign/core/Layout'
import { Text } from '@astryxdesign/core/Text'

/**
 * What a popup is about, which sets its colour and its small mark:
 * - `warning`: think before going on (something from outside, something that changes a lot);
 * - `danger`: something is deleted or lost and cannot come back;
 * - `info`: something to know, nothing at risk;
 * - `success`: something done;
 * - `question`: a choice with nothing at risk either way.
 */
export type NoticeTone = 'warning' | 'danger' | 'info' | 'success' | 'question'

/** One short point under the title: its own icon and a sentence. `good`/`bad` colour the icon. */
export type NoticePoint = { icon: IconType; text: ReactNode; mood?: 'good' | 'bad' | 'plain' }

const MARK: Record<NoticeTone, IconType> = {
  warning: TriangleAlert,
  danger: CircleAlert,
  info: Info,
  success: CircleCheck,
  question: CircleHelp,
}

/**
 * The popup's picture: `icon` large on a soft tile of the tone's colour, the tone's own mark in a
 * small circle at its corner. Without `icon`, the mark alone, large.
 */
export function NoticeArt({ tone, icon, size = 'md' }: { tone: NoticeTone; icon?: IconType | undefined; size?: 'sm' | 'md' }) {
  const mark = MARK[tone]
  return (
    <span className="notice-art" data-tone={tone} data-size={size} aria-hidden="true">
      <span className="notice-art-tile">
        <Icon icon={icon ?? mark} size={size === 'sm' ? 'md' : 'lg'} color="inherit" />
      </span>
      {icon && (
        <span className="notice-art-mark">
          <Icon icon={mark} size="sm" color="inherit" />
        </span>
      )}
    </span>
  )
}

/** The short points under a popup's title: one icon and one sentence a line. */
export function NoticePoints({ points, label }: { points: NoticePoint[]; label?: string }) {
  if (!points.length) return null
  return (
    <ul className="notice-points" aria-label={label}>
      {points.map((p, i) => (
        <li key={i} data-mood={p.mood ?? 'plain'}>
          <span className="notice-point-icon" aria-hidden="true">
            <Icon icon={p.icon} size="sm" color="inherit" />
          </span>
          <Text>{p.text}</Text>
        </li>
      ))}
    </ul>
  )
}

export interface NoticeDialogProps {
  isOpen: boolean
  onOpenChange: (open: boolean) => unknown
  tone: NoticeTone
  /** The picture's large icon: what the popup is about (a server, a file, a trash can). */
  icon?: IconType | undefined
  title: string
  /** One short sentence under the title, when the points do not say it all. */
  description?: ReactNode
  points?: NoticePoint[]
  /** Anything more, under the points (a field, a list). */
  children?: ReactNode
  actionLabel: string
  /** The action's look: `destructive` for what deletes or ends something, else `primary`. */
  actionVariant?: 'primary' | 'destructive' | 'secondary'
  /** No cancel button: a popup that only tells something has one button, `actionLabel`. */
  cancelLabel?: string | null
  onAction: () => unknown
  isActionLoading?: boolean
  isActionDisabled?: boolean
  width?: number
  className?: string
}

/**
 * A popup that warns, asks or tells: the picture, the title, a sentence and the points, and the
 * buttons — cancel first and focused, as the design system's alert dialog does (the least harmful
 * button takes Return). Escape and the cancel button close it; clicking outside does not.
 */
export function NoticeDialog({
  isOpen,
  onOpenChange,
  tone,
  icon,
  title,
  description,
  points,
  children,
  actionLabel,
  actionVariant,
  cancelLabel = 'Cancel',
  onAction,
  isActionLoading,
  isActionDisabled,
  width = 440,
  className,
}: NoticeDialogProps) {
  const titleId = useId()
  const bodyId = useId()
  const variant = actionVariant ?? (tone === 'danger' ? 'destructive' : 'primary')
  return (
    <Dialog
      isOpen={isOpen}
      onOpenChange={onOpenChange}
      width={width}
      purpose="form"
      role="alertdialog"
      aria-labelledby={titleId}
      aria-describedby={bodyId}
      className={['notice-dialog', className].filter(Boolean).join(' ')}
    >
      <Layout
        content={
          <LayoutContent>
            <div className="notice-body" data-tone={tone}>
              <NoticeArt tone={tone} icon={icon} />
              <Heading level={2} id={titleId}>
                {title}
              </Heading>
              <div id={bodyId} className="notice-text">
                {description !== undefined && description !== '' && <Text color="secondary">{description}</Text>}
                {points && <NoticePoints points={points} />}
              </div>
              {children}
            </div>
          </LayoutContent>
        }
        footer={
          <LayoutFooter>
            <div className="notice-actions">
              {cancelLabel !== null && <Button variant="ghost" label={cancelLabel} onClick={() => onOpenChange(false)} data-autofocus />}
              <Button
                variant={variant}
                label={actionLabel}
                onClick={onAction}
                isLoading={isActionLoading}
                isDisabled={isActionDisabled}
                {...(cancelLabel === null ? { 'data-autofocus': true } : {})}
              />
            </div>
          </LayoutFooter>
        }
      />
    </Dialog>
  )
}
