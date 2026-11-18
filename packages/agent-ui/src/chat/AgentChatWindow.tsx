// The conversation: status strip, messages with streamed Markdown and tool rows, the bars that
// block or explain (sign-in, ended, offline, denied tools), pending approvals, and the composer with
// attachments and runner / model / effort / permission pickers. Behaviour of AgentLiveDialog.vue
// without its issue header, issue side panel, comments and plugin panel.
//
// Scrolling: our StickToBottom is the only follower. ChatLayout's own follower is pointed at an inert
// element (its scrollRef) and its scroll button is hidden; the real scroller is ours, around the
// layout, inside a frame whose `contain: paint` holds ChatLayout's fixed dock at the frame's bottom.
import { useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { ChatLayout } from '@astryxdesign/core/Chat'
import { Badge } from '@astryxdesign/core/Badge'
import { Banner } from '@astryxdesign/core/Banner'
import { Button } from '@astryxdesign/core/Button'
import { EmptyState } from '@astryxdesign/core/EmptyState'
import { HStack } from '@astryxdesign/core/HStack'
import { MoreMenu } from '@astryxdesign/core/MoreMenu'
import { Icon } from '@astryxdesign/core/Icon'
import { Selector } from '@astryxdesign/core/Selector'
import { Spinner } from '@astryxdesign/core/Spinner'
import { StatusDot } from '@astryxdesign/core/StatusDot'
import { Text } from '@astryxdesign/core/Text'
import { Tooltip } from '@astryxdesign/core/Tooltip'
import { isMessageKey, useT, type MessageKey } from '../i18n/I18n'
import { useStickToBottom } from '../follow/useStickToBottom'
import { PermissionBox } from '../permission/PermissionBox'
import { TargetStatusChip, isOffline } from '../status/TargetStatusChip'
import type { AttachmentChipView, ChatSessionView, PermissionRequestView, RunnerOption, TargetMetricsView, TargetStatus, TimelineItem } from '../types'
import { AgentComposer } from './AgentComposer'
import { ChatTimeline } from './ChatTimeline'
import { canPromptSession, compactTokens, contextLevel, effortLevelsFor, elapsed, isAlive, lastActivity, PERMISSION_MODES } from './chatLogic'

export interface AgentChatWindowProps {
  session: ChatSessionView
  items: readonly TimelineItem[]
  permissions?: PermissionRequestView[]
  runners?: RunnerOption[]
  target?: { status: TargetStatus; metrics?: TargetMetricsView | null }
  /** Show the title in the status strip (off inside a FloatingWindow, whose title bar has it). */
  showTitle?: boolean
  /** Controlled draft; omit to keep it inside. */
  draft?: string
  onDraftChange?: (draft: string) => void
  attachments?: AttachmentChipView[]
  canAttach?: boolean
  onAddFiles?: (files: File[]) => void
  onRemoveAttachment?: (key: string) => void

  onSend: (text: string) => Promise<void> | void
  onInterrupt?: () => void
  onEndSession?: () => void
  onCompact?: () => void
  onResume?: () => Promise<void> | void
  onAuthenticate?: (methodId: string) => Promise<void> | void
  onReconnect?: () => Promise<void> | void
  onPickRunner?: (runnerId: string) => void
  onPickModel?: (model: string) => void
  onPickEffort?: (effort: string) => void
  onPickMode?: (mode: string) => void
  /** Grant a mode after stream-json denials and continue the turn. */
  onGrantMode?: (mode: string, tools: string[]) => Promise<void> | void
  onRespondPermission?: (requestId: string, optionId: string, answers?: Record<string, string>) => Promise<void> | void
  onLoadOlder?: () => void
  formatError?: (e: unknown) => string
  density?: 'compact' | 'balanced'
  /** Epoch ms for the elapsed timer and expiry; ticks by itself when omitted. */
  now?: number
}

const NEAR_TOP_PX = 120

export function AgentChatWindow(props: AgentChatWindowProps) {
  const t = useT()
  const { session, items } = props
  const scrollerRef = useRef<HTMLDivElement>(null)
  const inertRef = useRef<HTMLDivElement>(null)
  const { attached, jumpToBottom } = useStickToBottom(scrollerRef)

  // An uncontrolled draft belongs to its session (reset during render when the session changes).
  const [innerDraft, setInnerDraft] = useState({ sid: session.id, text: '' })
  if (innerDraft.sid !== session.id) setInnerDraft({ sid: session.id, text: '' })
  const draft = props.draft ?? (innerDraft.sid === session.id ? innerDraft.text : '')
  const setDraft = useCallback(
    (v: string) => (props.onDraftChange ? props.onDraftChange(v) : setInnerDraft({ sid: session.id, text: v })),
    [props.onDraftChange, session.id],
  )

  const running = session.status === 'running'
  const alive = isAlive(session)
  const offline = isOffline(props.target?.status)
  const canPrompt = canPromptSession(session)
  const permissions = props.permissions ?? []
  const blocked = running && permissions.length > 0
  const now = useNow(props.now, running)

  // Older history: load while near the top, and keep the view where it was as rows arrive above it.
  const restore = useRef<number | null>(null)
  const onScroll = () => {
    const el = scrollerRef.current
    if (!el || session.olderHistory !== true || !props.onLoadOlder) return
    // Not guarded by `restore`: a load that settled without changing anything leaves it stale.
    if (el.scrollTop <= NEAR_TOP_PX) {
      restore.current = el.scrollHeight - el.scrollTop
      props.onLoadOlder()
    }
  }
  useLayoutEffect(() => {
    const el = scrollerRef.current
    if (!el || restore.current === null || session.olderHistory === 'loading') return
    el.scrollTop = el.scrollHeight - restore.current
    restore.current = null
  }, [items, session.olderHistory])

  // Denials that were already there when the window opened do not raise the bar.
  // Denials raise the grant bar only when they come after the last row seen when the window opened
  // (or the bar was dismissed). Older history loaded above, and a switch to another session, raise nothing.
  const lastKey = items.length ? items[items.length - 1]!.key : null
  const [ack, setAck] = useState({ sid: session.id, after: lastKey })
  if (ack.sid !== session.id) setAck({ sid: session.id, after: lastKey })
  const ackIndex = ack.sid !== session.id ? items.length : ack.after === null ? -1 : items.findIndex((i) => i.key === ack.after)
  const newDenied = items
    .slice(ackIndex < 0 && ack.after !== null ? items.length : ackIndex + 1)
    .filter((i): i is Extract<TimelineItem, { kind: 'denied' }> => i.kind === 'denied')

  const agentName = props.runners?.find((r) => r.id === session.runnerId)?.name
  const activity = lastActivity(items)

  const dockExtras: ReactNode[] = []
  if (offline && props.target)
    dockExtras.push(
      <Banner
        key="offline"
        status="error"
        title={t('chat.offline')}
        endContent={props.onReconnect ? <ReconnectButton onReconnect={props.onReconnect} /> : undefined}
      />,
    )
  // What the agent is blocked on goes at the end of the conversation, not in the dock: a diff can be
  // tall, and the follower keeps the end in view while it is attached.
  const blockers: ReactNode[] = []
  if (permissions.length && props.onRespondPermission)
    blockers.push(<PermissionBox key="perm" requests={permissions} onRespond={props.onRespondPermission} now={props.now} formatError={props.formatError} />)
  if (newDenied.length && props.onGrantMode)
    blockers.push(
      <DeniedBar
        key={`denied:${[...new Set(newDenied.map((d) => d.toolName))].join(',')}`}
        tools={[...new Set(newDenied.map((d) => d.toolName))]}
        current={session.permissionMode ?? ''}
        onGrant={props.onGrantMode}
        onDismiss={() => setAck({ sid: session.id, after: lastKey })}
      />,
    )
  if (session.authMethods?.length)
    dockExtras.push(
      <Banner
        key="auth"
        status="warning"
        title={t('chat.authTitle')}
        description={session.error || t('chat.authHint')}
        collapsible={false}
        endContent={
          <HStack gap={2}>
            {session.authMethods.map((m) => (
              <AsyncButton key={m.id} label={m.name} onClick={() => props.onAuthenticate?.(m.id)} />
            ))}
          </HStack>
        }
      />,
    )
  else if (!alive)
    dockExtras.push(
      <Banner
        key="ended"
        status="info"
        title={session.revivesOnPrompt ? t('chat.endedRevivable') : session.resumable ? t('chat.endedResumable') : t('chat.ended')}
        endContent={session.resumable && !session.revivesOnPrompt && props.onResume ? <AsyncButton label={t('chat.resume')} onClick={props.onResume} /> : undefined}
      />,
    )

  const workBar =
    alive && !session.authMethods?.length ? (
      <span className="aui-workbar" data-testid="work-bar">
        {blocked ? (
          <>
            <StatusDot variant="warning" label={t('chat.blocked')} />
            <span>{t('chat.blocked')}</span>
          </>
        ) : running ? (
          <>
            <Spinner size="sm" />
            <span>{activity?.kind === 'tool' ? t('chat.runningTool', { tool: activity.name }) : activity?.kind === 'thinking' ? t('chat.thinking') : t('chat.working')}</span>
          </>
        ) : session.awaitingReply ? (
          <>
            <Spinner size="sm" />
            <span>{t('chat.awaiting')}</span>
          </>
        ) : (
          <span>{t('chat.idleHint')}</span>
        )}
        {running && session.turnStartedAt ? <span className="aui-mono">{elapsed(now - session.turnStartedAt)}</span> : null}
      </span>
    ) : null

  return (
    <div className="aui-chat" data-testid="agent-chat">
      <StatusStrip {...props} showTitle={props.showTitle ?? true} />
      <div className="aui-chat-frame">
        <div className="aui-chat-scroller" ref={scrollerRef} onScroll={onScroll} data-testid="chat-scroller">
          {session.olderHistory === 'loading' ? (
            <div className="aui-older">
              <Spinner size="sm" /> {t('chat.loadingOlder')}
            </div>
          ) : session.olderHistory === true && props.onLoadOlder ? (
            <div className="aui-older">
              <Button label={t('chat.loadOlder')} size="sm" variant="ghost" onClick={props.onLoadOlder} />
            </div>
          ) : null}
          <ChatLayout
            density={props.density}
            scrollRef={inertRef}
            scrollButton={null}
            emptyState={<EmptyState title={t('chat.emptyTitle')} description={t('chat.emptyHint')} isCompact />}
            composer={
              <div className="aui-dock">
                {dockExtras.length ? <div className="aui-dock-extras">{dockExtras}</div> : null}
                <AgentComposer
                  key={session.id}
                  draft={draft}
                  onDraftChange={setDraft}
                  onSend={props.onSend}
                  onInterrupt={props.onInterrupt}
                  canPrompt={canPrompt}
                  offline={offline}
                  running={running}
                  placeholder={running ? t('chat.placeholderRunning') : undefined}
                  attachments={props.attachments}
                  canAttach={props.canAttach}
                  onAddFiles={props.onAddFiles}
                  onRemoveAttachment={props.onRemoveAttachment}
                  headerContext={workBar}
                  footerActions={<Pickers {...props} canPrompt={canPrompt} />}
                  formatError={props.formatError}
                  density={props.density}
                />
              </div>
            }
          >
            {/* ChatLayout shows its empty state only for null/false/[] children, so nothing at all when there is nothing. */}
            {items.length || blockers.length ? (
              <>
                {items.length ? <ChatTimeline items={items} agentName={agentName} density={props.density} onResumeUnverified={session.resumable ? () => void props.onResume?.() : undefined} /> : null}
                {blockers.length ? <div className="aui-blockers">{blockers}</div> : null}
              </>
            ) : null}
          </ChatLayout>
        </div>
        {!attached ? (
          <div className="aui-jump">
            <Button label={t('chat.jumpToLatest')} size="sm" variant="secondary" elevation="med" icon={<Icon icon="arrowDown" />} onClick={jumpToBottom} />
          </div>
        ) : null}
      </div>
      <div ref={inertRef} hidden />
    </div>
  )
}

const STATUS_KEY: Record<ChatSessionView['status'], MessageKey> = {
  starting: 'status.starting',
  idle: 'status.idle',
  running: 'status.running',
  exited: 'status.exited',
  failed: 'status.failed',
}
const STATUS_DOT = { starting: 'accent', idle: 'success', running: 'accent', exited: 'neutral', failed: 'error' } as const

function StatusStrip(props: AgentChatWindowProps & { showTitle: boolean }) {
  const t = useT()
  const { session } = props
  const label = session.awaitingReply && session.status !== 'running' ? t('status.awaiting') : t(STATUS_KEY[session.status])
  const title = session.title || session.context?.title
  const alive = isAlive(session)
  const menu = [
    ...(alive && session.protocol === 'stream-json' && props.onCompact ? [{ label: t('chat.compact'), onClick: props.onCompact, isDisabled: session.status === 'running' }] : []),
    ...(alive && props.onEndSession ? [{ label: t('chat.endSession'), onClick: props.onEndSession }] : []),
  ]
  return (
    <div className="aui-strip" data-testid="chat-strip">
      {props.showTitle && title ? (
        <span className="aui-strip-title" title={title}>
          {title}
        </span>
      ) : null}
      <Badge
        variant="neutral"
        label={label}
        icon={<StatusDot variant={STATUS_DOT[session.status]} label={label} isPulsing={session.status === 'running' || !!session.awaitingReply} />}
      />
      {props.target ? <TargetStatusChip status={props.target.status} metrics={props.target.metrics} onReconnect={props.onReconnect} /> : null}
      {session.contextTokens ? (
        <Tooltip content={t('chat.contextTip')}>
          <span className="aui-ctx" data-level={contextLevel(session.contextTokens, session.contextWindow)} tabIndex={0}>
            {compactTokens(session.contextTokens)}
            {session.contextWindow ? ` / ${compactTokens(session.contextWindow)}` : ''}
          </span>
        </Tooltip>
      ) : null}
      {session.protocol ? (
        <Tooltip content={t(session.protocol === 'acp' ? 'chat.protocolAsksTip' : 'chat.protocolReportsTip')}>
          <span className="aui-chip-anchor" tabIndex={0}>
            <Badge variant="neutral" label={t(session.protocol === 'acp' ? 'chat.protocolAsks' : 'chat.protocolReports')} />
          </span>
        </Tooltip>
      ) : null}
      {props.showTitle && title ? null : <span className="aui-strip-spacer" />}
      {menu.length ? <MoreMenu label={t('common.more')} size="sm" alignment="end" items={menu} /> : null}
    </div>
  )
}

/** A runner's own effort value the app passed through has no wording here; it is shown as itself. */
function effortLabel(effort: string, t: ReturnType<typeof useT>): string {
  const key = `effort.${effort}`
  return isMessageKey(key) ? t(key) : effort
}

function Pickers(props: AgentChatWindowProps & { canPrompt: boolean }) {
  const t = useT()
  const { session, runners = [], canPrompt } = props
  const protocol = session.protocol ?? runners.find((r) => r.id === session.runnerId)?.protocol ?? null
  const runner = runners.find((r) => r.id === session.runnerId)
  const runnerChoices = runner ? runners.filter((r) => r.protocol) : [{ id: session.runnerId, name: session.runnerId, models: [] }, ...runners.filter((r) => r.protocol)]
  const models = [...new Set([...(runner?.models ?? []), ...(session.model ? [session.model] : [])])]
  const efforts = canPrompt ? [...new Set([...effortLevelsFor(protocol), ...(session.effort ? [session.effort] : [])])] : []
  const modes = session.modes?.length ? session.modes.map((m) => ({ value: m.id, label: m.name || m.id })) : PERMISSION_MODES.map((m) => ({ value: m, label: m ? t(`mode.${m}`) : t('mode.default') }))
  const canSetModel = canPrompt && protocol === 'stream-json' && !!props.onPickModel
  return (
    <HStack gap={1} vAlign="center" wrap="wrap">
      {runnerChoices.length > 1 && props.onPickRunner ? (
        <Selector size="sm" variant="ghost" label={t('chat.runner')} isLabelHidden value={session.runnerId} options={runnerChoices.map((r) => ({ value: r.id, label: r.name }))} onChange={props.onPickRunner} isDisabled={!canPrompt} />
      ) : runner ? (
        <Text type="supporting">{runner.name}</Text>
      ) : null}
      {canSetModel ? (
        <Selector
          size="sm"
          variant="ghost"
          label={t('chat.model')}
          isLabelHidden
          value={session.model}
          options={[{ value: '', label: t('chat.modelDefault') }, ...models.map((m) => ({ value: m, label: m }))]}
          onChange={(v) => props.onPickModel?.(v)}
        />
      ) : (
        <Text type="supporting">{session.model || t('chat.modelDefault')}</Text>
      )}
      {efforts.length && props.onPickEffort ? (
        <Selector
          size="sm"
          variant="ghost"
          label={t('chat.effort')}
          isLabelHidden
          value={session.effort ?? ''}
          options={[{ value: '', label: t('chat.effortDefault') }, ...efforts.map((e) => ({ value: e, label: effortLabel(e, t) }))]}
          onChange={(v) => v !== (session.effort ?? '') && props.onPickEffort?.(v)}
        />
      ) : null}
      {canPrompt && props.onPickMode ? (
        <Selector size="sm" variant="ghost" label={t('chat.mode')} isLabelHidden value={session.permissionMode ?? ''} options={modes} onChange={props.onPickMode} />
      ) : null}
    </HStack>
  )
}

/** Stream-json denials: what to grant so the agent can go on (AgentLiveDialog `suggestedPermissionMode`). */
export function suggestedMode(tools: string[], current: string): string {
  if (current === 'bypassPermissions' || current === 'auto') return 'bypassPermissions'
  if (tools.length && tools.every((x) => /^(Edit|MultiEdit|Write|NotebookEdit)$/.test(x))) return 'acceptEdits'
  return 'auto'
}

function DeniedBar({ tools, current, onGrant, onDismiss }: { tools: string[]; current: string; onGrant: NonNullable<AgentChatWindowProps['onGrantMode']>; onDismiss: () => void }) {
  const t = useT()
  const [mode, setMode] = useState(() => suggestedMode(tools, current))
  return (
    <Banner
      status="warning"
      title={t('chat.deniedTitle')}
      description={t('chat.deniedHint', { tools: tools.join(', ') })}
      isDismissable
      onDismiss={onDismiss}
      dismissLabel={t('common.dismiss')}
      endContent={
        <HStack gap={2} vAlign="center">
          <Selector
            size="sm"
            label={t('chat.mode')}
            isLabelHidden
            value={mode}
            options={PERMISSION_MODES.filter((m) => m && m !== 'dontAsk').map((m) => ({ value: m, label: t(`mode.${m}` as MessageKey) }))}
            onChange={setMode}
          />
          <AsyncButton
            label={t('chat.grant')}
            variant="primary"
            isDisabled={mode === current}
            onClick={async () => {
              await onGrant(mode, tools)
              onDismiss()
            }}
          />
        </HStack>
      }
    />
  )
}

function AsyncButton({ label, onClick, variant = 'secondary', isDisabled }: { label: string; onClick: () => Promise<void> | void; variant?: 'primary' | 'secondary'; isDisabled?: boolean }) {
  const [busy, setBusy] = useState(false)
  return (
    <Button
      label={label}
      size="sm"
      variant={variant}
      isLoading={busy}
      isDisabled={isDisabled}
      onClick={async () => {
        setBusy(true)
        try {
          await onClick()
        } catch {
          // The host reports its own failures; the button just stops spinning.
        } finally {
          setBusy(false)
        }
      }}
    />
  )
}

function ReconnectButton({ onReconnect }: { onReconnect: () => Promise<void> | void }) {
  const t = useT()
  return <AsyncButton label={t('target.reconnect')} onClick={onReconnect} />
}

function useNow(fixed: number | undefined, ticking: boolean): number {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    if (fixed !== undefined || !ticking) return
    const id = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(id)
  }, [fixed, ticking])
  return fixed ?? now
}
