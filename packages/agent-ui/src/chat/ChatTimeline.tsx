// The conversation rows, in the look of AgentLiveDialog.vue: the agent's text in bordered bubbles on
// the left, the user's in tinted ones on the right, thinking as unboxed italic text, a tool call as a
// filled row with its detail attached underneath, a run of finished calls folded into one dashed row,
// and, where a turn ends, a small line under the answer with how long it worked. No sender names or
// avatars.
import { memo, useEffect, useRef, useState, type ReactNode, type RefObject } from 'react'
import { Button } from '@astryxdesign/core/Button'
import { IconButton } from '@astryxdesign/core/IconButton'
import { Icon, type IconType } from '@astryxdesign/core/Icon'
import { Text } from '@astryxdesign/core/Text'
import { useT, type MessageKey, type Translate } from '../i18n/I18n'
import { AgentMarkdown, useUrlContext } from '../markdown/AgentMarkdown'
import { imageDecision } from '../markdown/urlPolicy'
import { diffStats, diffTexts, type DiffLine } from '../permission/diff'
import { DiffView } from '../permission/DiffView'
import type { TimelineItem } from '../types'
import { AllowIcon, AppToolsIcon, CopyIcon, DeniedIcon, EditIcon, EffortIcon, FileIcon, ReadIcon, TerminalIcon, ToolIcon } from '../icons'
import { copyMessage } from './copyMessage'
import { answerTime, buildRows, formatToolInput, toolKindOf, toolStatus, toolSubject, type ChatRow, type ToolKind } from './chatLogic'

type ToolItem = Extract<TimelineItem, { kind: 'tool' }>

export interface ChatTimelineProps {
  items: readonly TimelineItem[]
  onResumeUnverified?: () => void
}

export const ChatTimeline = memo(function ChatTimeline({ items, onResumeUnverified }: ChatTimelineProps) {
  const t = useT()
  const streaming = items.some((i) => (i.kind === 'assistant' || i.kind === 'thinking') && i.streaming)
  return (
    <div className="aui-timeline" role="log" aria-live="polite" aria-busy={streaming || undefined}>
      {buildRows(items).map((row) =>
        row.type === 'toolGroup' ? <ToolGroup key={row.key} row={row} t={t} /> : <Row key={row.item.key} item={row.item} t={t} onResumeUnverified={onResumeUnverified} />,
      )}
    </div>
  )
})

function Row({ item, t, onResumeUnverified }: { item: TimelineItem; t: Translate; onResumeUnverified?: () => void }) {
  switch (item.kind) {
    case 'user':
      // What the person typed, as Markdown, with every line break they made kept.
      return (
        <Message side="user" text={item.text} t={t} after={item.attachments?.length ? <SentFiles files={item.attachments} /> : null}>
          <AgentMarkdown density="compact" hardBreaks>
            {item.text}
          </AgentMarkdown>
        </Message>
      )
    case 'assistant':
      return (
        <Message side="assistant" text={item.text} t={t} copyable={!item.streaming}>
          <AgentMarkdown isStreaming={item.streaming}>{item.text}</AgentMarkdown>
        </Message>
      )
    case 'thinking':
      return (
        <div className="aui-thinking">
          <span className="aui-thinking-label">
            <Icon icon={EffortIcon} size="xsm" color="inherit" />
            {t('chat.thinking')}
          </span>
          {item.text}
        </div>
      )
    case 'tool':
      return <ToolRow item={item} t={t} />
    case 'turnEnd': {
      // No divider: small text under the bottom-left of the answer above — why the turn did not
      // finish, if it did not, and how long it worked. A finished turn with no time leaves nothing.
      const why = item.outcome === 'interrupted' ? t('chat.turnInterrupted') : item.outcome === 'failed' ? t('chat.turnFailed') : null
      const took = item.durationMs === undefined ? null : t('chat.turnTook', { time: answerTime(item.durationMs, t) })
      const caption = [why, took].filter(Boolean).join(' · ')
      return caption ? <div className="aui-turn-took">{caption}</div> : null
    }
    case 'error':
      return (
        <div className="aui-row-error" role="alert">
          <Icon icon="error" size="sm" color="error" />
          <span className="aui-pre-wrap">{item.text}</span>
        </div>
      )
    case 'denied':
      return (
        <div className="aui-row-denied">
          <span className="aui-badge">
            <Icon icon={DeniedIcon} size="xsm" color="inherit" />
            {t('chat.deniedBadge')}
          </span>
          <span className="aui-mono">{item.toolName}</span>
          {item.text ? <span className="aui-pre-wrap">{item.text}</span> : null}
        </div>
      )
    case 'unverified':
      return (
        <div className="aui-row-warning">
          <Icon icon="warning" size="sm" color="warning" />
          <Text>{t('chat.unverified')}</Text>
          {item.resumable && onResumeUnverified ? <Button label={t('chat.resume')} size="sm" onClick={onResumeUnverified} /> : null}
        </div>
      )
    case 'elided':
      return (
        <div className="aui-turn-end" role="separator">
          {t('chat.elided')}
        </div>
      )
    case 'notice':
      return <div className="aui-sys">{item.text}</div>
    default:
      return null
  }
}

/**
 * One bubble, with a copy button beside it (shown on hover or focus) that copies the message as it is
 * rendered — rich text, with the Markdown source as the plain-text fallback.
 */
function Message({ side, text, t, after, copyable = true, children }: { side: 'user' | 'assistant'; text: string; t: Translate; after?: ReactNode; copyable?: boolean; children: ReactNode }) {
  const body = useRef<HTMLDivElement>(null)
  const copy = copyable && text.trim() ? <CopyButton text={text} body={body} t={t} /> : null
  return (
    <div className={`aui-msg-row aui-msg-row-${side}`}>
      {side === 'user' ? copy : null}
      <div className={`aui-msg aui-msg-${side}`}>
        <div ref={body}>{children}</div>
        {after}
      </div>
      {side === 'assistant' ? copy : null}
    </div>
  )
}

function CopyButton({ text, body, t }: { text: string; body: RefObject<HTMLDivElement | null>; t: Translate }) {
  const [state, setState] = useState<'idle' | 'copied' | 'failed'>('idle')
  useEffect(() => {
    if (state === 'idle') return
    const id = setTimeout(() => setState('idle'), 1500)
    return () => clearTimeout(id)
  }, [state])
  const label = state === 'copied' ? t('chat.copied') : state === 'failed' ? t('chat.copyFailed') : t('chat.copy')
  return (
    <span className="aui-msg-actions" data-state={state === 'idle' ? undefined : state}>
      <IconButton
        label={label}
        tooltip={label}
        size="sm"
        variant="ghost"
        icon={<Icon icon={state === 'copied' ? AllowIcon : CopyIcon} size="xsm" color="inherit" />}
        onClick={() => {
          copyMessage(body.current, text).then(
            () => setState('copied'),
            () => setState('failed'),
          )
        }}
      />
    </span>
  )
}

function SentFiles({ files }: { files: NonNullable<Extract<TimelineItem, { kind: 'user' }>['attachments']> }) {
  const ctx = useUrlContext()
  return (
    <span className="aui-sent-files">
      {files.map((f, i) => {
        const d = f.preview ? imageDecision(f.preview, ctx) : null
        return d?.load === 'direct' ? (
          <img key={i} className="aui-sent-thumb" src={d.src} alt={f.name} title={f.name} />
        ) : (
          <span key={i} className="aui-sent-file">
            <Icon icon={FileIcon} size="xsm" color="inherit" />
            {f.name}
          </span>
        )
      })}
    </span>
  )
}

const KIND_KEY: Record<ToolKind, 'chat.kind.edit' | 'chat.kind.run' | 'chat.kind.mcp' | 'chat.kind.read' | 'chat.kind.other'> = {
  edit: 'chat.kind.edit',
  run: 'chat.kind.run',
  mcp: 'chat.kind.mcp',
  read: 'chat.kind.read',
  other: 'chat.kind.other',
}

function groupLabel(breakdown: Array<[ToolKind, number]>, t: Translate): string {
  return breakdown.map(([k, n]) => t(KIND_KEY[k], { n })).join(' · ')
}

const KIND_ICON: Record<ToolKind, IconType> = { edit: EditIcon, run: TerminalIcon, mcp: AppToolsIcon, read: ReadIcon, other: ToolIcon }

/** What kind of tool a row is, by its glyph. */
const KindMark = ({ icon }: { icon: IconType }) => (
  <span className="aui-tool-kind">
    <Icon icon={icon} size="xsm" color="inherit" />
  </span>
)

const Caret = () => (
  <span className="aui-tool-caret" aria-hidden>
    <Icon icon="chevronRight" size="xsm" color="inherit" />
  </span>
)

/** Two or more finished calls in a row: one dashed row that opens into the calls. */
function ToolGroup({ row, t }: { row: Extract<ChatRow, { type: 'toolGroup' }>; t: Translate }) {
  const [open, setOpen] = useState(false)
  return (
    <div className="aui-tool-group">
      <button type="button" className="aui-tool-row" aria-expanded={open} onClick={() => setOpen((o) => !o)}>
        <Caret />
        <KindMark icon={ToolIcon} />
        <span className="aui-tool-group-label">{groupLabel(row.breakdown, t)}</span>
        {row.failed ? (
          <span className="aui-badge" data-tone="error">
            {t('chat.failedCount', { n: row.failed })}
          </span>
        ) : null}
      </button>
      {open ? (
        <div className="aui-tool-group-calls">
          {row.calls.map((c) => (
            <ToolRow key={c.key} item={c} t={t} />
          ))}
        </div>
      ) : null}
    </div>
  )
}

// An Edit call's diff, computed once per input object: the timeline re-renders on every streamed
// token, and the store keeps finished rows' objects as they are.
const editDiffs = new WeakMap<object, DiffLine[] | null>()
function editDiff(input: unknown): DiffLine[] | null {
  if (!input || typeof input !== 'object') return null
  let lines = editDiffs.get(input)
  if (lines === undefined) {
    const i = input as Record<string, unknown>
    lines = typeof i.old_string === 'string' && typeof i.new_string === 'string' ? diffTexts(i.old_string, i.new_string) : null
    editDiffs.set(input, lines)
  }
  return lines
}

const STATE: Record<ReturnType<typeof toolStatus>, { tone: string; key: MessageKey }> = {
  complete: { tone: 'success', key: 'chat.toolDone' },
  error: { tone: 'error', key: 'chat.toolFailed' },
  running: { tone: 'running', key: 'chat.toolRunning' },
}

/** One call: the tool's name, what it acted on, how it went; its arguments and result open underneath. */
function ToolRow({ item: it, t }: { item: ToolItem; t: Translate }) {
  const [open, setOpen] = useState(false)
  const state = STATE[toolStatus(it)]
  const edit = editDiff(it.input)
  const stats = edit ? diffStats(edit) : null
  const inputText = edit ? '' : formatToolInput(it.input)
  const hasDetail = !!(edit || inputText || it.result)
  const subject = toolSubject(it.input)
  // A call that failed says why in its row: the first line of what came back.
  const why = toolStatus(it) === 'error' ? (it.result ?? '').split('\n').find((l) => l.trim())?.trim() : undefined
  const line: ReactNode = (
    <>
      {hasDetail ? <Caret /> : null}
      <KindMark icon={KIND_ICON[toolKindOf(it.name)]} />
      <span className="aui-tool-name">{it.name}</span>
      <span className="aui-tool-hint">{subject}</span>
      {why ? <span className="aui-tool-hint aui-text-error">{why}</span> : null}
      {stats ? (
        <span className="aui-tool-stat">
          <span className="aui-text-success">+{stats.additions}</span> <span className="aui-text-error">−{stats.deletions}</span>
        </span>
      ) : null}
      {it.durationMs !== undefined ? <span className="aui-tool-stat">{fmtDuration(it.durationMs)}</span> : null}
      <span className="aui-badge" data-tone={state.tone}>
        {t(state.key)}
      </span>
    </>
  )
  return (
    <div className="aui-tool" data-open={open || undefined}>
      {hasDetail ? (
        <button type="button" className="aui-tool-row" aria-expanded={open} onClick={() => setOpen((o) => !o)}>
          {line}
        </button>
      ) : (
        <div className="aui-tool-row">{line}</div>
      )}
      {open ? (
        <div className="aui-tool-detail">
          {edit ? <DiffView lines={edit} /> : null}
          {inputText ? (
            <>
              <div className="aui-tool-detail-label">{t('chat.toolInput')}</div>
              <pre className="aui-pre">{inputText}{it.inputTruncated ? `\n${t('chat.truncated')}` : ''}</pre>
            </>
          ) : null}
          {it.result ? (
            <>
              <div className="aui-tool-detail-label">{t('chat.toolOutput')}</div>
              <pre className="aui-pre">{it.result}{it.resultTruncated ? `\n${t('chat.truncated')}` : ''}</pre>
            </>
          ) : null}
        </div>
      ) : null}
    </div>
  )
}

const fmtDuration = (ms: number) => (ms < 1000 ? `${Math.round(ms)}ms` : `${(ms / 1000).toFixed(ms < 10_000 ? 1 : 0)}s`)
