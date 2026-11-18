import { useState, useSyncExternalStore } from 'react'
import { AgentChatWindow, SessionList } from '@ari/agent-ui'
import { Button } from '@astryxdesign/core/Button'
import { EmptyState } from '@astryxdesign/core/EmptyState'
import { Badge } from '@astryxdesign/core/Badge'
import type { AppApi } from '../platform/api'
import { ErrorNotice, PageHead, useAction, useWords } from '../ui'
export function Agent({ api }: { api: AppApi }) {
  const w = useWords()
  const action = useAction()
  const [selected, select] = useState<string | null>(null)
  const sessions = useSyncExternalStore(api.agent.sessions.subscribe, api.agent.sessions.getSnapshot)
  return (
    <main className="page agent-page">
      <PageHead
        title={w('에이전트', 'Agent')}
        description={w('서버 연결 없이 이 앱에서 대화합니다.', 'Talk here without connecting to a server.')}
        action={<Badge variant="neutral" label={__BRAND__.productName} />}
      />
      <ErrorNotice error={action.error} />
      <div className="agent-layout">
        <aside className="session-rail">
          <Button
            variant="primary"
            label={w('새 대화', 'New conversation')}
            isLoading={action.busy}
            onClick={() => void action.run(async () => select(await api.agent.start({})))}
          />
          <SessionList
            sessions={[...sessions]}
            selectedId={selected}
            onOpen={select}
            onStop={(id) => void action.run(() => api.agent.end(id))}
          />
        </aside>
        <section className="conversation">
          {selected ? (
            <Conversation key={selected} id={selected} api={api} />
          ) : (
            <EmptyState
              title={w('무엇을 함께 하시겠습니까?', 'What would you like to work on?')}
              description={w(
                '새 대화를 시작하거나 목록에서 대화를 여십시오.',
                'Start a new conversation or choose one from the list.',
              )}
            />
          )}
        </section>
      </div>
    </main>
  )
}
function Conversation({ id, api }: { id: string; api: AppApi }) {
  const w = useWords()
  const action = useAction()
  const store = api.agent.conversation(id)
  const view = useSyncExternalStore(store.subscribe, store.getSnapshot)
  const runners = useSyncExternalStore(api.agent.runners.subscribe, api.agent.runners.getSnapshot)
  if (!view) return <EmptyState title={w('대화를 불러오는 중입니다', 'Loading conversation')} />
  return (
    <>
      <ErrorNotice error={action.error} />
      <AgentChatWindow
        session={view.session}
        items={view.items}
        permissions={[...view.permissions]}
        runners={[...runners]}
        canAttach={false}
        showTitle
        onSend={(text) => api.agent.send(id, text)}
        onInterrupt={() => void action.run(() => api.agent.interrupt(id))}
        onEndSession={() => void action.run(() => api.agent.end(id))}
        onRespondPermission={(request, option, answers) => api.agent.respond(id, request, option, answers)}
      />
    </>
  )
}
