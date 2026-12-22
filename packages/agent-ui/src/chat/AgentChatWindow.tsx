// The conversation, laid out as Astryx's AI chat template is: the transcript in one column on the
// window's surface, the composer docked under it, and, when something the conversation made is open,
// a panel at its side (`artifact/ArtifactPanel`). What the template has no place for is kept from
// AgentLiveDialog.vue: a header bar (title, status pill, chips, labelled buttons), and above the
// composer what blocks or explains (offline, sign-in, ended, denied tools) and the pending approvals.
//
// Not Astryx's ChatLayout: it follows the stream by itself, and our StickToBottom is the only
// follower here, on the transcript's own scroller (older history is prepended under it).
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { Activity, Aperture, Atom, Blocks, BrainCircuit, Circle, CircleDot, ClipboardList, Diamond, Flame, FolderCheck, FolderClock, FolderClosed, FolderCog, FolderHeart, FolderInput, FolderKanban, FolderKey, FolderLock, FolderOpen, FolderSearch, FolderSymlink, FolderSync, FolderTree, FolderX, Gem, Hexagon, Leaf, Lightbulb, Moon, Orbit, Pencil, ShieldAlert, ShieldCheck, ShieldOff, Sparkle, Star, Sun, Triangle, Zap } from 'lucide-react'
import { Badge } from '@astryxdesign/core/Badge'
import { Button } from '@astryxdesign/core/Button'
import { Icon, type IconType } from '@astryxdesign/core/Icon'
import { IconButton } from '@astryxdesign/core/IconButton'
import { Selector } from '@astryxdesign/core/Selector'
import { Spinner } from '@astryxdesign/core/Spinner'
import { Tooltip } from '@astryxdesign/core/Tooltip'
import { isMessageKey, useT, type MessageKey } from '../i18n/I18n'
import { useStickToBottom } from '../follow/useStickToBottom'
import { SMALL, SMALL_DANGER } from '../buttonStyle'
import { BotIcon, CompactIcon, EffortIcon, FolderIcon, OlderIcon, PowerIcon, RefreshIcon, ResumeIcon, ShieldIcon, SignInIcon, SparkIcon } from '../icons'
import { PermissionBox } from '../permission/PermissionBox'
import { TargetStatusChip, isOffline } from '../status/TargetStatusChip'
import { ArtifactDialog, ArtifactPanel, useArtifactText } from '../artifact/ArtifactPanel'
import { localDocuments } from '../artifact/localDocuments'
import type { ArtifactText, AttachmentChipView, ChatArtifact, ChatSessionView, PermissionRequestView, RunnerOption, TargetMetricsView, TargetStatus, TimelineItem } from '../types'
import { AgentComposer } from './AgentComposer'
import { ChatTimeline } from './ChatTimeline'
import { canPromptSession, compactTokens, contextLevel, effortLevelsFor, elapsed, isAlive, lastActivity, PERMISSION_MODES, permissionModesFor } from './chatLogic'
import { VendorMark, vendorOf } from './vendor'

export interface AgentChatWindowProps {
  session: ChatSessionView
  items: readonly TimelineItem[]
  permissions?: PermissionRequestView[]
  runners?: RunnerOption[]
  target?: { status: TargetStatus; metrics?: TargetMetricsView | null }
  /** Show the title in the header bar (off inside a FloatingWindow, whose title bar has it). */
  showTitle?: boolean
  /**
   * A conversation that has not started: `session` holds the choices made so far (`runnerId` '' is
   * the default runner), every picker is open, and there is no status and no session action. The
   * host starts it on the first `onSend`.
   */
  isDraft?: boolean
  /** A folder change is being committed; wait before starting or sending. */
  folderChanging?: boolean
  /** Shown in place of the transcript while it is empty. */
  emptyState?: ReactNode
  /** Right above the message box: what goes with the next message (the small chat's quoted line). */
  aboveComposer?: ReactNode
  /** Controlled draft; omit to keep it inside. */
  draft?: string
  onDraftChange?: (draft: string) => void
  attachments?: AttachmentChipView[]
  canAttach?: boolean
  onAddFiles?: (files: File[]) => void
  onRemoveAttachment?: (key: string) => void
  /** Work folders to choose from, with `onPickFolder`: a picker in the composer bar. '' is the default folder. */
  folders?: Array<{ id: string; label: string }>
  folderId?: string
  onPickFolder?: (folderId: string) => void
  onChooseFolder?: () => void
  /** The work folder's name, shown in the bar and not chosen there (no `onPickFolder`). */
  folderLabel?: string
  /** @deprecated Pickers are always icons; their tooltip and accessible name contain the value. */
  iconPickers?: boolean
  /** The message box is `extra` CSS px taller than at rest, for the lines of its text. */
  onComposerGrow?: (extra: number) => void
  /**
   * What the conversation made, for the cards in the transcript and the panel at its side: a
   * function from the rows to the artifacts, each naming the tool row it came from. Default
   * `localDocuments` — the Markdown and text files the agent wrote with a file tool. `false`: no
   * cards and no panel. Give a stable function (not one made on every render).
   */
  artifacts?: false | ((items: readonly TimelineItem[]) => ChatArtifact[])
  /**
   * Reads an artifact that names a local file (`path`) as the file is now. Without it the panel shows
   * what the tool call carried, which the app cuts when long.
   */
  onReadArtifact?: (artifact: ChatArtifact) => Promise<ArtifactText>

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
/** Under this width there is one column: an artifact opens over the window instead of beside the conversation. Also in agent-ui.css. */
const ONE_COLUMN_MAX_PX = 767

export function AgentChatWindow(props: AgentChatWindowProps) {
  const t = useT()
  const { session, items } = props
  const scrollerRef = useRef<HTMLDivElement>(null)
  const { attached, jumpToBottom, hold } = useStickToBottom(scrollerRef)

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
  const canPrompt = canPromptSession(session) && !props.folderChanging
  const permissions = props.permissions ?? []
  const blocked = running && permissions.length > 0
  const now = useNow(props.now, running)

  // Older history: load while near the top, and keep the view where it was as rows arrive above it.
  const restore = useRef<{ sessionId: string; distance: number } | null>(null)
  const loadOlder = () => {
    const el = scrollerRef.current
    if (!el || session.olderHistory !== true || !props.onLoadOlder) return
    hold()
    restore.current = { sessionId: session.id, distance: el.scrollHeight - el.scrollTop }
    props.onLoadOlder()
  }
  const onScroll = () => {
    const el = scrollerRef.current
    if (!el || session.olderHistory !== true || !props.onLoadOlder) return
    // Not guarded by `restore`: a load that settled without changing anything leaves it stale.
    if (el.scrollTop <= NEAR_TOP_PX) {
      loadOlder()
    }
  }
  useLayoutEffect(() => {
    const el = scrollerRef.current
    if (!el || restore.current === null) return
    if (restore.current.sessionId !== session.id) {
      restore.current = null
      return
    }
    if (session.olderHistory === 'loading') return
    el.scrollTop = el.scrollHeight - restore.current.distance
    restore.current = null
  }, [items, session.id, session.olderHistory])

  // Denials raise the grant bar only when they come after the last row seen when the window opened
  // (or the bar was dismissed). Older history loaded above, and a switch to another session, raise nothing.
  const lastKey = items.length ? items[items.length - 1]!.key : null
  const [ack, setAck] = useState({ sid: session.id, after: lastKey })
  if (ack.sid !== session.id) setAck({ sid: session.id, after: lastKey })
  const ackIndex = ack.sid !== session.id ? items.length : ack.after === null ? -1 : items.findIndex((i) => i.key === ack.after)
  const newDenied = items
    .slice(ackIndex < 0 && ack.after !== null ? items.length : ackIndex + 1)
    .filter((i): i is Extract<TimelineItem, { kind: 'denied' }> => i.kind === 'denied')

  // What the conversation made. The panel shows the newest state of the one that is open, and opens
  // by itself for one made while the person watches — a turn running, two columns of room — never for
  // what was already there, or for another conversation's.
  const rootRef = useRef<HTMLDivElement>(null)
  const findArtifacts = props.artifacts === false ? null : (props.artifacts ?? localDocuments)
  const artifacts = useMemo(() => (findArtifacts ? findArtifacts(items) : []), [findArtifacts, items])
  const [opened, setOpened] = useState<{ sid: string; id: string; over: boolean } | null>(null)
  const twoColumns = () => (rootRef.current?.offsetWidth ?? Infinity) > ONE_COLUMN_MAX_PX
  const openArtifact = useCallback((a: ChatArtifact) => setOpened({ sid: session.id, id: a.id, over: !twoColumns() }), [session.id])
  const seen = useRef<{ sid: string; keys: Set<string> } | null>(null)
  useEffect(() => {
    const keys = new Set(artifacts.map((a) => a.callKey))
    const before = seen.current?.sid === session.id ? seen.current.keys : null
    seen.current = { sid: session.id, keys }
    if (!before || !running) return
    const fresh = artifacts.filter((a) => !before.has(a.callKey))
    if (fresh.length && twoColumns()) setOpened({ sid: session.id, id: fresh[fresh.length - 1]!.id, over: false })
  }, [artifacts, session.id, running])
  const shown = opened?.sid === session.id ? artifacts.filter((a) => a.id === opened.id).pop() : undefined
  const artifactView = useArtifactText(shown, props.onReadArtifact, props.formatError)
  const closeArtifact = () => setOpened(null)

  const activity = lastActivity(items)

  // What blocks or explains sits in the footer, above the composer: the newest thing asked of the
  // user is next to where they answer, and the transcript keeps its place.
  const blockers: ReactNode[] = []
  if (offline && props.target)
    blockers.push(
      <Notice key="offline" tone="error" isAlert title={t('chat.offline')}>
        {props.onReconnect ? <ReconnectButton onReconnect={props.onReconnect} /> : null}
      </Notice>,
    )
  if (session.authMethods?.length)
    blockers.push(
      <Notice key="auth" tone="warning" title={t('chat.authTitle')} text={session.error || t('chat.authHint')}>
        {session.authMethods.map((m) => (
          <AsyncButton key={m.id} label={m.name} icon={SignInIcon} onClick={() => props.onAuthenticate?.(m.id)} />
        ))}
      </Notice>,
    )
  else if (!alive)
    blockers.push(
      <Notice key="ended" title={session.revivesOnPrompt ? t('chat.endedRevivable') : session.resumable ? t('chat.endedResumable') : t('chat.ended')}>
        {session.resumable && !session.revivesOnPrompt && props.onResume ? <AsyncButton label={t('chat.resume')} icon={ResumeIcon} onClick={props.onResume} /> : null}
      </Notice>,
    )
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
  if (permissions.length && props.onRespondPermission)
    blockers.push(<PermissionBox key="perm" requests={permissions} onRespond={props.onRespondPermission} now={props.now} formatError={props.formatError} />)

  // Only while something is happening: a spinner and what it is doing, or a steady dot while it waits for an answer.
  const working = running || !!session.awaitingReply
  const workText = blocked
    ? t('chat.blocked')
    : running
      ? activity?.kind === 'tool'
        ? t('chat.runningTool', { tool: activity.name })
        : activity?.kind === 'thinking'
          ? t('chat.thinking')
          : t('chat.working')
      : t('chat.awaiting')
  const workBar =
    alive && !props.isDraft && !session.authMethods?.length && working ? (
      <span className="aui-workbar" data-testid="work-bar" data-state={blocked ? 'blocked' : 'working'} title={workText}>
        {blocked ? <span className="aui-wait-dot" /> : <Spinner size="sm" />}
        <span className="aui-workbar-text">{workText}</span>
        {running && session.turnStartedAt ? <span className="aui-elapsed">{elapsed(now - session.turnStartedAt)}</span> : null}
      </span>
    ) : null

  const compact = props.density === 'compact'
  // Beside each of the agent's turns: whose agent it is. A small window has no room for it. The same
  // element from render to render, so the transcript is not drawn again for a tick of the clock.
  const runner = (props.runners ?? []).find((r) => r.id === session.runnerId)
  const avatar = useMemo(
    () =>
      compact ? undefined : (
        <span className="aui-avatar" aria-hidden="true">
          {runnerIcon(runner)}
        </span>
      ),
    [compact, runner?.kind, runner?.provider],
  )

  return (
    <div className="aui-chat" ref={rootRef} data-testid="agent-chat" data-density={props.density} data-draft={props.isDraft || undefined}>
      <div className="aui-chat-main">
        <ChatHead {...props} showTitle={props.showTitle ?? true} />
        <div className="aui-chat-frame">
          <div className="aui-chat-scroller" ref={scrollerRef} onScroll={onScroll} data-testid="chat-scroller">
            {session.olderHistory === 'loading' ? (
              <div className="aui-older">
                <span className="aui-float-pill">
                  <Spinner size="sm" /> {t('chat.loadingOlder')}
                </span>
              </div>
            ) : session.olderHistory === true && props.onLoadOlder ? (
              <div className="aui-older">
                <button type="button" className="aui-float-pill" onClick={loadOlder}>
                  <Icon icon={OlderIcon} size="xsm" color="inherit" />
                  {t('chat.loadOlder')}
                </button>
              </div>
            ) : null}
            {items.length ? (
              <ChatTimeline
                items={items}
                density={compact ? 'compact' : 'spacious'}
                avatar={avatar}
                artifacts={artifacts}
                onOpenArtifact={openArtifact}
                onResumeUnverified={session.resumable ? () => void props.onResume?.() : undefined}
              />
            ) : (
              <div className="aui-empty">
                <span className="aui-empty-art" aria-hidden="true">
                  <Icon icon={BotIcon} size="lg" color="inherit" />
                </span>
                {props.emptyState ?? (
                  <>
                    <span className="aui-empty-title">{t('chat.emptyTitle')}</span>
                    {t('chat.emptyHint')}
                  </>
                )}
              </div>
            )}
            {running && !blocked ? (
              <div className="aui-pulse-row" aria-hidden>
                <div className="aui-pulse" />
              </div>
            ) : null}
          </div>
          {!attached ? (
            <div className="aui-jump">
              <button type="button" className="aui-float-pill" onClick={jumpToBottom}>
                <Icon icon="arrowDown" size="xsm" color="inherit" />
                {t('chat.jumpToLatest')}
              </button>
            </div>
          ) : null}
        </div>
        <div className="aui-foot">
          {blockers.length ? (
            <div className="aui-foot-blockers" data-testid="chat-blockers">
              {blockers}
            </div>
          ) : null}
          {props.aboveComposer}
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
            pickers={<Pickers {...props} canPrompt={canPrompt} />}
            workIndicator={workBar}
            onInputGrow={props.onComposerGrow}
            formatError={props.formatError}
            density={compact ? 'compact' : 'balanced'}
          />
        </div>
      </div>
      {shown && !opened!.over ? <ArtifactPanel artifact={shown} view={artifactView} onClose={closeArtifact} /> : null}
      {shown && opened!.over ? <ArtifactDialog artifact={shown} view={artifactView} onClose={closeArtifact} /> : null}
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
const STATUS_TONE: Record<ChatSessionView['status'], string | undefined> = { starting: 'running', idle: 'idle', running: 'running', exited: undefined, failed: 'failed' }

function ChatHead(props: AgentChatWindowProps & { showTitle: boolean }) {
  const t = useT()
  const { session } = props
  const awaiting = !!session.awaitingReply && session.status !== 'running'
  const label = awaiting ? t('status.awaiting') : t(STATUS_KEY[session.status])
  const title = session.title || session.context?.title
  const alive = isAlive(session) && !props.isDraft
  const canCompact = alive && session.protocol === 'stream-json' && !!props.onCompact
  const canEnd = alive && !!props.onEndSession
  return (
    <div className="aui-head" data-testid="chat-strip">
      {props.showTitle && title ? (
        <span className="aui-head-title" title={title}>
          {title}
        </span>
      ) : null}
      <div className="aui-head-chips">
        {props.isDraft ? null : (
          <span className="aui-pill" data-tone={awaiting ? 'running' : STATUS_TONE[session.status]} data-pulsing={session.status === 'running' || session.status === 'starting' || awaiting || undefined}>
            {label}
          </span>
        )}
        {props.target ? <TargetStatusChip status={props.target.status} metrics={props.target.metrics} onReconnect={props.onReconnect} /> : null}
        {session.contextTokens ? (
          <Tooltip content={t('chat.contextTip')}>
            <span className="aui-ctx" data-level={contextLevel(session.contextTokens, session.contextWindow)} tabIndex={0}>
              {compactTokens(session.contextTokens)}
              {session.contextWindow ? ` / ${compactTokens(session.contextWindow)}` : ''}
            </span>
          </Tooltip>
        ) : null}
        {session.protocol && !props.isDraft ? (
          <Tooltip content={t(session.protocol === 'acp' ? 'chat.protocolAsksTip' : 'chat.protocolReportsTip')}>
            <span className="aui-chip-anchor" tabIndex={0}>
              <Badge variant="neutral" label={t(session.protocol === 'acp' ? 'chat.protocolAsks' : 'chat.protocolReports')} />
            </span>
          </Tooltip>
        ) : null}
      </div>
      <span className="aui-head-spacer" />
      {canCompact || canEnd ? (
        <div className="aui-head-actions">
          {canCompact ? (
            <Button label={t('chat.compact')} size="sm" variant="secondary" style={SMALL} icon={<Icon icon={CompactIcon} size="sm" />} isDisabled={session.status === 'running'} onClick={props.onCompact} />
          ) : null}
          {canEnd ? (
            props.density === 'compact' ? <IconButton label={t('chat.endSession')} tooltip={t('chat.endSession')} size="sm" variant="secondary" icon={<Icon icon={PowerIcon} size="sm" color="inherit" />} style={SMALL_DANGER} onClick={props.onEndSession} /> : <Button label={t('chat.endSession')} size="sm" variant="secondary" icon={<Icon icon={PowerIcon} size="sm" color="inherit" />} style={SMALL_DANGER} onClick={props.onEndSession} />
          ) : null}
        </div>
      ) : null}
    </div>
  )
}

/** A runner's own effort value the app passed through has no wording here; it is shown as itself. */
function effortLabel(effort: string, t: ReturnType<typeof useT>): string {
  const key = `effort.${effort}`
  return isMessageKey(key) ? t(key) : effort
}

type Choice = { value: string; label: string; icon: ReactNode }

// Dynamic names have no reliable provider metadata. Assign shapes by sorted id so every item in a
// menu has its own symbol; unusually large menus continue with distinct dot patterns, never labels.
const modelShapes = [Sparkle, Star, Sun, Moon, Gem, Lightbulb, Atom, Orbit, Aperture, CircleDot]
const folderShapes = [FolderClosed, FolderOpen, FolderCheck, FolderClock, FolderCog, FolderHeart, FolderInput, FolderKanban, FolderKey, FolderLock, FolderSearch, FolderSymlink, FolderSync, FolderTree, FolderX]
const otherShapes = [Circle, Diamond, Triangle, Hexagon, Atom, Orbit, Aperture, Blocks, Gem, Moon, Star, Sun, CircleDot]
function choicesWithIcons(options: Array<{ value: string; label: string }>, defaultIcon: IconType, shapes: IconType[] = otherShapes): Choice[] {
  const ids = [...new Set(options.map((o) => o.value).filter(Boolean))].sort()
  const bits = Math.max(1, Math.ceil(Math.log2(Math.max(2, ids.length - shapes.length + 1))))
  return options.map((option) => {
    const index = ids.indexOf(option.value)
    if (index < 0) return { ...option, icon: <Icon icon={defaultIcon} size="sm" /> }
    const shape = shapes[index]
    const icon = shape ? <Icon icon={shape} size="sm" /> : (
      <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true">
        <rect x="1" y="1" width="14" height="14" rx="3" fill="none" stroke="currentColor" />
        {Array.from({ length: bits }, (_, bit) => Math.floor((index - shapes.length + 1) / 2 ** bit) % 2 === 1 && (
          <circle key={bit} cx={3 + (bit % 4) * 3.3} cy={3 + Math.floor(bit / 4) * 3.3} r="1" fill="currentColor" />
        ))}
      </svg>
    )
    return { ...option, icon }
  })
}

function runnerIcon(runner: RunnerOption | undefined): ReactNode {
  // HTTP types describe a protocol, not necessarily the server's provider.
  const vendor = runner?.kind === 'cli' ? vendorOf(runner.provider) : undefined
  return vendor ? <VendorMark vendor={vendor} /> : <Icon icon={BotIcon} size="sm" />
}

function ChipPicker({ label, value, options, onChange, isDisabled }: { label: string; value: string; options: Choice[]; onChange: (value: string) => void; isDisabled?: boolean }) {
  const chosen = options.find((o) => o.value === value)
  const named = `${label}: ${chosen?.label ?? value}`
  return (
    <Tooltip content={named}>
      <span className="aui-pick-icon">
        <Selector
          size="sm" variant="ghost" label={named} isLabelHidden
          value={value} options={options} onChange={onChange}
          isDisabled={isDisabled} placement="above" hasSearch={options.length > 12}
          width="var(--size-element-sm)"
          controlStyle={{ width: 'var(--size-element-sm)', height: 'var(--size-element-sm)', padding: 0, gap: 0 }}
          renderValue={() => <span className="aui-pick-value-icon">{chosen?.icon}</span>}
        />
      </span>
    </Tooltip>
  )
}

function Shown({ label, icon, value }: { label: string; icon: ReactNode; value: string }) {
  const named = `${label}: ${value}`
  return (
    <Tooltip content={named}>
      <span className="aui-pick-icon aui-pick-shown" role="img" aria-label={named} tabIndex={0}>{icon}</span>
    </Tooltip>
  )
}

function Pickers(props: AgentChatWindowProps & { canPrompt: boolean }) {
  const t = useT()
  const { session, runners = [], canPrompt, isDraft } = props
  const runner = runners.find((r) => r.id === session.runnerId)
  const protocol = session.protocol ?? runner?.protocol ?? null
  const runnerRows = isDraft
    ? [{ value: '', label: t('chat.runnerDefault') }, ...runners.map((r) => ({ value: r.id, label: r.name }))]
    : (runner ? runners.filter((r) => r.protocol) : [{ id: session.runnerId, name: session.runnerId, models: [] }, ...runners.filter((r) => r.protocol)]).map((r) => ({ value: r.id, label: r.name }))
  const runnerChoices = runnerRows.map((row) => ({ ...row, icon: runnerIcon(runners.find((r) => r.id === row.value)) }))
  const models = [...new Set([...(runner?.models ?? []), ...(session.model ? [session.model] : [])])]
  const modelChoices = choicesWithIcons([{ value: '', label: t('chat.modelDefault') }, ...models.map((m) => ({ value: m, label: runner?.modelLabels?.[m] ?? m }))], SparkIcon, modelShapes)
  const folderChoices = choicesWithIcons([{ value: '', label: t('chat.folderDefault') }, ...(props.folders ?? []).map((f) => ({ value: f.id, label: f.label })), ...(props.onChooseFolder ? [{ value: '__choose_folder__', label: t('chat.chooseFolder') }] : [])], FolderIcon, folderShapes)
  const efforts = canPrompt ? [...new Set([...effortLevelsFor(protocol), ...(session.effort ? [session.effort] : [])])] : []
  const effortIcons: Record<string, IconType> = { low: Leaf, medium: Activity, high: BrainCircuit, xhigh: Zap, max: Flame }
  const effortChoices = choicesWithIcons([{ value: '', label: t('chat.effortDefault') }, ...efforts.map((e) => ({ value: e, label: effortLabel(e, t) }))], EffortIcon).map((o) => effortIcons[o.value] ? { ...o, icon: <Icon icon={effortIcons[o.value]!} size="sm" /> } : o)
  const modeIcons: Record<string, IconType> = { plan: ClipboardList, acceptEdits: Pencil, auto: ShieldCheck, dontAsk: ShieldOff, bypassPermissions: ShieldAlert }
  const modes = session.modes?.length ? session.modes.map((m) => ({ value: m.id, label: m.name || m.id })) : permissionModesFor(runner?.kind).map((m) => ({ value: m, label: m ? t(`mode.${m}`) : t('mode.default') }))
  const modeChoices = choicesWithIcons(modes, ShieldIcon).map((o) => modeIcons[o.value] ? { ...o, icon: <Icon icon={modeIcons[o.value]!} size="sm" /> } : o)
  const canSetModel = canPrompt && (isDraft || protocol === 'stream-json' || !protocol) && !!props.onPickModel
  return (
    // A menu opens in a portal, and its clicks still bubble here: they are not clicks on the composer's empty space.
    <div className="aui-pickers" onClick={(e) => e.stopPropagation()}>
      {runnerChoices.length > 1 && props.onPickRunner ? (
        <ChipPicker label={t('chat.runner')} value={session.runnerId} options={runnerChoices} onChange={props.onPickRunner} isDisabled={!canPrompt} />
      ) : runner ? (
        <Shown label={t('chat.runner')} icon={runnerChoices.find((o) => o.value === runner.id)?.icon ?? <Icon icon={BotIcon} size="sm" />} value={runner.name} />
      ) : null}
      {canSetModel ? (
        <ChipPicker label={t('chat.model')} value={session.model} options={modelChoices} onChange={(v) => props.onPickModel?.(v)} />
      ) : (
        <Shown label={t('chat.model')} icon={modelChoices.find((o) => o.value === session.model)?.icon ?? <Icon icon={SparkIcon} size="sm" />} value={session.model || t('chat.modelDefault')} />
      )}
      {props.onPickFolder || props.onChooseFolder ? (
        <ChipPicker label={t('chat.folder')} value={props.folderId ?? ''} options={folderChoices} onChange={(id) => id === '__choose_folder__' ? props.onChooseFolder?.() : props.onPickFolder?.(id)} />
      ) : props.folderLabel !== undefined ? (
        <Shown label={t('chat.folder')} icon={folderChoices.find((o) => o.value === props.folderId)?.icon ?? <Icon icon={props.folderLabel === t('chat.folderDefault') ? FolderIcon : FolderOpen} size="sm" />} value={props.folderLabel} />
      ) : null}
      {efforts.length && props.onPickEffort ? (
        <ChipPicker label={t('chat.effort')} value={session.effort ?? ''} options={effortChoices} onChange={(v) => v !== (session.effort ?? '') && props.onPickEffort?.(v)} />
      ) : null}
      {canPrompt && props.onPickMode ? <ChipPicker label={t('chat.mode')} value={session.permissionMode ?? ''} options={modeChoices} onChange={props.onPickMode} /> : null}
    </div>
  )
}

/** A small tinted strip in the footer: what it says, and what can be done about it. */
function Notice({ tone, title, text, isAlert, onDismiss, children }: { tone?: 'error' | 'warning'; title: string; text?: string; isAlert?: boolean; onDismiss?: () => void; children?: ReactNode }) {
  const t = useT()
  return (
    <div className="aui-notice" data-tone={tone} role={isAlert ? 'alert' : 'status'}>
      <Icon icon={tone ?? 'info'} size="sm" color="inherit" />
      <span className="aui-notice-text">
        <span className="aui-notice-title">{title}</span>
        {text ? ` ${text}` : null}
      </span>
      {children || onDismiss ? (
        <span className="aui-notice-actions">
          {children}
          {onDismiss ? <IconButton label={t('common.dismiss')} icon={<Icon icon="close" />} size="sm" variant="ghost" onClick={onDismiss} /> : null}
        </span>
      ) : null}
    </div>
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
    <Notice tone="warning" title={t('chat.deniedTitle')} text={t('chat.deniedHint', { tools: tools.join(', ') })} onDismiss={onDismiss}>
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
    </Notice>
  )
}

function AsyncButton({ label, icon, onClick, variant = 'secondary', isDisabled }: { label: string; icon?: IconType; onClick: () => Promise<void> | void; variant?: 'primary' | 'secondary'; isDisabled?: boolean }) {
  const [busy, setBusy] = useState(false)
  return (
    <Button
      label={label}
      icon={icon ? <Icon icon={icon} size="sm" /> : undefined}
      size="sm"
      variant={variant}
      style={SMALL}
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
  return <AsyncButton label={t('target.reconnect')} icon={RefreshIcon} onClick={onReconnect} />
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
