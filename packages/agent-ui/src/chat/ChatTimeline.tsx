// The conversation rows. Consecutive agent rows (text, thinking, tool calls) share one assistant
// message, so a turn reads as one block; user messages are bubbles on the other side.
import { memo, type ReactNode } from 'react'
import { ChatMessage, ChatMessageBubble, ChatMessageList, ChatSystemMessage, ChatToolCalls, type ChatToolCallItem } from '@astryxdesign/core/Chat'
import { Button } from '@astryxdesign/core/Button'
import { Icon } from '@astryxdesign/core/Icon'
import { Text } from '@astryxdesign/core/Text'
import { useT, type Translate } from '../i18n/I18n'
import { AgentMarkdown, useUrlContext } from '../markdown/AgentMarkdown'
import { imageDecision } from '../markdown/urlPolicy'
import { diffStats, diffTexts, type DiffLine } from '../permission/diff'
import { DiffView } from '../permission/DiffView'
import type { TimelineItem } from '../types'
import { buildRows, formatToolInput, looksLikeMarkdown, toolStatus, toolSubject, type ChatRow, type ToolKind } from './chatLogic'

type ToolItem = Extract<TimelineItem, { kind: 'tool' }>

export interface ChatTimelineProps {
  items: readonly TimelineItem[]
  /** Name over the agent's messages (the runner or account label). */
  agentName?: string
  onResumeUnverified?: () => void
  density?: 'compact' | 'balanced'
}

export const ChatTimeline = memo(function ChatTimeline({ items, agentName, onResumeUnverified, density = 'balanced' }: ChatTimelineProps) {
  const t = useT()
  const rows = buildRows(items)
  const blocks: ReactNode[] = []
  let agentRun: ChatRow[] = []
  const flushAgent = () => {
    if (!agentRun.length) return
    const run = agentRun
    agentRun = []
    blocks.push(
      <ChatMessage key={`a:${firstItemKey(run[0]!)}`} sender="assistant" name={agentName}>
        {run.map((r) => (
          <AgentRow key={rowKey(r)} row={r} t={t} />
        ))}
      </ChatMessage>,
    )
  }
  for (const r of rows) {
    if (r.type === 'toolGroup' || ['assistant', 'thinking', 'tool'].includes(r.item.kind)) {
      agentRun.push(r)
      continue
    }
    flushAgent()
    const it = r.item
    blocks.push(<OtherRow key={it.key} item={it} t={t} onResumeUnverified={onResumeUnverified} />)
  }
  flushAgent()
  const streaming = items.some((i) => (i.kind === 'assistant' || i.kind === 'thinking') && i.streaming)
  return (
    <ChatMessageList density={density} isStreaming={streaming}>
      {blocks}
    </ChatMessageList>
  )
})

const rowKey = (r: ChatRow) => (r.type === 'toolGroup' ? r.key : r.item.key)
/** The first underlying item's key: stays the same when that call is later folded into a group. */
const firstItemKey = (r: ChatRow) => (r.type === 'toolGroup' ? r.calls[0]!.key : r.item.key)

function AgentRow({ row, t }: { row: ChatRow; t: Translate }) {
  if (row.type === 'toolGroup') {
    return (
      <ChatMessageBubble variant="ghost" width="100%">
        <ChatToolCalls calls={row.calls.map((c) => toolCall(c, t))} label={groupLabel(row.breakdown, row.failed, t)} />
      </ChatMessageBubble>
    )
  }
  const it = row.item
  if (it.kind === 'tool')
    return (
      <ChatMessageBubble variant="ghost" width="100%">
        <ChatToolCalls calls={[toolCall(it, t)]} />
      </ChatMessageBubble>
    )
  if (it.kind === 'thinking')
    return (
      <ChatMessageBubble variant="ghost" width="100%">
        <div className="aui-thinking">
          <span className="aui-thinking-label">{t('chat.thinking')}</span> {it.text}
        </div>
      </ChatMessageBubble>
    )
  if (it.kind === 'assistant')
    return (
      <ChatMessageBubble variant="ghost" width="100%">
        <AgentMarkdown isStreaming={it.streaming}>{it.text}</AgentMarkdown>
      </ChatMessageBubble>
    )
  return null
}

function OtherRow({ item, t, onResumeUnverified }: { item: TimelineItem; t: Translate; onResumeUnverified?: () => void }) {
  switch (item.kind) {
    case 'user':
      return (
        <ChatMessage sender="user">
          <ChatMessageBubble>
            {looksLikeMarkdown(item.text) ? <AgentMarkdown density="compact">{item.text}</AgentMarkdown> : <span className="aui-pre-wrap">{item.text}</span>}
            {item.attachments?.length ? <SentFiles files={item.attachments} /> : null}
          </ChatMessageBubble>
        </ChatMessage>
      )
    case 'turnEnd':
      return item.outcome === 'interrupted' || item.outcome === 'failed' ? (
        <ChatSystemMessage variant="divider">{t(item.outcome === 'interrupted' ? 'chat.turnInterrupted' : 'chat.turnFailed')}</ChatSystemMessage>
      ) : null
    case 'error':
      return (
        <div className="aui-row-error" role="alert">
          <Icon icon="error" size="sm" color="error" />
          <span className="aui-pre-wrap">{item.text}</span>
        </div>
      )
    case 'denied':
      return (
        <ChatSystemMessage icon={<Icon icon="warning" size="sm" color="warning" />}>
          {t('chat.denied', { tool: item.toolName })}
          {item.text ? ` — ${item.text}` : ''}
        </ChatSystemMessage>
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
      return <ChatSystemMessage variant="divider">{t('chat.elided')}</ChatSystemMessage>
    case 'notice':
      return <ChatSystemMessage>{item.text}</ChatSystemMessage>
    default:
      return null
  }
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

function groupLabel(breakdown: Array<[ToolKind, number]>, failed: number, t: Translate): string {
  const parts = breakdown.map(([k, n]) => t(KIND_KEY[k], { n }))
  if (failed) parts.push(t('chat.failedCount', { n: failed }))
  return parts.join(' · ')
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

function toolCall(it: ToolItem, t: Translate): ChatToolCallItem {
  const status = toolStatus(it)
  const edit = editDiff(it.input)
  const stats = edit ? diffStats(edit) : null
  const inputText = edit ? '' : formatToolInput(it.input)
  return {
    key: it.key,
    name: it.name,
    target: toolSubject(it.input) || undefined,
    status,
    duration: it.durationMs !== undefined ? fmtDuration(it.durationMs) : undefined,
    additions: stats?.additions,
    deletions: stats?.deletions,
    errorMessage: status === 'error' ? firstLine(it.result) : undefined,
    resultDetail:
      edit || inputText || it.result ? (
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
      ) : undefined,
  }
}

const firstLine = (s?: string) => (s ? (s.split('\n').find((l) => l.trim()) ?? '').slice(0, 160) : undefined)
const fmtDuration = (ms: number) => (ms < 1000 ? `${Math.round(ms)}ms` : `${(ms / 1000).toFixed(ms < 10_000 ? 1 : 0)}s`)
