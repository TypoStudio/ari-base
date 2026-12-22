// The small chat: the conversation about one thing of the host's (a document, a record), small enough
// to sit beside it. A host opens it in a window of its own (the app's chat window) and says what
// it is about (`topic`): the conversation's id, which the host made once for that thing and keeps
// with it, and what the user pointed at (`quote`, from AgentLineButton).
//
// One thing, one conversation: the id is the same at every call, so what was said about the thing
// stays in one history, in order, across windows and launches. The conversation is started by the
// first message — until then nothing exists — and is an ordinary one: it is in the conversation
// window's list too.
//
// Its bar has what the conversation window's has, as icons: files, the runner, model, thinking
// effort and permissions — chosen here before the first message and sent with it, changed on the
// conversation afterwards — and the work folder, which is the host's to choose and is only shown.
import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { isConversationGone } from '@ari/agent-client'
import { Icon } from '@astryxdesign/core/Icon'
import { IconButton } from '@astryxdesign/core/IconButton'
import { useStoreSnapshot } from '../adapter/hooks'
import type { AgentSide } from '../agentSide/agentSide'
import { AgentChatWindow, type AgentChatWindowProps } from '../chat/AgentChatWindow'
import { useT } from '../i18n/I18n'
import type { AttachmentChipView, ConversationContext, WorkspaceFolderView } from '../types'

export interface MiniChatTopic {
  /**
   * The conversation's id. The host makes it once for its subject (`newConversationId`) and keeps
   * it there; every call names it again, and the subject's conversation goes on.
   */
  id: string
  /** What the conversation is about, as the window names it. */
  title: string
  /** `conversation.start`'s context, for the first message: the app object the conversation is about. */
  context?: ConversationContext
  /** `conversation.start`'s instructions, for the first message: what the agent is to do here, and with which tools. */
  instructions?: string
  /** `conversation.start`'s workspaceId (`wks_…`), for the first message: the work folder the host chose for its subject. Absent: the app's default folder. */
  workspaceId?: string
  /** What the user pointed at. It shows above the message box, leads their next message as a quote, and can be dropped first. */
  quote?: string
  /**
   * The same subject's conversation, moved (its id or folder changed): the quote the window shows
   * stays as it is, rather than being taken from this call.
   */
  keepQuote?: boolean
}

export interface AgentMiniChatProps {
  agent: AgentSide
  /** A new object is a new call: its quote is taken, and another id shows that conversation. */
  topic: MiniChatTopic
  formatError?: (e: unknown) => string
  /**
   * The message box is `extra` CSS px taller than at rest for the lines of its text, up to
   * `MINI_GROW_MAX`; told again when that changes. A host whose window can grow by it keeps the
   * transcript's height.
   */
  onGrow?: (extra: number) => void
  onChangeFolder?: (choice: 'choose' | 'default') => void
  folderChanging?: boolean
  /** What the conversation made, as `AgentChatWindowProps.artifacts`: a card under the call, opened over this window. */
  artifacts?: AgentChatWindowProps['artifacts']
  /** Reads an artifact that names a local file, as `AgentChatWindowProps.onReadArtifact`. */
  onReadArtifact?: AgentChatWindowProps['onReadArtifact']
}

/** The most the small chat asks its window to grow by: two lines of the message box (22 px each). */
export const MINI_GROW_MAX = 44

/** The message as it goes out: what was pointed at as a Markdown quote, then what was typed. */
export function quoted(quote: string, text: string): string {
  if (!quote.trim()) return text
  return `${quote
    .trim()
    .split('\n')
    .map((l) => `> ${l}`)
    .join('\n')}\n\n${text}`
}

/** What a conversation not started yet starts with. '' is the default of each. */
interface Choices {
  runner: string
  model: string
  effort: string
  mode: string
}
const NO_CHOICE: Choices = { runner: '', model: '', effort: '', mode: '' }

/** A file that goes with the next message. */
interface Held {
  key: string
  file: File
}

export function AgentMiniChat({ agent, topic, formatError, onGrow, onChangeFolder, folderChanging, artifacts, onReadArtifact }: AgentMiniChatProps) {
  const t = useT()
  const sessions = useStoreSnapshot(agent.sessions)
  const runners = useStoreSnapshot(agent.runners)
  const target = useStoreSnapshot(agent.target)
  const [quote, setQuote] = useState(topic.quote ?? '')
  // The unsent text, the choices and the files of each conversation: coming back to one finds them.
  const [drafts, setDrafts] = useState<Record<string, string>>({})
  const [choices, setChoices] = useState<Record<string, Choices>>({})
  const [files, setFiles] = useState<Record<string, Held[]>>({})
  // The conversations whose message is on its way.
  const [busy, setBusy] = useState<ReadonlySet<string>>(new Set())
  const setSending = (at: string, on: boolean) =>
    setBusy((old) => {
      const next = new Set(old)
      if (on) next.add(at)
      else next.delete(at)
      return next
    })
  // What went wrong in a conversation that its timeline does not say: a pick, a file that did not upload.
  const [failure, setFailure] = useState<{ id: string; error: unknown } | null>(null)
  // The handle each file got when it was uploaded into its conversation: a send that failed after
  // that sends the handle again rather than a second copy, which would count toward the limits.
  const handles = useRef(new Map<string, string>())
  const handleKey = (id: string, key: string) => `${id}:${key}`
  const serial = useRef(0)
  // What the host last handed over: its quote is taken once.
  const [seen, setSeen] = useState(topic)
  if (seen !== topic) {
    setSeen(topic)
    if (!topic.keepQuote) setQuote(topic.quote ?? '')
    else if (seen.id !== topic.id && seen.context?.kind === topic.context?.kind && seen.context?.id === topic.context?.id) {
      setDrafts((old) => ({ ...old, [topic.id]: old[topic.id] ?? old[seen.id] ?? '' }))
      setChoices((old) => ({ ...old, [topic.id]: old[topic.id] ?? old[seen.id] ?? NO_CHOICE }))
      setFiles((old) => ({ ...old, [topic.id]: old[topic.id] ?? old[seen.id] ?? [] }))
    }
  }
  const id = topic.id
  // The conversation on screen, for a send that settles after the host has called with another.
  const shown = useRef(id)
  shown.current = id
  const summary = sessions.find((s) => s.id === id)
  // One the app lost (removed elsewhere) is over: it shows as not started, and the next message
  // begins it again under its id.
  const exists = !!summary && !summary.lost
  const sending = busy.has(id)
  const report = (error: unknown, at = id) => setFailure({ id: at, error })
  const clear = (at = id) => setFailure((now) => (now?.id === at ? null : now))
  const run = (work: Promise<unknown>) => void work.then(() => clear(), (e: unknown) => report(e))
  const picked = choices[id] ?? NO_CHOICE
  const held = files[id] ?? []
  const setDraft = (text: string) => setDrafts((old) => ({ ...old, [id]: text }))
  const choose = (patch: Partial<Choices>) => setChoices((old) => ({ ...old, [id]: { ...(old[id] ?? NO_CHOICE), ...patch } }))

  // The work folder's name: the session says it once the conversation has started; before, the
  // host's folder is looked up among this origin's — read again when the connection changes, as the
  // app's adapter answers none until it is attached.
  const [folders, setFolders] = useState<readonly WorkspaceFolderView[]>([])
  useEffect(() => {
    if (!topic.workspaceId) return
    let live = true
    agent.listWorkspaces().then(
      (list) => live && setFolders(list),
      () => {},
    )
    return () => {
      live = false
    }
  }, [agent, topic.workspaceId, target.status])
  const chosen = topic.workspaceId ? folders.find((f) => f.id === topic.workspaceId) : undefined
  const folderLabel = summary?.folderLabel ?? (topic.workspaceId ? (chosen ? chosen.label ?? chosen.key : undefined) : t('chat.folderDefault'))

  // The window grows with the message box, up to two lines; told only when that changes.
  const grown = useRef(0)
  const grow = onGrow
    ? (extra: number) => {
        const next = Math.min(extra, MINI_GROW_MAX)
        if (next === grown.current) return
        grown.current = next
        onGrow(next)
      }
    : undefined

  /** Starts the conversation under the host's id, with what was chosen. One the app already has is answered, not started twice. */
  const begin = () =>
    agent.start({
      conversationId: id,
      ...(topic.context ? { context: topic.context } : {}),
      ...(topic.instructions ? { instructions: topic.instructions } : {}),
      ...(topic.workspaceId ? { workspaceId: topic.workspaceId } : {}),
      ...(picked.runner ? { runnerId: picked.runner } : {}),
      ...(picked.model ? { model: picked.model } : {}),
      ...(picked.mode ? { permissionMode: picked.mode } : {}),
    })
  const send = async (text: string) => {
    const sent = quote
    const message = quoted(sent, text)
    const attached = held
    // A message that did not go out leaves its text in this conversation's box: the box that sent it
    // may be gone — another call came meanwhile, or the draft turned into the conversation.
    const keepText = () => setDrafts((old) => (old[id]?.trim() ? old : { ...old, [id]: text }))
    /** The files, uploaded into the conversation once each: their handles. */
    const stage = async () => {
      const ids: string[] = []
      for (const { key, file } of attached) {
        if (!handles.current.has(handleKey(id, key))) handles.current.set(handleKey(id, key), await agent.stageFile(id, file))
        ids.push(handles.current.get(handleKey(id, key))!)
      }
      return ids
    }
    const post = (ids: string[]) => (ids.length ? agent.send(id, message, { ids, shown: attached.map(({ file }) => ({ name: file.name })) }) : agent.send(id, message))
    clear()
    setSending(id, true)
    try {
      if (exists) {
        try {
          try {
            await post(await stage())
          } catch (e) {
            // Removed in the conversation window since: the subject's conversation begins again,
            // under its id. What was uploaded went with the old one.
            if (!isConversationGone(e)) throw e
            for (const { key } of attached) handles.current.delete(handleKey(id, key))
            await begin()
            await post(await stage())
          }
        } catch (e) {
          keepText()
          throw e
        }
      } else {
        try {
          await begin()
        } catch (e) {
          keepText()
          throw e
        }
        // The conversation is there now. An effort it would not take is said, and the message goes
        // all the same; a file that did not upload is said, and the message waits in the box with it;
        // a message that did not land is said by the conversation's timeline.
        if (picked.effort) await agent.setEffort(id, picked.effort).catch((e: unknown) => report(e))
        let ids: string[]
        try {
          ids = await stage()
        } catch (e) {
          keepText()
          report(e)
          return
        }
        try {
          await post(ids)
        } catch {
          keepText()
          return
        }
      }
    } finally {
      setSending(id, false)
    }
    // The files and the quote went with this message — unless another line was asked about meanwhile.
    for (const { key } of attached) handles.current.delete(handleKey(id, key))
    setFiles((old) => ({ ...old, [id]: (old[id] ?? []).filter((f) => !attached.includes(f)) }))
    if (shown.current === id) setQuote((now) => (now === sent ? '' : now))
  }

  // What was pointed at sits right above the message box: it goes with the next message.
  const pointed = quote ? (
    <div className="aui-mini-quote" data-testid="mini-quote">
      <span className="aui-mini-quote-text" title={quote}>
        {quote}
      </span>
      <IconButton label={t('mini.quoteRemove')} icon={<Icon icon="close" />} size="sm" variant="ghost" onClick={() => setQuote('')} />
    </div>
  ) : null
  // The files of a message on its way are that message's: none added or taken out meanwhile.
  const attachments = {
    canAttach: !sending,
    attachments: held.map(({ key, file }): AttachmentChipView => ({ key, name: file.name, size: file.size, sent: file.size, state: 'ready' })),
    onAddFiles: (added: File[]) => setFiles((old) => ({ ...old, [id]: [...(old[id] ?? []), ...added.map((file) => ({ key: `f${++serial.current}`, file }))] })),
    onRemoveAttachment: (key: string) => {
      if (sending) return
      // Uploaded already, into a send that failed: that upload is not this message's any more.
      handles.current.delete(handleKey(id, key))
      setFiles((old) => ({ ...old, [id]: (old[id] ?? []).filter((f) => f.key !== key) }))
    },
  }
  const runner = runners.find((r) => r.id === picked.runner)

  return (
    <div className="aui-mini" data-testid="agent-mini-chat">
      {failure?.id === id ? (
        <div className="aui-notice" data-tone="error" role="alert">
          <Icon icon="error" size="sm" color="inherit" />
          {formatError ? formatError(failure.error) : failure.error instanceof Error ? failure.error.message : String(failure.error)}
        </div>
      ) : null}
      {exists ? (
        <MiniConversation
          key={id}
          agent={agent}
          id={id}
          draft={drafts[id] ?? ''}
          onDraft={setDraft}
          onSend={send}
          formatError={formatError}
          artifacts={artifacts}
          onReadArtifact={onReadArtifact}
          aboveComposer={pointed}
          folderLabel={folderLabel}
          folderId={topic.workspaceId}
          folders={chosen ? [{ id: chosen.id, label: chosen.label ?? chosen.key }] : []}
          onChangeFolder={onChangeFolder}
          folderChanging={folderChanging}
          onGrow={grow}
          run={run}
          {...attachments}
        />
      ) : (
        <AgentChatWindow
          isDraft
          folderChanging={folderChanging}
          showTitle={false}
          density="compact"
          iconPickers
          session={{ id: `mini:${id}`, status: 'idle', runnerId: picked.runner, model: picked.model, effort: picked.effort, permissionMode: picked.mode, protocol: runner?.protocol ?? undefined }}
          items={[]}
          runners={[...runners]}
          target={target}
          emptyState={runners.length ? t('mini.empty') : t('mini.noRunner')}
          aboveComposer={pointed}
          draft={drafts[id] ?? ''}
          onDraftChange={setDraft}
          folderLabel={folderLabel}
          folderId={topic.workspaceId}
          folders={chosen ? [{ id: chosen.id, label: chosen.label ?? chosen.key }] : []}
          onPickFolder={onChangeFolder ? (folder) => { if (!folder && topic.workspaceId) onChangeFolder('default') } : undefined}
          onChooseFolder={onChangeFolder ? () => onChangeFolder('choose') : undefined}
          onPickRunner={(runnerId) => choose({ runner: runnerId, model: '', effort: '' })}
          onPickModel={(model) => choose({ model })}
          onPickEffort={(effort) => choose({ effort })}
          onPickMode={(mode) => choose({ mode })}
          onComposerGrow={grow}
          onReconnect={() => agent.reconnect()}
          formatError={formatError}
          onSend={send}
          {...attachments}
        />
      )}
    </div>
  )
}

function MiniConversation({
  agent,
  id,
  draft,
  onDraft,
  onSend,
  formatError,
  artifacts,
  onReadArtifact,
  aboveComposer,
  folderLabel,
  folderId,
  folders,
  onChangeFolder,
  folderChanging,
  onGrow,
  run,
  canAttach,
  attachments,
  onAddFiles,
  onRemoveAttachment,
}: {
  agent: AgentSide
  id: string
  draft: string
  onDraft: (text: string) => void
  onSend: (text: string) => Promise<void>
  formatError?: (e: unknown) => string
  artifacts?: AgentChatWindowProps['artifacts']
  onReadArtifact?: AgentChatWindowProps['onReadArtifact']
  aboveComposer: ReactNode
  folderLabel?: string
  folderId?: string
  folders: Array<{ id: string; label: string }>
  onChangeFolder?: (choice: 'choose' | 'default') => void
  folderChanging?: boolean
  onGrow?: (extra: number) => void
  /** Runs a command on the conversation; what fails is shown above it. */
  run: (work: Promise<unknown>) => void
  canAttach: boolean
  attachments: AttachmentChipView[]
  onAddFiles: (files: File[]) => void
  onRemoveAttachment: (key: string) => void
}) {
  const t = useT()
  const view = useStoreSnapshot(useMemo(() => agent.conversation(id), [agent, id]))
  const runners = useStoreSnapshot(agent.runners)
  const target = useStoreSnapshot(agent.target)
  if (!view) return <div className="aui-empty">{t('sessions.loading')}</div>
  return (
    <AgentChatWindow
      session={view.session}
      folderChanging={folderChanging}
      items={view.items}
      permissions={[...view.permissions]}
      runners={[...runners]}
      target={target}
      showTitle={false}
      density="compact"
      iconPickers
      aboveComposer={aboveComposer}
      draft={draft}
      onDraftChange={onDraft}
      canAttach={canAttach}
      attachments={attachments}
      onAddFiles={onAddFiles}
      onRemoveAttachment={onRemoveAttachment}
      folderLabel={folderLabel}
      folderId={folderId}
      folders={folders}
      onPickFolder={onChangeFolder ? (folder) => { if (!folder && folderId) onChangeFolder('default') } : undefined}
      onChooseFolder={onChangeFolder ? () => onChangeFolder('choose') : undefined}
      onComposerGrow={onGrow}
      onSend={onSend}
      onInterrupt={() => run(agent.interrupt(id))}
      onEndSession={() => run(agent.end(id))}
      onResume={() => agent.resume(id)}
      onLoadOlder={() => run(agent.loadOlder(id))}
      onPickModel={(model) => run(agent.setModel(id, model))}
      onPickEffort={(effort) => run(agent.setEffort(id, effort))}
      onPickMode={(mode) => run(agent.setMode(id, mode))}
      onGrantMode={(mode) => agent.setMode(id, mode)}
      onAuthenticate={(method) => agent.authenticate(id, method)}
      onReconnect={() => agent.reconnect()}
      onRespondPermission={(request, option, answers) => agent.respond(id, request, option, answers)}
      formatError={formatError}
      artifacts={artifacts}
      onReadArtifact={onReadArtifact}
    />
  )
}

/**
 * Whether the agent is at work in a conversation — a turn running, or an approval waiting — for a
 * host that holds still what the agent is about to rewrite. False for no id, or one not started.
 */
export function useAgentWorking(agent: AgentSide, id: string | null | undefined): boolean {
  const sessions = useStoreSnapshot(agent.sessions)
  const s = id ? sessions.find((x) => x.id === id) : undefined
  return !!s && (s.status === 'running' || s.status === 'starting' || s.pendingPermissions > 0)
}
