// /sessions/:id — one conversation in @ari/agent-ui's chat window, wired to the agent side.
import { useMemo, useState } from 'react'
import { Banner } from '@astryxdesign/core/Banner'
import { Button } from '@astryxdesign/core/Button'
import { EmptyState } from '@astryxdesign/core/EmptyState'
import { AgentChatWindow } from '@ari/agent-ui'
import { useAgent, useStore } from '../agent/AgentProvider'
import { OutsideNotice } from '../OutsideNotice'
import { useText } from '../text'

export function Session({ id }: { id: string }) {
  const t = useText()
  const agent = useAgent()
  const view = useStore(useMemo(() => agent.conversation(id), [agent, id]))
  const runners = useStore(agent.runners)
  const target = useStore(agent.target)
  const [failed, setFailed] = useState(false)
  const report = (p: Promise<unknown>) => void p.then(() => setFailed(false), () => setFailed(true))
  if (!agent.inApp) return <OutsideNotice />
  if (!view)
    return <EmptyState title={t('session.notFound')} description={t('session.notFoundHint')} actions={<Button label={t('session.back')} href="/sessions" />} />
  return (
    <div className="web-chat">
      {failed && <Banner status="error" title={t('action.failed')} container="section" collapsible={false} isDismissable onDismiss={() => setFailed(false)} />}
      <div className="web-chat-body">
        <AgentChatWindow
          session={view.session}
          items={view.items}
          permissions={[...view.permissions]}
          runners={[...runners]}
          target={target}
          onSend={(text) => agent.send(id, text)}
          onInterrupt={() => report(agent.interrupt(id))}
          onEndSession={() => report(agent.end(id))}
          onResume={() => agent.resume(id)}
          onLoadOlder={() => report(agent.loadOlder(id))}
          onPickModel={(model) => report(agent.setModel(id, model))}
          onPickEffort={(effort) => report(agent.setEffort(id, effort))}
          onPickMode={(mode) => report(agent.setMode(id, mode))}
          onGrantMode={(mode) => agent.setMode(id, mode)}
          onAuthenticate={(methodId) => agent.authenticate(id, methodId)}
          onReconnect={() => agent.reconnect()}
          onRespondPermission={(requestId, optionId, answers) => agent.respond(id, requestId, optionId, answers)}
        />
      </div>
    </div>
  )
}
