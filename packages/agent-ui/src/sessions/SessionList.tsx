// The session list: groups by state, two-line rows in the shape of AgentRunRow.vue (title; then a
// state pill with a dot and the meta — runner · model · time · folder · mode), one primary action per
// row and the rest in a ⋯ menu. Board lanes, git stages and deploy rules are not here.
import { useId, useState } from 'react'
import { AlertDialog } from '@astryxdesign/core/AlertDialog'
import { Badge } from '@astryxdesign/core/Badge'
import { Button } from '@astryxdesign/core/Button'
import { EmptyState } from '@astryxdesign/core/EmptyState'
import { Heading } from '@astryxdesign/core/Heading'
import { Icon } from '@astryxdesign/core/Icon'
import { MoreMenu } from '@astryxdesign/core/MoreMenu'
import { Spinner } from '@astryxdesign/core/Spinner'
import { Text } from '@astryxdesign/core/Text'
import { Timestamp } from '@astryxdesign/core/Timestamp'
import { SMALL } from '../buttonStyle'
import { AnswerIcon, ConversationsIcon, ResumeIcon, TrashIcon } from '../icons'
import { useT, type MessageKey } from '../i18n/I18n'
import type { SessionGroupKey, SessionSummary } from '../types'
import { DEFAULT_COLLAPSED, groupSessions, isAliveSession, sessionTitle } from './groupSessions'

export interface SessionListProps {
  sessions: SessionSummary[]
  selectedId?: string | null
  /** Still loading the first page: a spinner instead of the empty state. */
  isLoading?: boolean
  /** Loading failed: shown above the list (and instead of the empty state). */
  error?: string | null
  onOpen: (id: string) => void
  onResume?: (id: string) => void
  onStop?: (id: string) => void
  /** Present = sessions can be deleted on this target. Called after the user confirms. */
  onDelete?: (id: string) => void
  /** Clears the whole ended group. Called after the user confirms. */
  onClearEnded?: (ids: string[]) => void
  onRetry?: () => void
}

const GROUP_LABEL: Record<SessionGroupKey, MessageKey> = {
  needsReply: 'sessions.group.needsReply',
  running: 'sessions.group.running',
  idle: 'sessions.group.idle',
  ended: 'sessions.group.ended',
}

const TONE: Record<SessionGroupKey, string | undefined> = { needsReply: 'answer', running: 'running', idle: 'idle', ended: undefined }

export function SessionList(props: SessionListProps) {
  const t = useT()
  const idBase = useId()
  const [collapsed, setCollapsed] = useState(DEFAULT_COLLAPSED)
  const [confirm, setConfirm] = useState<{ ids: string[]; all: boolean } | null>(null)
  const groups = groupSessions(props.sessions)
  const askDelete = props.onDelete ? (id: string) => setConfirm({ ids: [id], all: false }) : undefined
  if (props.isLoading && !props.sessions.length)
    return (
      <div className="aui-sessions-center" data-testid="session-list">
        <Spinner size="md" />
        <Text type="supporting">{t('sessions.loading')}</Text>
      </div>
    )
  return (
    <div className="aui-sessions" data-testid="session-list">
      {props.error ? (
        <div className="aui-row-error" role="alert">
          <Icon icon="error" size="sm" color="error" />
          <span>{props.error}</span>
          {props.onRetry ? <Button label={t('common.retry')} size="sm" variant="ghost" onClick={props.onRetry} /> : null}
        </div>
      ) : null}
      {!groups.length && !props.error ? <EmptyState icon={<span className="aui-empty-art" data-size="sm" aria-hidden="true"><Icon icon={ConversationsIcon} color="inherit" /></span>} title={t('sessions.emptyTitle')} description={t('sessions.emptyHint')} isCompact /> : null}
      {groups.map((g) => {
        const isCollapsed = collapsed[g.key]
        return (
          <section key={g.key} className="aui-session-group" data-group={g.key} aria-labelledby={`${idBase}-${g.key}`}>
            <div className="aui-session-group-head">
              <button
                type="button"
                className="aui-group-toggle"
                aria-expanded={!isCollapsed}
                onClick={() => setCollapsed((c) => ({ ...c, [g.key]: !c[g.key] }))}
              >
                <Icon icon={isCollapsed ? 'chevronRight' : 'chevronDown'} size="sm" />
                <Heading level={3} id={`${idBase}-${g.key}`}>
                  {t(GROUP_LABEL[g.key])}
                </Heading>
                <Badge variant={g.key === 'needsReply' ? 'warning' : 'neutral'} label={String(g.sessions.length)} />
              </button>
              {g.key === 'ended' && props.onClearEnded && !isCollapsed ? (
                <Button label={t('sessions.clearEnded', { n: g.sessions.length })} icon={<Icon icon={TrashIcon} size="sm" />} size="sm" variant="ghost" style={SMALL} onClick={() => setConfirm({ ids: g.sessions.map((s) => s.id), all: true })} />
              ) : null}
            </div>
            {isCollapsed ? null : (
              <ul className="aui-session-rows">
                {g.sessions.map((s) => (
                  <SessionRow key={s.id} s={s} group={g.key} selected={s.id === props.selectedId} {...props} onDelete={askDelete} />
                ))}
              </ul>
            )}
          </section>
        )
      })}
      <AlertDialog
        isOpen={!!confirm}
        onOpenChange={(open) => !open && setConfirm(null)}
        title={confirm?.all ? t('sessions.clearConfirmTitle', { n: confirm.ids.length }) : t('sessions.deleteConfirmTitle')}
        description={t('sessions.deleteConfirmHint')}
        actionLabel={confirm?.all ? t('sessions.clearEnded', { n: confirm.ids.length }) : t('sessions.delete')}
        cancelLabel={t('common.cancel')}
        onAction={() => {
          if (confirm?.all) props.onClearEnded?.(confirm.ids)
          else if (confirm) props.onDelete?.(confirm.ids[0]!)
          setConfirm(null)
        }}
      />
    </div>
  )
}

function SessionRow({ s, group, selected, onOpen, onResume, onStop, onDelete }: SessionListProps & { s: SessionSummary; group: SessionGroupKey; selected: boolean }) {
  const t = useT()
  const title = sessionTitle(s) || t('sessions.untitled')
  const at = s.lastActivityAt || s.createdAt
  const stateLabel = group === 'needsReply' ? t('sessions.needsReply') : t(`status.${s.status}` as MessageKey)
  const mode = s.permissionMode && s.permissionMode !== 'default' ? t(`mode.${s.permissionMode}` as MessageKey) : undefined
  const who = [s.runnerName, s.model].filter(Boolean).join(' · ')
  const rest = [mode, s.originLabel].filter(Boolean).join(' · ')
  const menu = [
    ...(isAliveSession(s) && onStop ? [{ label: t('sessions.stop'), icon: <Icon icon="stop" />, onClick: () => onStop(s.id) }] : []),
    ...(onDelete ? [{ label: t('sessions.delete'), icon: TrashIcon, onClick: () => onDelete(s.id) }] : []),
  ]
  return (
    // A click anywhere on the row opens it; the title button's own click arrives here too.
    <li className="aui-session-row" data-selected={selected || undefined} data-testid={`session-${s.id}`} onClick={() => onOpen(s.id)}>
      <button type="button" className="aui-session-main" aria-current={selected || undefined}>
        {title}
      </button>
      {/* The buttons act for themselves — also the menu's items, whose clicks come up through here. */}
      <span className="aui-session-actions" onClick={(e) => e.stopPropagation()}>
        {group === 'needsReply' ? (
          <Button label={t('sessions.answer')} icon={<Icon icon={AnswerIcon} size="sm" />} size="sm" variant="primary" style={SMALL} onClick={() => onOpen(s.id)} />
        ) : group === 'ended' && s.resumable && onResume ? (
          <Button label={t('chat.resume')} icon={<Icon icon={ResumeIcon} size="sm" />} size="sm" variant="secondary" style={SMALL} onClick={() => onResume(s.id)} />
        ) : null}
        {menu.length ? <MoreMenu label={t('common.more')} size="sm" alignment="end" items={menu} /> : null}
      </span>
      <span className="aui-session-line2">
        <span className="aui-pill" data-tone={s.status === 'failed' ? 'failed' : TONE[group]} data-pulsing={group === 'running' || undefined}>
          {stateLabel}
        </span>
        {who ? <span className="aui-session-meta">{who}</span> : null}
        {Number.isFinite(at) && at > 0 ? (
          <span className="aui-session-meta" data-kind="time">
            <Timestamp value={new Date(at).toISOString()} format="relative_short" />
          </span>
        ) : null}
        {s.folderLabel || rest ? (
          <span className="aui-session-meta" data-kind="where">
            {s.folderLabel ? <span className="aui-session-folder">{s.folderLabel}</span> : null}
            {s.folderLabel && rest ? ' · ' : null}
            {rest}
          </span>
        ) : null}
      </span>
    </li>
  )
}
