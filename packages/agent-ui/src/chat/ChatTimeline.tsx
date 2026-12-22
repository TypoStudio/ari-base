// The conversation, in the shape of Astryx's AI chat template: the person's message is a filled bubble
// on the right, with what they attached above it; the agent's turn is one message under one avatar —
// its text unboxed (a ghost bubble, the full column wide), its thinking as quiet italic text, each
// run of tool calls as one Astryx tool-call list whose rows open into the call's arguments and
// result, a sub-agent as one row holding everything it did, a card for each thing the calls made, and, where the turn ends, a small line saying how
// long it worked. No sender names.
import { memo, useEffect, useId, useMemo, useRef, useState, type ReactNode, type RefObject } from 'react'
import { Button } from '@astryxdesign/core/Button'
import { ChatMessage, ChatMessageBubble, ChatMessageList, ChatMessageMetadata, ChatSystemMessage, ChatToolCalls, type ChatToolCallItem } from '@astryxdesign/core/Chat'
import { IconButton } from '@astryxdesign/core/IconButton'
import { Icon } from '@astryxdesign/core/Icon'
import { Spinner } from '@astryxdesign/core/Spinner'
import { Text } from '@astryxdesign/core/Text'
import { Token } from '@astryxdesign/core/Token'
import { VisuallyHidden } from '@astryxdesign/core/VisuallyHidden'
import { useT, type Translate } from '../i18n/I18n'
import { AgentMarkdown, useUrlContext } from '../markdown/AgentMarkdown'
import { imageDecision } from '../markdown/urlPolicy'
import { diffStats, diffTexts, type DiffLine } from '../permission/diff'
import { DiffView } from '../permission/DiffView'
import { ArtifactCard } from '../artifact/ArtifactPanel'
import { newestArtifacts } from '../artifact/localDocuments'
import type { ChatArtifact, TimelineItem } from '../types'
import { AllowIcon, BotIcon, CopyIcon, DeniedIcon, EffortIcon, FileIcon } from '../icons'
import { copyMessage } from './copyMessage'
import { answerTime, buildBlocks, formatToolInput, subagentNow, subagentSubject, subagentTask, subagentToolCount, toolStatus, toolSubject, toolsSummary, type AgentPart, type ChatBlock, type ToolKind } from './chatLogic'

type ToolItem = Extract<TimelineItem, { kind: 'tool' }>
type Density = 'compact' | 'balanced' | 'spacious'

export interface ChatTimelineProps {
  items: readonly TimelineItem[]
  onResumeUnverified?: () => void
  /** Spacing, by Astryx's chat densities. Default `balanced`. */
  density?: Density
  /** Drawn beside each of the agent's turns. */
  avatar?: ReactNode
  /** What the calls made (`ChatArtifact.callKey` names the call): a card under that call's list. */
  artifacts?: readonly ChatArtifact[]
  onOpenArtifact?: (artifact: ChatArtifact) => void
}

export const ChatTimeline = memo(function ChatTimeline({ items, onResumeUnverified, density = 'balanced', avatar, artifacts, onOpenArtifact }: ChatTimelineProps) {
  const t = useT()
  const streaming = items.some((i) => (i.kind === 'assistant' || i.kind === 'thinking') && i.streaming)
  const blocks = useMemo(() => buildBlocks(items), [items])
  return (
    <ChatMessageList className="aui-timeline" density={density} isStreaming={streaming}>
      {blocks.map((block) => (
        <Block key={block.key} block={block} t={t} avatar={avatar} artifacts={artifacts} onOpenArtifact={onOpenArtifact} onResumeUnverified={onResumeUnverified} />
      ))}
    </ChatMessageList>
  )
})

type BlockProps = { block: ChatBlock; t: Translate } & Pick<ChatTimelineProps, 'avatar' | 'artifacts' | 'onOpenArtifact' | 'onResumeUnverified'>

function Block({ block, t, avatar, artifacts, onOpenArtifact, onResumeUnverified }: BlockProps) {
  if (block.type === 'user') {
    const { item } = block
    // What the person typed, as Markdown, with every line break they made kept.
    return (
      <ChatMessage sender="user">
        {item.attachments?.length ? <SentFiles files={item.attachments} /> : null}
        <Message side="user" text={item.text} t={t}>
          <AgentMarkdown density="compact" hardBreaks>
            {item.text}
          </AgentMarkdown>
        </Message>
      </ChatMessage>
    )
  }
  if (block.type === 'line') {
    return block.item.kind === 'elided' ? (
      <ChatSystemMessage variant="divider" className="aui-turn-end">
        {t('chat.elided')}
      </ChatSystemMessage>
    ) : (
      <ChatSystemMessage className="aui-sys">{block.item.text}</ChatSystemMessage>
    )
  }
  // Why the turn did not finish, if it did not, and how long it worked. A finished turn with no time leaves nothing.
  const end = block.end
  const why = end?.outcome === 'interrupted' ? t('chat.turnInterrupted') : end?.outcome === 'failed' ? t('chat.turnFailed') : null
  const took = end?.durationMs === undefined ? null : t('chat.turnTook', { time: answerTime(end.durationMs, t) })
  const caption = [why, took].filter(Boolean).join(' · ')
  if (!block.parts.length && !caption) return null
  // Under text the line starts where the text does; under anything else, at the message's edge.
  const last = block.parts[block.parts.length - 1]
  const underText = last?.type === 'item' && (last.item.kind === 'assistant' || last.item.kind === 'thinking')
  return (
    <ChatMessage sender="assistant" avatar={block.parts.length ? avatar : undefined} className="aui-turn">
      {block.parts.map((part) => (
        <Part key={part.type === 'item' ? part.item.key : part.key} part={part} t={t} artifacts={artifacts} onOpenArtifact={onOpenArtifact} onResumeUnverified={onResumeUnverified} />
      ))}
      {caption ? <ChatMessageMetadata className="aui-turn-took" data-under-text={underText || undefined} footer={caption} /> : null}
    </ChatMessage>
  )
}

function Part({ part, t, artifacts, onOpenArtifact, onResumeUnverified }: { part: AgentPart; t: Translate } & Pick<ChatTimelineProps, 'artifacts' | 'onOpenArtifact' | 'onResumeUnverified'>) {
  if (part.type === 'tools') return <Tools calls={part.calls} t={t} artifacts={artifacts} onOpenArtifact={onOpenArtifact} />
  if (part.type === 'subagent') return <Subagent call={part.call} t={t} artifacts={artifacts} onOpenArtifact={onOpenArtifact} />
  const { item } = part
  switch (item.kind) {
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
  }
}

/**
 * One bubble and its copy button (shown on hover or focus), which copies the message as it is rendered
 * — rich text, with the Markdown source as the plain-text fallback. The person's is filled and as wide
 * as its text; the agent's is unboxed and takes the column, so a table or a code block has room.
 */
function Message({ side, text, t, copyable = true, children }: { side: 'user' | 'assistant'; text: string; t: Translate; copyable?: boolean; children: ReactNode }) {
  const body = useRef<HTMLDivElement>(null)
  const copy = copyable && text.trim() ? <CopyButton text={text} body={body} t={t} /> : null
  return (
    <div className={`aui-msg-row aui-msg-row-${side}`}>
      {side === 'user' ? copy : null}
      <ChatMessageBubble variant={side === 'user' ? 'filled' : 'ghost'} className={`aui-msg aui-msg-${side}`}>
        <div ref={body}>{children}</div>
      </ChatMessageBubble>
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
          <Token key={i} label={f.name} size="sm" icon={<Icon icon={FileIcon} size="xsm" color="inherit" />} />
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

/**
 * A run of calls as Astryx's tool-call list: one call is a row; several fold under the newest one and
 * open into the list, which is headed by what they were — and is open from the start when one failed.
 * A row opens into the call's arguments and result. Under the list, a card for each thing the calls made.
 */
function Tools({ calls, t, artifacts, onOpenArtifact }: { calls: ToolItem[]; t: Translate } & Pick<ChatTimelineProps, 'artifacts' | 'onOpenArtifact'>) {
  const { failed, breakdown } = toolsSummary(calls)
  // The person's own choice once they make one; until then, open only to show a failure.
  const [open, setOpen] = useState<boolean | undefined>(undefined)
  const label = [...breakdown.map(([k, n]) => t(KIND_KEY[k], { n })), ...(failed ? [t('chat.failedCount', { n: failed })] : [])].join(' · ')
  const made = artifacts?.length ? newestArtifacts(artifacts.filter((a) => calls.some((c) => c.key === a.callKey))) : []
  return (
    <>
      <ChatToolCalls className="aui-tools" calls={calls.map((c) => toCall(c, t))} label={label} isExpanded={open ?? failed > 0} onExpandedChange={setOpen} />
      {made.map((a) => (
        <ChatMessageBubble key={a.id} variant="ghost" width="100%" className="aui-artifact-slot">
          <ArtifactCard artifact={a} onOpen={onOpenArtifact} />
        </ChatMessageBubble>
      ))}
    </>
  )
}

/** The keys of every call a sub-agent made, those of the sub-agents it started included. */
function callKeys(call: ToolItem, into = new Set<string>()): Set<string> {
  for (const c of call.children ?? []) {
    if (c.kind !== 'tool') continue
    into.add(c.key)
    if (c.subagent) callKeys(c, into)
  }
  return into
}

const sameText = (a: string, b: string) => a.replace(/\s+/g, ' ').trim() === b.replace(/\s+/g, ' ').trim()

/** A task this long (in lines or characters) is clamped, with a toggle. */
const TASK_CLAMP_CHARS = 280

/**
 * A sub-agent as one row, in the family of the tool-call list's rows: its state, an agent icon and the
 * word for it, what it was asked in a line, and on the right how much it did. While it runs, a quiet line
 * under the row says what it is doing now; the row itself keeps its height. It opens into the task, the
 * sub-agent's steps in order — its text, its calls as the same tool-call list, a sub-agent it started as
 * the same row — and its result; a failed one is open from the start. Under the row, a card for each
 * thing the sub-agent (or one it started) made.
 */
function Subagent({ call, t, artifacts, onOpenArtifact }: { call: ToolItem; t: Translate } & Pick<ChatTimelineProps, 'artifacts' | 'onOpenArtifact'>) {
  const status = toolStatus(call)
  const failed = status === 'error'
  // The person's own choice once they make one; until then, open only to show a failure.
  const [chosen, setChosen] = useState<boolean | undefined>(undefined)
  const open = chosen ?? failed
  const [longTask, setLongTask] = useState(false)
  const bodyId = useId()
  const label = t('chat.subagent')
  const subject = subagentSubject(call)
  const tools = subagentToolCount(call)
  const now = status === 'running' && !open ? subagentNow(call, label) : null
  // A failed one says why in its row, as a failed call does: the first line of what came back.
  const why = failed ? (call.result ?? '').split('\n').find((l) => l.trim())?.trim() : undefined
  const stateText = t(status === 'running' ? 'chat.subagent.running' : failed ? 'chat.subagent.failed' : 'chat.subagent.done')
  const made = artifacts?.length ? newestArtifacts(artifacts.filter((a) => callKeys(call).has(a.callKey))) : []
  return (
    <div className="aui-sub" data-status={status}>
      <button type="button" className="aui-sub-head" aria-expanded={open} aria-controls={open ? bodyId : undefined} onClick={() => setChosen(!open)}>
        <span className="aui-sub-state" data-status={status}>
          {status === 'running' ? <Spinner size="sm" shade="subtle" aria-hidden="true" /> : <Icon icon={failed ? 'error' : 'success'} size="xsm" color="inherit" />}
          <VisuallyHidden>{why ? `${stateText}: ${why}` : stateText}</VisuallyHidden>
        </span>
        <Icon icon={BotIcon} size="xsm" color="inherit" className="aui-sub-icon" />
        <span className="aui-sub-label">{label}</span>
        {subject ? <span className="aui-sub-subject">{subject}</span> : null}
        {why ? <span className="aui-tool-why">{why}</span> : null}
        <span className="aui-sub-meta">
          {tools ? <span>{t('chat.subagent.tools', { n: tools })}</span> : null}
          {call.durationMs !== undefined && status !== 'running' ? <span>{fmtDuration(call.durationMs)}</span> : null}
        </span>
        <Icon icon="chevronDown" size="xsm" color="inherit" className="aui-sub-chevron" data-open={open || undefined} />
      </button>
      {now ? <div className="aui-sub-now">{now}</div> : null}
      {open ? (
        <div id={bodyId} className="aui-sub-body">
          <SubagentBody call={call} t={t} longTask={longTask} onLongTask={setLongTask} />
        </div>
      ) : null}
      {made.map((a) => (
        <ChatMessageBubble key={a.id} variant="ghost" width="100%" className="aui-artifact-slot">
          <ArtifactCard artifact={a} onOpen={onOpenArtifact} />
        </ChatMessageBubble>
      ))}
    </div>
  )
}

/** What an open sub-agent row holds: the task, the steps in order, what was left out, the result. */
function SubagentBody({ call, t, longTask, onLongTask }: { call: ToolItem; t: Translate; longTask: boolean; onLongTask: (v: boolean) => void }) {
  const task = subagentTask(call)
  const kids = call.children ?? []
  // The result is the sub-agent's last text, as a rule: shown once, under its own label.
  let lastText = -1
  kids.forEach((c, i) => {
    if (c.kind === 'assistant') lastText = i
  })
  const result = call.result?.trim() ? call.result : ''
  const repeated = !!result && lastText >= 0 && sameText((kids[lastText] as { text: string }).text, result)
  const steps = repeated ? kids.filter((_, i) => i !== lastText) : kids
  const clamped = task.length > TASK_CLAMP_CHARS || task.split('\n').length > 4
  // Runs of the sub-agent's own calls stay one tool-call list, as the main agent's do.
  const groups: Array<{ key: string; calls: ToolItem[] } | { key: string; row: TimelineItem }> = []
  for (const c of steps) {
    if (c.kind === 'tool' && !c.subagent) {
      const last = groups[groups.length - 1]
      if (last && 'calls' in last) last.calls.push(c)
      else groups.push({ key: `g:${c.key}`, calls: [c] })
    } else groups.push({ key: c.key, row: c })
  }
  return (
    <>
      {task ? (
        <div className="aui-sub-sec">
          <div className="aui-tool-detail-label">{t('chat.subagent.task')}</div>
          <div className="aui-sub-task" data-clamped={clamped && !longTask ? '' : undefined}>
            {task}
          </div>
          {clamped ? (
            <button type="button" className="aui-sub-more" aria-expanded={longTask} onClick={() => onLongTask(!longTask)}>
              {t(longTask ? 'chat.subagent.less' : 'chat.subagent.more')}
            </button>
          ) : null}
        </div>
      ) : null}
      {call.childrenDropped ? <div className="aui-sub-dropped">{t('chat.subagent.dropped', { n: call.childrenDropped })}</div> : null}
      {groups.map((g) => {
        if ('calls' in g) return <Tools key={g.key} calls={g.calls} t={t} />
        const row = g.row
        if (row.kind === 'tool') return <Subagent key={g.key} call={row} t={t} />
        if (row.kind === 'thinking') return <div key={g.key} className="aui-thinking aui-sub-thinking">{row.text}</div>
        if (row.kind === 'assistant')
          return (
            <div key={g.key} className="aui-sub-text">
              <AgentMarkdown density="compact">{row.text}</AgentMarkdown>
            </div>
          )
        return null
      })}
      {result ? (
        <div className="aui-sub-sec">
          <div className="aui-tool-detail-label">{t('chat.subagent.result')}</div>
          <div className="aui-sub-text">
            <AgentMarkdown density="compact">{result}</AgentMarkdown>
          </div>
        </div>
      ) : null}
    </>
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

/** One call as a row of the list: its name, what it acted on, how it went; its arguments and result open underneath. */
function toCall(it: ToolItem, t: Translate): ChatToolCallItem {
  const status = toolStatus(it)
  const edit = editDiff(it.input)
  const stats = edit ? diffStats(edit) : null
  const inputText = edit ? '' : formatToolInput(it.input)
  // A call that failed says why in its row: the first line of what came back.
  const why = status === 'error' ? (it.result ?? '').split('\n').find((l) => l.trim())?.trim() : undefined
  return {
    key: it.key,
    name: it.name,
    status,
    target: toolSubject(it.input) || undefined,
    additions: stats?.additions,
    deletions: stats?.deletions,
    duration: it.durationMs !== undefined ? fmtDuration(it.durationMs) : undefined,
    errorMessage: why,
    // The list says a call's state by its icon, and in words to a screen reader; why it failed is ours to add.
    stats: why ? <span className="aui-tool-why">{why}</span> : undefined,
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

const fmtDuration = (ms: number) => (ms < 1000 ? `${Math.round(ms)}ms` : `${(ms / 1000).toFixed(ms < 10_000 ? 1 : 0)}s`)
