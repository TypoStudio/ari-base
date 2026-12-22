// The chat window: the small chat, in a window of its own beside the screen that asked. The app
// opens it for a screen (`open_chat_window`) and hands over what the conversation is about — the
// id the screen keeps with its subject, the title, the context, instructions and work folder a
// first message starts it with, and the line the user pointed at. A call for an open window comes as an event,
// and stays on the window (`__APP_CHAT__`) for a page that was not listening yet. A retarget — the
// subject's conversation moved to another id or folder — comes as an event only, and is taken only
// while the window shows that subject, with the quote it shows.
// The window holds nothing of its own: the conversation is the app's, under that id.
import { useEffect, useRef, useState } from 'react'
import { AgentMiniChat, newConversationId, type MiniChatTopic } from '@ari/agent-ui'
import { Button } from '@astryxdesign/core/Button'
import { EmptyState } from '@astryxdesign/core/EmptyState'
import { Icon } from '@astryxdesign/core/Icon'
import { Archive, Bot, FolderSync, MessageSquarePlus, Plus } from 'lucide-react'
import type { AppApi } from '../platform/api'
import { IconTile } from '../art'
import { ErrorNotice, errorText, useAction, useLang, useWords } from '../ui'
import { NoticeDialog } from '../notice'
import { changeSubjectFolder } from '../platform/subjectFolder'

const text = (v: unknown): v is string => typeof v === 'string'

/** Both calls are about the same app object. */
const sameSubject = (a: MiniChatTopic, b: MiniChatTopic) => !!a.context && !!b.context && a.context.kind === b.context.kind && a.context.id === b.context.id

/** What the app handed over, as a call of its own (a new object each time), or null when it is not one. */
function callOf(value: unknown): MiniChatTopic | null {
  if (!value || typeof value !== 'object') return null
  const v = value as Record<string, unknown>
  if (!text(v.id) || !text(v.title)) return null
  const c = v.context as Record<string, unknown> | undefined
  return {
    id: v.id,
    title: v.title,
    ...(c && text(c.kind) && text(c.id) ? { context: { kind: c.kind, id: c.id, ...(text(c.title) ? { title: c.title } : {}) } } : {}),
    ...(text(v.instructions) ? { instructions: v.instructions } : {}),
    ...(text(v.workspaceId) ? { workspaceId: v.workspaceId } : {}),
    ...(text(v.quote) ? { quote: v.quote } : {}),
  }
}

export function Chat({ api }: { api: AppApi }) {
  const w = useWords()
  const lang = useLang()
  const [topic, setTopic] = useState(() => callOf(window.__APP_CHAT__))
  const shown = useRef(topic)
  shown.current = topic
  const action = useAction()
  const [conversationGeneration, setConversationGeneration] = useState(0)
  const newId = useRef<string | null>(null)
  const newSession = () => {
    const current = shown.current
    if (!current) return
    void action.run(async () => {
      const id = newConversationId()
      newId.current = id
      try {
        if (current.context) {
          const subject = { kind: current.context.kind, id: current.context.id }
          const saved = await api.subjectChat(subject)
          if (saved.chatId !== current.id || shown.current?.id !== current.id) throw new Error('subject_chat_changed')
          await api.subjectChat(subject, { expectedChatId: current.id, chatId: id, workspaceKey: saved.workspaceKey })
        }
        if (shown.current?.id === current.id) {
          setConversationGeneration((generation) => generation + 1)
          setTopic({ ...current, id, quote: undefined, keepQuote: false })
        }
      } finally {
        newId.current = null
      }
    })
  }
  const [folderChange, setFolderChange] = useState<'choose' | 'default' | null>(null)
  const changeFolder = (choice: 'choose' | 'default') => {
    const current = shown.current
    if (!current?.context) return
    void action.run(async () => {
      const changed = await changeSubjectFolder(api, current.context!, current.id, choice, () => shown.current?.id === current.id && shown.current?.context?.id === current.context?.id && shown.current?.context?.kind === current.context?.kind)
      if (changed && shown.current?.id === current.id) setTopic({ ...current, ...changed, context: changed.subject, keepQuote: true })
    })
  }
  useEffect(() => {
    const call = (e: Event) => {
      const detail = (e as CustomEvent<unknown>).detail
      const next = callOf(detail)
      if (!next) return
      if ((detail as { retarget?: unknown }).retarget === true && next.id === newId.current) return
      if ((detail as { retarget?: unknown }).retarget === true) setTopic((shown) => (shown && sameSubject(shown, next) ? { ...next, keepQuote: true } : shown))
      else setTopic(next)
    }
    window.addEventListener('app-chat', call)
    // A call that came while the page was starting — after its first look, before it listened — is
    // on the window by now.
    const latest = callOf(window.__APP_CHAT__)
    if (latest) setTopic((shown) => (shown && shown.id === latest.id && shown.quote === latest.quote && shown.workspaceId === latest.workspaceId ? shown : latest))
    return () => window.removeEventListener('app-chat', call)
  }, [])
  return (
    <main className="chat-page">
      <ErrorNotice error={action.error} />
      {topic ? (
        <>
          <header className="chat-page-head" title={topic.title}>
            <span className="chat-page-title">{topic.title}</span>
            <Button label={w('새 대화', 'New conversation')} icon={<Icon icon={Plus} />} size="sm" variant="secondary" isDisabled={action.busy} onClick={newSession} />
          </header>
          <AgentMiniChat
            key={conversationGeneration}
            agent={api.agent}
            topic={topic}
            formatError={(e) => errorText(e, lang === 'ko')}
            // A document the agent wrote opens over this window, read from its folder as it is now.
            onReadArtifact={(artifact) => api.readConversationDocument(topic.id, artifact.path ?? '')}
            // The window grows with the message box, so the transcript keeps its height. A refusal
            // leaves the window as it is: the box scrolls as it would anyway.
            onGrow={(extra) => void api.growChatWindow(extra).catch(() => {})}
            onChangeFolder={topic.context ? (choice) => {
              if (api.agent.sessions.getSnapshot().some((s) => s.id === topic.id && !s.lost)) setFolderChange(choice)
              else changeFolder(choice)
            } : undefined}
            folderChanging={action.busy}
          />
        </>
      ) : (
        <EmptyState
          icon={<IconTile icon={Bot} tone="blue" size="lg" />}
          title={w('여기에 대화가 열립니다', 'The conversation opens here')}
          description={w('화면의 줄에서 에이전트를 부르십시오.', 'Ask the agent from a line on a screen.')}
        />
      )}
      <NoticeDialog isOpen={folderChange !== null} onOpenChange={(open) => !open && setFolderChange(null)}
        tone="question" icon={FolderSync}
        title={w('새 대화로 폴더를 변경할까요?', 'Change the folder in a new conversation?')}
        points={[
          { icon: MessageSquarePlus, text: w('바꾼 폴더에서 새 대화가 시작됩니다.', 'A new conversation starts in the new folder.') },
          { icon: Archive, text: w('지금까지의 대화는 목록에 그대로 남습니다.', 'The conversation so far stays in the list.'), mood: 'good' },
        ]}
        actionLabel={w('계속', 'Continue')} cancelLabel={w('취소', 'Cancel')}
        onAction={() => { const choice = folderChange; setFolderChange(null); if (choice) changeFolder(choice) }} />
    </main>
  )
}
