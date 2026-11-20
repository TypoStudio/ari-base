// The chat window: the small chat, in a window of its own beside the screen that asked. The app
// opens it for a screen (`open_chat_window`) and hands over what the conversation is about — the
// id the screen keeps with its subject, the title, the context, instructions and work folder a
// first message starts it with, and the line the user pointed at. A call for an open window comes as an event,
// and stays on the window (`__APP_CHAT__`) for a page that was not listening yet. A retarget — the
// subject's conversation moved to another id or folder — comes as an event only, and is taken only
// while the window shows that subject, with the quote it shows.
// The window holds nothing of its own: the conversation is the app's, under that id.
import { useEffect, useState } from 'react'
import { AgentMiniChat, type MiniChatTopic } from '@ari/agent-ui'
import { EmptyState } from '@astryxdesign/core/EmptyState'
import { Icon } from '@astryxdesign/core/Icon'
import { MessageSquare } from 'lucide-react'
import type { AppApi } from '../platform/api'
import { errorText, useLang, useWords } from '../ui'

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
  useEffect(() => {
    const call = (e: Event) => {
      const detail = (e as CustomEvent<unknown>).detail
      const next = callOf(detail)
      if (!next) return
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
      {topic ? (
        <>
          <header className="chat-page-head" title={topic.title}>
            {topic.title}
          </header>
          <AgentMiniChat
            agent={api.agent}
            topic={topic}
            formatError={(e) => errorText(e, lang === 'ko')}
            // The window grows with the message box, so the transcript keeps its height. A refusal
            // leaves the window as it is: the box scrolls as it would anyway.
            onGrow={(extra) => void api.growChatWindow(extra).catch(() => {})}
          />
        </>
      ) : (
        <EmptyState
          icon={<Icon icon={MessageSquare} color="secondary" />}
          title={w('여기에 대화가 열립니다', 'The conversation opens here')}
          description={w('화면의 줄에서 에이전트를 부르십시오.', 'Ask the agent from a line on a screen.')}
        />
      )}
    </main>
  )
}
