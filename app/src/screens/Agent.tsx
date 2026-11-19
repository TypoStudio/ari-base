import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  AgentChatWindow,
  SessionList,
  TargetStatusChip,
  PERMISSION_MODES,
  useStoreSnapshot,
  useT,
  type AttachmentChipView,
} from '@ari/agent-ui'
import { Button } from '@astryxdesign/core/Button'
import { EmptyState } from '@astryxdesign/core/EmptyState'
import { Selector } from '@astryxdesign/core/Selector'
import type { AppApi } from '../platform/api'
import { ErrorNotice, PageHead, useAction, useResource, useWords } from '../ui'
import { RunnerGuide, useNoRunner } from './RunnerGuide'

export function Agent({ api }: { api: AppApi }) {
  const w = useWords()
  const t = useT()
  const action = useAction()
  const [selected, setSelected] = useState<string | null>(null)
  // A conversation the app asked this window to show (a note's "talk to the agent"): set by the
  // window's initialization script, or sent to an open window. It is kept until the list has it,
  // and dropped when the user picks something else first.
  const [focus, setFocus] = useState<string | null>(() => window.__APP_FOCUS_CONVERSATION__ ?? null)
  const select = (id: string | null) => {
    setFocus(null)
    setSelected(id)
  }
  const [runner, setRunner] = useState('')
  const [model, setModel] = useState('')
  const [workspace, setWorkspace] = useState('')
  const [mode, setMode] = useState('')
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
      setSelected(focus)
      setFocus(null)
    }
  }, [focus, sessions])
  // The real adapter answers [] until it is attached, so read the folders again when the status changes.
  const folders = useResource(useCallback(() => api.agent.listWorkspaces(), [api.agent, target.status]))
  // No choice: the start falls back to the saved default runner, never silently to the first one.
  const currentRunner = runners.find((r) => r.id === runner)
  return (
    <main className="page agent-page">
      <PageHead
        title={w('대화', 'Conversations')}
        description={w('에이전트와 나눈 대화가 모두 여기에 있습니다.', 'Every conversation with your agent is here.')}
        action={<TargetStatusChip {...target} onReconnect={() => action.run(api.agent.reconnect)} />}
      />
      <ErrorNotice error={action.error || folders.error} />
      <div className="agent-layout">
        <aside className="session-rail">
          <div className="stack conversation-start">
            <Selector
              label={w('에이전트', 'Runner')}
              value={runner}
              width="100%"
              options={[
                { value: '', label: w('기본 에이전트', 'Default runner') },
                ...runners.map((r) => ({ value: r.id, label: r.name })),
              ]}
              onChange={(v) => {
                setRunner(v)
                setModel('')
              }}
            />
            <Selector
              label={w('모델', 'Model')}
              value={model}
              width="100%"
              options={[
                { value: '', label: w('기본 모델', 'Default model') },
                ...(currentRunner?.models ?? []).map((m) => ({ value: m, label: m })),
              ]}
              onChange={setModel}
            />
            <Selector
              label={w('작업 폴더', 'Work folder')}
              value={workspace}
              width="100%"
              options={[
                { value: '', label: w('기본 작업 폴더', 'Default work folder') },
                ...(folders.value ?? [])
                  .filter((f) => f.hasRoot)
                  .map((f) => ({ value: f.id, label: f.label ?? f.key })),
              ]}
              onChange={setWorkspace}
            />
            <Selector
              label={w('권한 모드', 'Permission mode')}
              value={mode}
              width="100%"
              options={PERMISSION_MODES.map((m) => ({
                value: m,
                label: t(m ? `mode.${m}` : 'mode.default'),
              }))}
              onChange={setMode}
            />
            <Button
              variant="primary"
              label={w('새 대화', 'New conversation')}
              isLoading={action.busy}
              isDisabled={target.status !== 'direct'}
              onClick={() =>
                void action.run(async () =>
                  // With no runner to hold it, the runner guide window rather than a refusal.
                  noRunner || runners.length === 0
                    ? api.openWindow('guide')
                    : select(
                    await api.agent.start({
                      runnerId: runner || undefined,
                      model: model || undefined,
                      workspaceId: workspace || undefined,
                      permissionMode: mode || undefined,
                    }),
                  ),
                )
              }
            />
          </div>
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
          ) : noRunner ? (
            <div className="conversation-guide">
              <RunnerGuide api={api} />
            </div>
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
  // Stop and End have their own locks: the shared one can be held for minutes (a bypass mode waits
  // for the native confirm window), and a dropped Stop would look like one that worked.
  const interrupt = useAction()
  const end = useAction()
  const view = useStoreSnapshot(useMemo(() => api.agent.conversation(id), [api.agent, id]))
  const runners = useStoreSnapshot(api.agent.runners)
  const target = useStoreSnapshot(api.agent.target)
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
  if (!view) return <EmptyState title={w('대화를 불러오는 중입니다', 'Loading conversation')} />
  return (
    <>
      <ErrorNotice error={interrupt.error || end.error || action.error} />
      <AgentChatWindow
        session={view.session}
        items={view.items}
        permissions={[...view.permissions]}
        runners={[...runners]}
        target={target}
        showTitle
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
          setAttachments((old) => old.filter((a) => !sent.some((s) => s.key === a.key)))
        }}
        onInterrupt={() => void interrupt.run(() => api.agent.interrupt(id))}
        onEndSession={() => void end.run(() => api.agent.end(id))}
        onResume={() => api.agent.resume(id)}
        onLoadOlder={() => void action.run(() => api.agent.loadOlder(id))}
        onPickModel={(v) => void action.run(() => api.agent.setModel(id, v))}
        onPickEffort={(v) => void action.run(() => api.agent.setEffort(id, v))}
        onPickMode={(v) => void action.run(() => api.agent.setMode(id, v))}
        onGrantMode={(v) => api.agent.setMode(id, v)}
        onAuthenticate={(v) => api.agent.authenticate(id, v)}
        onReconnect={() => api.agent.reconnect()}
        onRespondPermission={(request, option, answers) => api.agent.respond(id, request, option, answers)}
      />
    </>
  )
}
