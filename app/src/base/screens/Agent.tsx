// The conversation window: the list of conversations on the left, the open one filling the rest.
// A new conversation begins as a draft — an empty transcript and the composer, whose bar carries the
// choices (agent, model, work folder, thinking effort, permissions) — and is started by its first message.
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  AgentChatWindow,
  newConversationId,
  SessionList,
  TargetStatusChip,
  useStoreSnapshot,
  type AttachmentChipView,
  type ChatArtifact,
  type ChatSessionView,
  type ConversationContext,
  type WorkspaceFolderView,
} from '@ari/agent-ui'
import { Button } from '@astryxdesign/core/Button'
import { EmptyState } from '@astryxdesign/core/EmptyState'
import { Spinner } from '@astryxdesign/core/Spinner'
import { Archive, FolderSync, MessageSquarePlus, MessagesSquare } from 'lucide-react'
import type { AppApi } from '../platform/api'
import { IconTile } from '../art'
import { ErrorNotice, errorText, useAction, useLang, useResource, useWords } from '../ui'
import { NoticeDialog } from '../notice'
import { RunnerGuide, useNoRunner } from './RunnerGuide'
import { changeSubjectFolder } from '../platform/subjectFolder'

/** What a new conversation starts with. '' is the default of each. */
interface Choices {
  runner: string
  model: string
  workspace: string
  effort: string
  mode: string
}
/** A file a draft holds: it can only be uploaded into a conversation, and there is none yet. */
interface Held {
  key: string
  file: File
}
/**
 * A first message that started its conversation but did not go out: it is put back there, whenever
 * that conversation is opened. `staged` are the files already uploaded into it (kept, not uploaded
 * again — each copy would count toward the conversation's limits), `files` those that were not, and
 * `effort` the thinking effort that was picked and not applied yet.
 */
interface Unsent {
  text: string
  staged: Array<{ name: string; size: number; handle: string }>
  files: File[]
  effort: string
  error: unknown
}

export function Agent({ api }: { api: AppApi }) {
  const w = useWords()
  const action = useAction()
  const [selected, setSelected] = useState<string | null>(null)
  const [drafting, setDrafting] = useState(false)
  // The draft's message and files live here, not in the pane: looking at another conversation and
  // coming back finds them as they were.
  const [draftText, setDraftText] = useState('')
  const [draftFiles, setDraftFiles] = useState<Held[]>([])
  const [draftSubject, setDraftSubject] = useState<{ id: string; context: ConversationContext; instructions: string } | null>(null)
  const [folderChange, setFolderChange] = useState<{ session: ChatSessionView; choice: string; draft: string } | null>(null)
  const [sendingFirst, setSendingFirst] = useState(false)
  const [unsent, setUnsent] = useState<Record<string, Unsent>>({})
  // Counts the times the user went somewhere: a first message that settles after that leaves the
  // window where the user took it.
  const place = useRef(0)
  // A conversation the app asked this window to show (a subject's "talk to the agent"): set by the
  // window's initialization script, or sent to an open window. It is kept until the list has it,
  // and dropped when the user picks something else first.
  const [focus, setFocus] = useState<string | null>(() => window.__APP_FOCUS_CONVERSATION__ ?? null)
  const select = (id: string | null) => {
    place.current += 1
    setFocus(null)
    setDrafting(false)
    setSelected(id)
  }
  // No choice: the start falls back to the saved default runner, never silently to the first one.
  const [choices, setChoices] = useState<Choices>({ runner: '', model: '', workspace: '', effort: '', mode: '' })
  // AgentSide already exposes the package adapter's view models; the shared snapshot hook reads them.
  const sessions = useStoreSnapshot(api.agent.sessions)
  const runners = useStoreSnapshot(api.agent.runners)
  const target = useStoreSnapshot(api.agent.target)
  const noRunner = useNoRunner(api.agent)
  useEffect(() => {
    const show = (e: Event) => {
      const id = (e as CustomEvent<unknown>).detail
      if (typeof id === 'string') setFocus(id)
    }
    window.addEventListener('app-focus-conversation', show)
    return () => window.removeEventListener('app-focus-conversation', show)
  }, [])
  useEffect(() => {
    if (focus && sessions.some((s) => s.id === focus)) {
      place.current += 1
      setSelected(focus)
      setDrafting(false)
      setFocus(null)
    }
  }, [focus, sessions])
  // The real adapter answers [] until it is attached, so read the folders again when the status changes.
  const folders = useResource(useCallback(() => api.agent.listWorkspaces(), [api.agent, target.status]))
  const changeDraftSubjectFolder = (choice: 'choose' | 'default') => {
    const current = draftSubject
    if (!current) return
    void action.run(async () => {
      const here = place.current
      const changed = await changeSubjectFolder(api, current.context, current.id, choice, () => place.current === here)
      if (!changed || place.current !== here) return
      await folders.refresh()
      if (place.current !== here) return
      setDraftSubject({ id: changed.id, context: changed.subject, instructions: changed.instructions })
      setChoices((old) => ({ ...old, workspace: changed.workspaceId ?? '' }))
    })
  }
  /**
   * The draft's first message: the conversation is started with the choices made, then the message
   * goes into it. A start that fails rejects, and the draft stays as it was. Once it has started,
   * nothing rejects: whatever fails is kept for that conversation (`unsent`) rather than starting a
   * second one on the next try.
   */
  const sendFirst = async (text: string) => {
    const here = ++place.current
    const picked = choices
    const files = draftFiles
    setSendingFirst(true)
    let id: string
    try {
      id = await api.agent.start({
        ...(draftSubject ? { conversationId: draftSubject.id, context: draftSubject.context, instructions: draftSubject.instructions } : {}),
        runnerId: picked.runner || undefined,
        model: picked.model || undefined,
        workspaceId: picked.workspace || undefined,
        permissionMode: picked.mode || undefined,
      })
    } catch (e) {
      setSendingFirst(false)
      // The composer puts the text back itself — unless the user has left the draft meanwhile.
      setDraftText((now) => (now.trim() ? now : text))
      throw e
    }
    setDraftFiles([])
    const staged: Unsent['staged'] = []
    let effort = picked.effort
    try {
      if (effort) {
        await api.agent.setEffort(id, effort)
        effort = ''
      }
      for (const { file } of files) staged.push({ name: file.name, size: file.size, handle: await api.agent.stageFile(id, file) })
      await api.agent.send(
        id,
        text,
        staged.length ? { ids: staged.map((f) => f.handle), shown: staged.map((f) => ({ name: f.name })) } : undefined,
      )
    } catch (error) {
      const left = files.slice(staged.length).map((f) => f.file)
      setUnsent((old) => ({ ...old, [id]: { text, staged, files: left, effort, error } }))
    }
    setSendingFirst(false)
    // Into the new conversation, if the user is still on the draft that sent it.
    if (place.current === here) {
      setSelected(id)
      setDrafting(false)
    }
  }
  return (
    <main className="agent-page">
      <aside className="session-rail" aria-label={w('대화 목록', 'Conversation list')}>
        <header className="rail-head">
          <h1 className="rail-title">{w('대화', 'Conversations')}</h1>
          <Button
            variant="primary"
            size="sm"
            style={{ fontSize: 'var(--font-size-sm)' }}
            label={w('새 대화', 'New conversation')}
            isLoading={action.busy}
            isDisabled={target.status !== 'direct' || sendingFirst}
            onClick={() =>
              void action.run(async () => {
                // With no runner to hold it, the runner guide window rather than a refusal.
                if (noRunner || runners.length === 0) return api.openWindow('guide')
                select(null)
                setDraftSubject(null)
                setDrafting(true)
              })
            }
          />
        </header>
        {target.status !== 'direct' && (
          <div className="rail-status">
            <TargetStatusChip {...target} onReconnect={() => action.run(api.agent.reconnect)} />
          </div>
        )}
        <div className="rail-list">
          <SessionList
            sessions={[...sessions]}
            selectedId={selected}
            onOpen={select}
            onStop={(id) => void action.run(() => api.agent.end(id))}
          />
        </div>
      </aside>
      <section className="conversation" aria-label={w('대화', 'Conversation')}>
        <ErrorNotice error={action.error || folders.error} />
        {selected ? (
          <Conversation
            key={selected}
            id={selected}
            api={api}
            unsent={unsent[selected] ?? null}
            onRestored={() => setUnsent(({ [selected]: _, ...rest }) => rest)}
            folders={folders.value ?? []}
            folderChanging={action.busy}
            onChangeFolder={(session, choice, draft) => {
              if (draftText.trim() || draftFiles.length) {
                void action.run(async () => { throw new Error(w('기존 새 대화 초안을 보내거나 비운 뒤 폴더를 변경하십시오.', 'Send or clear the existing new-conversation draft before changing folders.')) })
                return
              }
              setFolderChange({ session, choice, draft })
            }}
          />
        ) : noRunner ? (
          <div className="conversation-guide">
            <RunnerGuide api={api} />
          </div>
        ) : drafting ? (
          <Draft
            api={api}
            choices={choices}
            onChoose={(patch) => {
              if (draftSubject && patch.workspace !== undefined && patch.workspace !== choices.workspace) {
                if (!patch.workspace) changeDraftSubjectFolder('default')
                return
              }
              setChoices((old) => ({ ...old, ...patch }))
            }}
            onChooseFolder={() => {
              if (draftSubject) { changeDraftSubjectFolder('choose'); return }
              void action.run(async () => {
              const here = place.current
              const key = `conversations/${newConversationId()}`
              const chosen = await api.registerFolder(key)
              if (!chosen) {
                const empty = (await api.agent.listWorkspaces()).find((f) => f.key === key && !f.hasRoot)
                if (empty) await api.removeFolder(empty.id)
                return
              }
              if (place.current !== here) {
                await api.removeFolder(chosen.id).catch(() => {})
                return
              }
              await folders.refresh()
              if (place.current !== here) return
              setChoices((old) => ({ ...old, workspace: chosen.id }))
              })
            }}
            folders={(folders.value ?? []).filter((folder) => folder.id === choices.workspace)}
            text={draftText}
            onText={setDraftText}
            files={draftFiles}
            onFiles={setDraftFiles}
            sending={sendingFirst || action.busy}
            onSend={sendFirst}
          />
        ) : (
          <div className="conversation-empty">
            <EmptyState
              icon={<IconTile icon={MessagesSquare} tone="blue" size="lg" />}
              title={w('무엇을 함께 하시겠습니까?', 'What would you like to work on?')}
              description={w(
                '새 대화를 시작하거나 목록에서 대화를 여십시오.',
                'Start a new conversation or choose one from the list.',
              )}
            />
          </div>
        )}
      </section>
      <NoticeDialog isOpen={folderChange !== null} onOpenChange={(open) => !open && setFolderChange(null)}
        tone="question" icon={FolderSync}
        title={w('새 대화로 폴더를 변경할까요?', 'Change the folder in a new conversation?')}
        points={[
          { icon: MessageSquarePlus, text: w('바꾼 폴더에서 새 대화가 시작됩니다.', 'A new conversation starts in the new folder.') },
          { icon: Archive, text: w('지금까지의 대화는 목록에 그대로 남습니다.', 'The conversation so far stays in the list.'), mood: 'good' },
        ]}
        actionLabel={w('계속', 'Continue')} cancelLabel={w('취소', 'Cancel')}
        onAction={() => {
          const pending = folderChange
          setFolderChange(null)
          if (!pending) return
          void action.run(async () => {
            const here = place.current
            let workspace = pending.choice === '__choose_folder__' ? '' : pending.choice
            let subject: typeof draftSubject = null
            if (pending.session.context) {
              const result = await changeSubjectFolder(api, pending.session.context, pending.session.id, pending.choice === '' ? 'default' : 'choose', () => place.current === here)
              if (!result) return
              workspace = result.workspaceId ?? ''
              subject = { id: result.id, context: result.subject, instructions: result.instructions }
            } else if (pending.choice === '__choose_folder__') {
              const chosen = await api.registerFolder(`conversations/${newConversationId()}`)
              if (!chosen) return
              if (place.current !== here) { await api.removeFolder(chosen.id).catch(() => {}); return }
              workspace = chosen.id
            }
            if (place.current !== here) return
            await folders.refresh()
            if (place.current !== here) return
            select(null)
            setChoices({ runner: pending.session.runnerId, model: pending.session.model, effort: pending.session.effort ?? '', mode: pending.session.permissionMode ?? '', workspace })
            setDraftText(pending.draft)
            setDraftFiles([])
            setDraftSubject(subject)
            setDrafting(true)
          })
        }} />
    </main>
  )
}

/**
 * A conversation that has not started. Nothing reaches the app until the first message is sent
 * (`sendFirst`). Its message and files are the window's, so they outlive the pane.
 */
function Draft({
  api,
  choices,
  onChoose,
  onChooseFolder,
  folders,
  text,
  onText,
  files,
  onFiles,
  sending,
  onSend,
}: {
  api: AppApi
  choices: Choices
  onChoose: (patch: Partial<Choices>) => void
  onChooseFolder: () => void
  folders: WorkspaceFolderView[]
  text: string
  onText: (text: string) => void
  files: Held[]
  onFiles: (change: (old: Held[]) => Held[]) => void
  sending: boolean
  onSend: (text: string) => Promise<void>
}) {
  const w = useWords()
  const lang = useLang()
  const runners = useStoreSnapshot(api.agent.runners)
  const target = useStoreSnapshot(api.agent.target)
  const serial = useRef(0)
  const runner = runners.find((r) => r.id === choices.runner)
  return (
    <AgentChatWindow
      isDraft
      folderChanging={sending}
      session={{
        id: 'draft',
        title: w('새 대화', 'New conversation'),
        status: 'idle',
        runnerId: choices.runner,
        model: choices.model,
        effort: choices.effort,
        permissionMode: choices.mode,
        protocol: runner?.protocol ?? undefined,
      }}
      items={[]}
      runners={[...runners]}
      target={target}
      emptyState={w(
        '메시지를 보내면 대화가 시작됩니다. 에이전트·모델·작업 폴더·권한은 아래에서 선택하십시오.',
        'Your first message starts the conversation. Choose the agent, model, work folder and permissions below.',
      )}
      draft={text}
      onDraftChange={onText}
      // The files of a message on its way are that message's: none added or taken out meanwhile.
      canAttach={!sending}
      attachments={files.map(
        ({ key, file }): AttachmentChipView => ({ key, name: file.name, size: file.size, sent: file.size, state: 'ready' }),
      )}
      onAddFiles={(added) =>
        onFiles((old) => [...old, ...added.map((file) => ({ key: `${Date.now()}-${++serial.current}`, file }))])
      }
      onRemoveAttachment={(key) => !sending && onFiles((old) => old.filter((f) => f.key !== key))}
      folders={folders.filter((f) => f.hasRoot).map((f) => ({ id: f.id, label: f.label ?? f.key }))}
      folderId={choices.workspace}
      onPickFolder={(workspace) => onChoose({ workspace })}
      onChooseFolder={onChooseFolder}
      onPickRunner={(id) => onChoose({ runner: id, model: '', effort: '' })}
      onPickModel={(model) => onChoose({ model })}
      onPickEffort={(effort) => onChoose({ effort })}
      onPickMode={(mode) => onChoose({ mode })}
      onReconnect={() => api.agent.reconnect()}
      formatError={(e) => errorText(e, lang === 'ko')}
      onSend={onSend}
    />
  )
}

function Conversation({
  id,
  api,
  unsent,
  onRestored,
  folders,
  onChangeFolder,
  folderChanging,
}: {
  id: string
  api: AppApi
  unsent: Unsent | null
  onRestored: () => void
  folders: WorkspaceFolderView[]
  onChangeFolder: (session: ChatSessionView, choice: string, draft: string) => void
  folderChanging: boolean
}) {
  const w = useWords()
  const action = useAction()
  // Stop and End have their own locks: the shared one can be held for minutes (a bypass mode waits
  // for the native confirm window), and a dropped Stop would look like one that worked.
  const interrupt = useAction()
  const end = useAction()
  const view = useStoreSnapshot(useMemo(() => api.agent.conversation(id), [api.agent, id]))
  const runners = useStoreSnapshot(api.agent.runners)
  const target = useStoreSnapshot(api.agent.target)
  const [draft, setDraft] = useState('')
  const [startError, setStartError] = useState<unknown>(null)
  const lang = useLang()
  // A document the agent wrote, for the panel beside the conversation: read from its folder as it is now.
  const readDocument = useCallback((artifact: ChatArtifact) => api.readConversationDocument(id, artifact.path ?? ''), [api, id])
  const [attachments, setAttachments] = useState<Array<AttachmentChipView & { handle?: string }>>([])
  const serial = useRef(0)
  const upload = (files: File[]) => {
    for (const file of files) {
      const key = String(++serial.current)
      setAttachments((old) => [
        ...old,
        { key, name: file.name, size: file.size, sent: 0, state: 'uploading' },
      ])
      void api.agent
        .stageFile(id, file, (sent) =>
          setAttachments((old) => old.map((a) => (a.key === key ? { ...a, sent } : a))),
        )
        .then(
          (handle) =>
            setAttachments((old) =>
              old.map((a) => (a.key === key ? { ...a, handle, state: 'ready', sent: file.size } : a)),
            ),
          () =>
            setAttachments((old) =>
              old.map((a) =>
                a.key === key
                  ? { ...a, state: 'failed', error: w('업로드하지 못했습니다.', 'Upload failed.') }
                  : a,
              ),
            ),
        )
    }
  }
  // A first message that did not go out comes back as this conversation's draft — whether the
  // window arrives here with it or the conversation was already open: its text, the files already
  // uploaded (as they are), the rest uploaded now, the effort that was picked. Once for each (the
  // ref keeps a re-run of the effect from doing it twice).
  const restored = useRef<Unsent | null>(null)
  useEffect(() => {
    if (!unsent || restored.current === unsent) return
    restored.current = unsent
    setDraft((now) => (now.trim() ? `${unsent.text}\n${now}` : unsent.text))
    setStartError(unsent.error)
    setAttachments((old) => [
      ...unsent.staged.map((f) => ({
        key: `kept-${++serial.current}`,
        name: f.name,
        size: f.size,
        sent: f.size,
        state: 'ready' as const,
        handle: f.handle,
      })),
      ...old,
    ])
    if (unsent.files.length) upload(unsent.files)
    if (unsent.effort) void action.run(() => api.agent.setEffort(id, unsent.effort))
    onRestored()
  }, [unsent]) // eslint-disable-line react-hooks/exhaustive-deps
  if (!view)
    return (
      <div className="conversation-empty">
        <EmptyState icon={<Spinner />} title={w('대화를 불러오는 중입니다', 'Loading conversation')} />
      </div>
    )
  return (
    <>
      <ErrorNotice error={interrupt.error || end.error || action.error || startError} />
      <AgentChatWindow
        session={view.session}
        folderChanging={folderChanging}
        items={view.items}
        permissions={[...view.permissions]}
        runners={[...runners]}
        target={target}
        showTitle
        onReadArtifact={readDocument}
        formatError={(e) => errorText(e, lang === 'ko')}
        draft={draft}
        onDraftChange={setDraft}
        canAttach
        attachments={attachments}
        onAddFiles={upload}
        onRemoveAttachment={(key) => setAttachments((old) => old.filter((a) => a.key !== key))}
        onSend={async (text) => {
          // Failed or uploading files stay visible; never silently send a partial selection.
          if (attachments.some((a) => a.state !== 'ready' || !a.handle))
            throw new Error('attachment_not_ready')
          const sent = attachments
          await api.agent.send(
            id,
            text,
            sent.length
              ? { ids: sent.map((a) => a.handle!), shown: sent.map((a) => ({ name: a.name })) }
              : undefined,
          )
          setStartError(null)
          setAttachments((old) => old.filter((a) => !sent.some((s) => s.key === a.key)))
        }}
        onInterrupt={() => void interrupt.run(() => api.agent.interrupt(id))}
        onEndSession={() => void end.run(() => api.agent.end(id))}
        onResume={() => api.agent.resume(id)}
        onLoadOlder={() => void action.run(() => api.agent.loadOlder(id))}
        onPickModel={(v) => void action.run(() => api.agent.setModel(id, v))}
        onPickEffort={(v) => void action.run(() => api.agent.setEffort(id, v))}
        onPickMode={(v) => void action.run(() => api.agent.setMode(id, v))}
        folders={folders.filter((f) => f.hasRoot && f.id === view.session.workspaceId).map((f) => ({ id: f.id, label: f.label ?? f.key }))}
        folderId={view.session.workspaceId ?? ''}
        onPickFolder={(folder) => {
          if (folder === (view.session.workspaceId ?? '')) return
          if (attachments.length) { setStartError(new Error(w('첨부파일을 보내거나 제거한 뒤 폴더를 변경하십시오.', 'Send or remove attachments before changing folders.'))); return }
          onChangeFolder(view.session, folder, draft)
        }}
        onChooseFolder={() => {
          if (attachments.length) { setStartError(new Error(w('첨부파일을 보내거나 제거한 뒤 폴더를 변경하십시오.', 'Send or remove attachments before changing folders.'))); return }
          onChangeFolder(view.session, '__choose_folder__', draft)
        }}
        onGrantMode={(v) => api.agent.setMode(id, v)}
        onAuthenticate={(v) => api.agent.authenticate(id, v)}
        onReconnect={() => api.agent.reconnect()}
        onRespondPermission={(request, option, answers) => api.agent.respond(id, request, option, answers)}
      />
    </>
  )
}
