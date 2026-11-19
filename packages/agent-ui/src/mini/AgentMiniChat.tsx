// The small chat: a conversation about one thing of the host's (a note, a record), in a small
// floating window over the host's own screen. The host says what it is about (`topic`) and may hand
// over what the user pointed at (`quote`, from AgentLineButton); the window does the rest — it
// starts the conversation with the first message, shows it, and takes the approvals its tools ask for.
//
// The conversation is an ordinary one: it is in the conversation window's list too, and goes on
// there when this window is closed.
import { useEffect, useMemo, useRef, useState } from 'react'
import { Icon } from '@astryxdesign/core/Icon'
import { IconButton } from '@astryxdesign/core/IconButton'
import { useStoreSnapshot } from '../adapter/hooks'
import type { AgentSide } from '../agentSide/agentSide'
import { AgentChatWindow } from '../chat/AgentChatWindow'
import { useT } from '../i18n/I18n'
import { PlusIcon } from '../icons'
import type { ConversationContext } from '../types'
import { FloatingWindow, useViewport } from '../window/FloatingWindow'
import { fitRect, type Rect, type Size } from '../window/geometry'

export interface MiniChatTopic {
  /** One conversation is kept for a key while the host stays mounted: asking again goes on with it. */
  key: string
  /** The window's title. */
  title: string
  /** `conversation.start`'s context: the app object the conversation is about. */
  context?: ConversationContext
  /** `conversation.start`'s instructions: what the agent is to do here, and with which tools. */
  instructions?: string
  /** What the user pointed at. It leads their next message as a quote, and can be dropped first. */
  quote?: string
  /** Where the window opens, in the viewport: it ends before this point (the button that asked). Absent: the lower end corner. */
  at?: { x: number; y: number }
}

export interface AgentMiniChatProps {
  agent: AgentSide
  /** null: closed. A new object opens the window, or hands an open one another quote. */
  topic: MiniChatTopic | null
  onClose: () => void
  /** Runs before each message goes out: the host stores what the agent is about to read. A rejection stops the message. */
  beforeSend?: () => Promise<void> | void
  /**
   * The keys the agent is at work on: a message on its way, a turn running, an approval waiting —
   * whether this window is open or not. The host holds still what the agent is about to rewrite.
   */
  onWorking?: (keys: readonly string[]) => void
  formatError?: (e: unknown) => string
}

const SIZE: Size = { w: 380, h: 480 }
const MARGIN = 16

/** Beside the button, ending before it — the buttons of the lines under it stay in reach; without one, in the lower end corner. */
function placeAt(at: MiniChatTopic['at'], viewport: Size): Rect {
  const x = at ? at.x - 8 - SIZE.w : viewport.w - SIZE.w - MARGIN
  const y = at ? at.y : viewport.h - SIZE.h - MARGIN
  return fitRect({ x: Math.max(MARGIN, x), y, ...SIZE }, viewport)
}

/** The message as it goes out: what was pointed at as a Markdown quote, then what was typed. */
export function quoted(quote: string, text: string): string {
  if (!quote.trim()) return text
  return `${quote
    .trim()
    .split('\n')
    .map((l) => `> ${l}`)
    .join('\n')}\n\n${text}`
}

export function AgentMiniChat({ agent, topic, onClose, beforeSend, onWorking, formatError }: AgentMiniChatProps) {
  const t = useT()
  const viewport = useViewport()
  const runners = useStoreSnapshot(agent.runners)
  const target = useStoreSnapshot(agent.target)
  const [ids, setIds] = useState<Record<string, string>>({})
  const [rect, setRect] = useState<Rect | null>(null)
  const [maximized, setMaximized] = useState(false)
  const [quote, setQuote] = useState('')
  const [draft, setDraft] = useState('')
  const [error, setError] = useState<unknown>(null)
  // What the host last handed over: its quote is taken once. The unsent text stays with its
  // subject (closing and asking again finds it); another subject starts clean.
  const [seen, setSeen] = useState<MiniChatTopic | null>(null)
  const [subject, setSubject] = useState<string | null>(null)
  if (seen !== topic) {
    setSeen(topic)
    if (topic) {
      setQuote(topic.quote ?? '')
      // It opens by the button the first time, and afterwards where the user left it.
      if (!rect) setRect(placeAt(topic.at, viewport))
      if (topic.key !== subject) {
        setSubject(topic.key)
        setDraft('')
        setError(null)
      }
    }
  }
  // The subject on screen, for a send that settles after the host has moved on to another.
  const shown = useRef<string | null>(null)
  shown.current = topic?.key ?? null

  // What the agent is at work on: the messages on their way, and (from `Working`) the conversations
  // with a turn running or an approval waiting.
  const [sending, setSending] = useState<readonly string[]>([])
  const [busy, setBusy] = useState<readonly string[]>([])
  const working = [...new Set([...sending, ...busy])].sort().join('\n')
  const tell = useRef(onWorking)
  tell.current = onWorking
  useEffect(() => tell.current?.(working ? working.split('\n') : []), [working])
  const watchers = Object.entries(ids).map(([key, id]) => (
    <Working
      key={id}
      agent={agent}
      id={id}
      onChange={(on) => setBusy((old) => (on === old.includes(key) ? old : on ? [...old, key] : old.filter((k) => k !== key)))}
    />
  ))
  if (!topic || !rect) return <>{watchers}</>

  const id = ids[topic.key]
  const send = async (text: string) => {
    const key = topic.key
    const sent = quote
    setError(null)
    setSending((old) => [...old, key])
    try {
      await beforeSend?.()
      const message = quoted(sent, text)
      if (id) await agent.send(id, message)
      else {
        const started = await agent.start({ ...(topic.context ? { context: topic.context } : {}), ...(topic.instructions ? { instructions: topic.instructions } : {}) })
        setIds((old) => ({ ...old, [key]: started }))
        // The conversation is there now, and its timeline says why a message did not land. The box
        // that sent it went with the draft, so the text is put into the conversation's own.
        try {
          await agent.send(started, message)
        } catch {
          if (shown.current === key) setDraft((now) => (now.trim() ? now : text))
          return
        }
      }
      // The quote went with this message — unless another line was asked about meanwhile.
      if (shown.current === key) setQuote((now) => (now === sent ? '' : now))
    } finally {
      setSending((old) => old.filter((k) => k !== key))
    }
  }
  const run = (work: Promise<unknown>) => void work.then(() => setError(null), setError)
  const say = (e: unknown) => (formatError ? formatError(e) : e instanceof Error ? e.message : String(e))

  return (
    <>
    {watchers}
    <FloatingWindow
      title={topic.title}
      label={t('mini.label', { title: topic.title })}
      placed={{ id: 'mini', rect: maximized ? { x: 0, y: 0, w: viewport.w, h: viewport.h } : fitRect(rect, viewport), z: 1, maximized, isTop: true }}
      viewport={viewport}
      titleActions={
        id ? (
          <IconButton
            label={t('mini.new')}
            tooltip={t('mini.new')}
            icon={<Icon icon={PlusIcon} />}
            size="sm"
            variant="ghost"
            onClick={() => {
              setIds(({ [topic.key]: _, ...rest }) => rest)
              setError(null)
            }}
          />
        ) : null
      }
      onRaise={() => {}}
      onRectChange={(next) => {
        setMaximized(false)
        setRect(next)
      }}
      onToggleMaximize={() => setMaximized((m) => !m)}
      onClose={onClose}
    >
      <div className="aui-mini" data-testid="agent-mini-chat">
        {quote ? (
          <div className="aui-mini-quote" data-testid="mini-quote">
            <span className="aui-mini-quote-text" title={quote}>
              {quote}
            </span>
            <IconButton label={t('mini.quoteRemove')} icon={<Icon icon="close" />} size="sm" variant="ghost" onClick={() => setQuote('')} />
          </div>
        ) : null}
        {error ? (
          <div className="aui-notice" data-tone="error" role="alert">
            {say(error)}
          </div>
        ) : null}
        {id ? (
          <MiniConversation key={id} agent={agent} id={id} draft={draft} onDraft={setDraft} onSend={send} run={run} formatError={formatError} />
        ) : (
          <AgentChatWindow
            isDraft
            showTitle={false}
            density="compact"
            session={{ id: `mini:${topic.key}`, status: 'idle', runnerId: '', model: '' }}
            items={[]}
            runners={[...runners]}
            target={target}
            emptyState={runners.length ? t('mini.empty') : t('mini.noRunner')}
            draft={draft}
            onDraftChange={setDraft}
            onReconnect={() => agent.reconnect()}
            formatError={formatError}
            onSend={send}
          />
        )}
      </div>
    </FloatingWindow>
    </>
  )
}

/** Watches one conversation whether the window shows it or not: is the agent at work in it? */
function Working({ agent, id, onChange }: { agent: AgentSide; id: string; onChange: (working: boolean) => void }) {
  const view = useStoreSnapshot(useMemo(() => agent.conversation(id), [agent, id]))
  const working = !!view && (view.session.status === 'running' || view.session.status === 'starting' || !!view.session.awaitingReply || view.permissions.length > 0)
  const change = useRef(onChange)
  change.current = onChange
  useEffect(() => {
    change.current(working)
    return () => change.current(false)
  }, [working])
  return null
}

function MiniConversation({
  agent,
  id,
  draft,
  onDraft,
  onSend,
  run,
  formatError,
}: {
  agent: AgentSide
  id: string
  draft: string
  onDraft: (text: string) => void
  onSend: (text: string) => Promise<void>
  run: (work: Promise<unknown>) => void
  formatError?: (e: unknown) => string
}) {
  const t = useT()
  const view = useStoreSnapshot(useMemo(() => agent.conversation(id), [agent, id]))
  const runners = useStoreSnapshot(agent.runners)
  const target = useStoreSnapshot(agent.target)
  if (!view) return <div className="aui-empty">{t('sessions.loading')}</div>
  return (
    <AgentChatWindow
      session={view.session}
      items={view.items}
      permissions={[...view.permissions]}
      runners={[...runners]}
      target={target}
      showTitle={false}
      density="compact"
      draft={draft}
      onDraftChange={onDraft}
      onSend={onSend}
      onInterrupt={() => run(agent.interrupt(id))}
      onEndSession={() => run(agent.end(id))}
      onResume={() => agent.resume(id)}
      onLoadOlder={() => run(agent.loadOlder(id))}
      onGrantMode={(mode) => agent.setMode(id, mode)}
      onAuthenticate={(method) => agent.authenticate(id, method)}
      onReconnect={() => agent.reconnect()}
      onRespondPermission={(request, option, answers) => agent.respond(id, request, option, answers)}
      formatError={formatError}
    />
  )
}
