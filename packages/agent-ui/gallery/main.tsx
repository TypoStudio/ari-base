// Gallery: every component with fixture data in its main states, Korean and English, light and dark.
// Not shipped: built only by `yarn workspace @ari/agent-ui gallery` / `gallery:build`.
// URL switches (?lang=en&mode=dark#section) so a screenshot run and a human see the same page.
import '@astryxdesign/core/reset.css'
import '@astryxdesign/core/astryx.css'
import '@astryxdesign/theme-neutral/theme.css'
import '../src/agent-ui.css'
import './gallery.css'

import { StrictMode, useCallback, useEffect, useRef, useState, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { Theme } from '@astryxdesign/core/theme'
import { neutralTheme } from '@astryxdesign/theme-neutral/built'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { Heading } from '@astryxdesign/core/Heading'
import { HStack } from '@astryxdesign/core/HStack'
import { SegmentedControl, SegmentedControlItem } from '@astryxdesign/core/SegmentedControl'
import { Text } from '@astryxdesign/core/Text'
import {
  AccountSettings,
  AgentChatWindow,
  AgentLinkPolicyProvider,
  AgentMarkdown,
  AgentUiI18nProvider,
  DiffView,
  FloatingWindow,
  PermissionBox,
  SessionList,
  TargetStatusChip,
  Toasts,
  parseUnifiedDiff,
  useWindowStack,
  type ChatSessionView,
  type Lang,
  type TimelineItem,
  type ToastView,
} from '../src'
import * as fx from './fixtures'
import { longAnswer } from './longAnswer'

const q = new URLSearchParams(location.search)
const initialLang: Lang = q.get('lang') === 'en' ? 'en' : 'ko'
const initialMode = q.get('mode') === 'dark' ? 'dark' : 'light'

function setQuery(k: string, v: string) {
  const p = new URLSearchParams(location.search)
  p.set(k, v)
  history.replaceState(null, '', `${location.pathname}?${p}${location.hash}`)
}

/** `?solo=<name>`: one conversation window filling the page, for a screenshot beside the template. */
function Solo({ name, lang }: { name: string; lang: Lang }) {
  const noop = () => {}
  const compact = name === 'chat-compact'
  const items =
    name === 'chat'
      ? [...fx.conversation(lang), ...fx.streamingTail(T(lang, '테스트를 고치고 있습니다.', 'Fixing the test.'))]
      : name === 'chat-subagent'
        ? fx.subagentConversation(lang)
        : fx.documentConversation(lang)
  const running = name === 'chat' || name === 'chat-subagent'
  return (
    <div style={{ height: '100dvh', display: 'flex', flexDirection: 'column' }}>
      <AgentChatWindow
        session={fx.chatSession(lang, running ? { status: 'running', turnStartedAt: fx.NOW - 74_000 } : {})}
        items={items}
        runners={fx.runners}
        target={{ status: 'direct' }}
        density={compact ? 'compact' : undefined}
        showTitle={!compact}
        canAttach
        attachments={[]}
        onAddFiles={noop}
        onSend={noop}
        onInterrupt={noop}
        onEndSession={noop}
        onPickRunner={noop}
        onPickModel={noop}
        onPickEffort={noop}
        onPickMode={noop}
        onReadArtifact={readDocument(lang)}
      />
    </div>
  )
}

/** What the app's file read does for the gallery: the whole document, a moment later. */
const readers = new Map<Lang, () => Promise<{ text: string }>>()
function readDocument(lang: Lang) {
  let read = readers.get(lang)
  if (!read) readers.set(lang, (read = () => new Promise((r) => setTimeout(() => r({ text: fx.documentText(lang) }), 300))))
  return read
}

function Gallery() {
  const [lang, setLang] = useState<Lang>(initialLang)
  const [mode, setMode] = useState<'light' | 'dark'>(initialMode)
  const [opened, setOpened] = useState<string | null>(null)
  const solo = q.get('solo')
  if (solo)
    return (
      <Theme theme={neutralTheme} mode={mode}>
        <AgentUiI18nProvider lang={lang}>
          <AgentLinkPolicyProvider value={{}}>
            <Solo name={solo} lang={lang} />
          </AgentLinkPolicyProvider>
        </AgentUiI18nProvider>
      </Theme>
    )
  return (
    <Theme theme={neutralTheme} mode={mode}>
      <AgentUiI18nProvider lang={lang}>
        <AgentLinkPolicyProvider value={{ onOpenLink: (url) => setOpened(url) }}>
          <div className="g-page" data-mode={mode}>
            <header className="g-top">
              <div>
                <Heading level={1}>@ari/agent-ui</Heading>
                <Text type="supporting">{lang === 'ko' ? '컴포넌트 갤러리 — 고정 데이터, 주요 상태' : 'Component gallery — fixture data, main states'}</Text>
              </div>
              <HStack gap={3} vAlign="center" wrap="wrap">
                <nav className="g-nav">
                  {SECTIONS.map(([id, ko, en]) => (
                    <a key={id} href={`#${id}`}>
                      {lang === 'ko' ? ko : en}
                    </a>
                  ))}
                </nav>
                <SegmentedControl size="sm" label="Language" value={lang} onChange={(v) => (setQuery('lang', v), setLang(v as Lang))}>
                  <SegmentedControlItem value="ko" label="한국어" />
                  <SegmentedControlItem value="en" label="English" />
                </SegmentedControl>
                <SegmentedControl size="sm" label="Theme" value={mode} onChange={(v) => (setQuery('mode', v), setMode(v as 'light' | 'dark'))}>
                  <SegmentedControlItem value="light" label="Light" />
                  <SegmentedControlItem value="dark" label="Dark" />
                </SegmentedControl>
              </HStack>
            </header>
            {opened ? (
              <div className="g-opened" role="status">
                onOpenLink → <code>{opened}</code> <Button label="×" size="sm" variant="ghost" onClick={() => setOpened(null)} />
              </div>
            ) : null}
            <ChatSection lang={lang} key={`chat-${lang}`} />
            <SessionsSection lang={lang} />
            <PermissionSection lang={lang} key={`perm-${lang}`} />
            <MarkdownSection lang={lang} />
            <SettingsSection lang={lang} />
            <StatusSection lang={lang} />
            <WindowsSection lang={lang} />
          </div>
        </AgentLinkPolicyProvider>
      </AgentUiI18nProvider>
    </Theme>
  )
}

const SECTIONS: Array<[string, string, string]> = [
  ['chat', '대화 창', 'Chat window'],
  ['sessions', '세션 목록', 'Sessions'],
  ['permission', '권한 상자', 'Permission box'],
  ['markdown', 'Markdown 안전', 'Markdown safety'],
  ['settings', '계정 설정', 'Account settings'],
  ['status', '상태·알림', 'Status & toasts'],
  ['windows', '떠 있는 창', 'Floating windows'],
]

function Section({ id, title, hint, children }: { id: string; title: string; hint?: string; children: ReactNode }) {
  return (
    <section id={id} className="g-section">
      <Heading level={2}>{title}</Heading>
      {hint ? <Text type="supporting">{hint}</Text> : null}
      <div className="g-section-body">{children}</div>
    </section>
  )
}

function Frame({ label, children, height = 640, testId, action }: { label: string; children: ReactNode; height?: number; testId?: string; action?: ReactNode }) {
  return (
    <figure className="g-frame" data-testid={testId}>
      <figcaption>
        {label}
        {action}
      </figcaption>
      <div className="g-frame-box" style={{ height }}>
        {children}
      </div>
    </figure>
  )
}

const T = (lang: Lang, ko: string, en: string) => (lang === 'ko' ? ko : en)

// ── chat ────────────────────────────────────────────────────────────────────────────────────

/** A chat you can type into: the reply streams from a long fixture answer; "fail" in the text makes the send fail. */
function LiveChat({ lang, autoStream }: { lang: Lang; autoStream?: boolean }) {
  const [items, setItems] = useState<TimelineItem[]>(() => fx.conversation(lang))
  const [session, setSession] = useState<ChatSessionView>(() => fx.chatSession(lang))
  const timer = useRef<number | undefined>(undefined)
  const seq = useRef(0)
  const stream = useCallback(() => {
    if (timer.current) return
    const text = longAnswer(lang)
    const key = `live-a${++seq.current}`
    let pos = 0
    setSession((s) => ({ ...s, status: 'running', turnStartedAt: Date.now(), awaitingReply: false }))
    setItems((xs) => [...xs, { kind: 'assistant', key, text: '', streaming: true }])
    const step = () => {
      pos = Math.min(text.length, pos + 6 + Math.floor(Math.random() * 6))
      const done = pos >= text.length
      setItems((xs) => xs.map((x) => (x.key === key ? { ...x, text: text.slice(0, pos), streaming: !done } : x)))
      if (done) {
        timer.current = undefined
        setItems((xs) => [...xs, { kind: 'turnEnd', key: `${key}-end`, outcome: 'completed' }])
        setSession((s) => ({ ...s, status: 'idle', turnStartedAt: null }))
      } else timer.current = window.setTimeout(step, 33)
    }
    timer.current = window.setTimeout(step, 400)
  }, [lang])
  useEffect(() => {
    if (autoStream) stream()
    return () => clearTimeout(timer.current)
  }, [autoStream, stream])
  return (
    <AgentChatWindow
      session={session}
      items={items}
      runners={fx.runners}
      target={{ status: 'direct', metrics: { firstEventP95Ms: 420, pollsPerMinute: 0, pending: 0 } }}
      canAttach
      attachments={[]}
      onAddFiles={() => {}}
      onSend={async (text) => {
        await new Promise((r) => setTimeout(r, 250))
        if (/fail|실패/.test(text)) throw new Error(T(lang, '대상 컴퓨터에 닿지 못했습니다', 'could not reach the target computer'))
        setItems((xs) => [...xs, { kind: 'user', key: `live-u${++seq.current}`, text }])
        stream()
      }}
      onInterrupt={() => {
        clearTimeout(timer.current)
        timer.current = undefined
        setItems((xs) => [...xs.map((x) => (x.kind === 'assistant' && x.streaming ? { ...x, streaming: false } : x)), { kind: 'turnEnd', key: `int${++seq.current}`, outcome: 'interrupted' }])
        setSession((s) => ({ ...s, status: 'idle' }))
      }}
      onEndSession={() => setSession((s) => ({ ...s, status: 'exited', resumable: true }))}
      onResume={() => setSession((s) => ({ ...s, status: 'idle', resumable: false }))}
      onCompact={() => {}}
      onPickRunner={(id) => setSession((s) => ({ ...s, runnerId: id, protocol: fx.runners.find((r) => r.id === id)?.protocol ?? undefined }))}
      onPickModel={(model) => setSession((s) => ({ ...s, model }))}
      onPickEffort={(effort) => setSession((s) => ({ ...s, effort }))}
      onPickMode={(permissionMode) => setSession((s) => ({ ...s, permissionMode }))}
    />
  )
}

function ChatSection({ lang }: { lang: Lang }) {
  const [streamKey, setStreamKey] = useState(0)
  const noop = () => {}
  return (
    <Section
      id="chat"
      title={T(lang, '대화 창 — AgentChatWindow', 'Chat window — AgentChatWindow')}
      hint={T(lang, '첫 칸은 직접 입력할 수 있습니다. "실패"를 넣어 보내면 보내기가 실패하고 초안이 남습니다.', 'The first frame is live. Send a message containing "fail" to see a failed send keep the draft.')}
    >
      <div className="g-grid-2">
        <Frame label={T(lang, '입력 가능 · 대기', 'Live · idle')} testId="chat-live">
          <LiveChat lang={lang} />
        </Frame>
        <Frame
          label={T(lang, '스트리밍 중 (긴 답)', 'Streaming (long answer)')}
          testId="chat-streaming"
          action={<Button label={T(lang, '다시 스트리밍', 'Stream again')} size="sm" variant="ghost" onClick={() => setStreamKey((k) => k + 1)} />}
        >
          <LiveChat lang={lang} autoStream key={streamKey} />
        </Frame>
        <Frame label={T(lang, '권한 대기 · 첨부 올리는 중', 'Permission pending · uploads in progress')} testId="chat-permission">
          <AgentChatWindow
            session={fx.chatSession(lang, { status: 'running', turnStartedAt: fx.NOW - 74_000 })}
            items={[...fx.conversation(lang), ...fx.streamingTail(T(lang, '테스트를 고쳤습니다. 다시 돌리기 전에 승인이 필요합니다.', 'The test is fixed. Running it again needs approval.')).slice(0, 2)]}
            permissions={fx.permissions(lang)}
            runners={fx.runners}
            target={{ status: 'direct' }}
            canAttach
            attachments={fx.attachments()}
            onRemoveAttachment={noop}
            onSend={noop}
            onInterrupt={noop}
            onRespondPermission={() => new Promise((r) => setTimeout(r, 400))}
            onPickModel={noop}
            onPickEffort={noop}
            onPickMode={noop}
          />
        </Frame>
        <Frame label={T(lang, '오류 · 연결 끊김 · 권한 거부', 'Errors · offline · denied tools')} testId="chat-error">
          <AgentChatWindow
            session={fx.chatSession(lang, { permissionMode: '' })}
            items={[
              ...fx.conversation(lang).slice(0, 3),
              { kind: 'denied', key: 'd1', toolName: 'Bash', text: T(lang, '이 세션은 명령 실행이 허용되지 않았습니다', 'This session is not allowed to run commands') },
              { kind: 'error', key: 'err1', text: T(lang, '보내지 못했습니다: 대상 컴퓨터에 닿지 못했습니다 (DISCONNECTED)', 'Send failed: could not reach the target computer (DISCONNECTED)') },
              { kind: 'unverified', key: 'uv', resumable: true },
            ]}
            runners={fx.runners}
            target={{ status: 'disconnected' }}
            onReconnect={() => new Promise((r) => setTimeout(r, 800))}
            onSend={noop}
            onGrantMode={() => new Promise((r) => setTimeout(r, 400))}
            onResume={noop}
          />
        </Frame>
        <Frame label={T(lang, '만든 문서 — 카드를 누르면 옆에 열립니다 (좁으면 창 전체로)', 'A document it wrote — the card opens it at the side (over the window when narrow)')} testId="chat-document">
          <AgentChatWindow session={fx.chatSession(lang)} items={fx.documentConversation(lang)} runners={fx.runners} target={{ status: 'direct' }} onSend={noop} onReadArtifact={readDocument(lang)} />
        </Frame>
        <Frame label={T(lang, '하위 에이전트 — 끝난 것, 도는 것, 실패한 것 (눌러서 펼침)', 'Sub-agents — one done, one running, one failed (press to open)')} testId="chat-subagent">
          <AgentChatWindow session={fx.chatSession(lang, { status: 'running', turnStartedAt: fx.NOW - 74_000 })} items={fx.subagentConversation(lang)} runners={fx.runners} target={{ status: 'direct' }} onSend={noop} onInterrupt={noop} />
        </Frame>
        <Frame label={T(lang, '비어 있음 · 로그인 필요', 'Empty · sign-in required')} height={480} testId="chat-empty">
          <AgentChatWindow
            session={fx.chatSession(lang, { title: T(lang, '새 대화', 'New conversation'), contextTokens: undefined, protocol: 'acp', authMethods: [{ id: 'oauth', name: T(lang, '브라우저로 로그인', 'Sign in with browser') }] })}
            items={[]}
            runners={fx.runners}
            onSend={noop}
            onAuthenticate={() => new Promise((r) => setTimeout(r, 800))}
          />
        </Frame>
        <Frame label={T(lang, '끝난 세션 · 이전 기록 있음', 'Ended session · older history')} height={480} testId="chat-ended">
          <AgentChatWindow
            session={fx.chatSession(lang, { status: 'exited', resumable: true, olderHistory: true, contextTokens: 182_000 })}
            items={fx.conversation(lang).slice(5)}
            runners={fx.runners}
            onSend={noop}
            onResume={() => new Promise((r) => setTimeout(r, 600))}
            onLoadOlder={noop}
          />
        </Frame>
      </div>
    </Section>
  )
}

// ── sessions ────────────────────────────────────────────────────────────────────────────────

function SessionsSection({ lang }: { lang: Lang }) {
  const [selected, setSelected] = useState<string>('s2')
  const [list, setList] = useState(() => fx.sessions(lang))
  useEffect(() => setList(fx.sessions(lang)), [lang])
  return (
    <Section id="sessions" title={T(lang, '세션 목록 — SessionList', 'Sessions — SessionList')} hint={T(lang, '응답 필요 · 실행 중 · 대기 · 종료됨(접힘). 행을 누르면 선택됩니다.', 'Needs reply · running · idle · ended (collapsed). Click a row to select it.')}>
      <div className="g-grid-sessions">
        <Frame label={T(lang, '목록', 'Populated')} height={560} testId="sessions-full">
          <div className="g-pad">
            <SessionList
              sessions={list}
              selectedId={selected}
              onOpen={setSelected}
              onResume={setSelected}
              onStop={(id) => setList((xs) => xs.map((s) => (s.id === id ? { ...s, status: 'exited' } : s)))}
              onDelete={(id) => setList((xs) => xs.filter((s) => s.id !== id))}
              onClearEnded={(ids) => setList((xs) => xs.filter((s) => !ids.includes(s.id)))}
            />
          </div>
        </Frame>
        <div className="g-stack">
          <Frame label={T(lang, '비어 있음', 'Empty')} height={170} testId="sessions-empty">
            <div className="g-pad">
              <SessionList sessions={[]} onOpen={() => {}} />
            </div>
          </Frame>
          <Frame label={T(lang, '불러오는 중', 'Loading')} height={150}>
            <div className="g-pad">
              <SessionList sessions={[]} isLoading onOpen={() => {}} />
            </div>
          </Frame>
          <Frame label={T(lang, '오류', 'Error')} height={200}>
            <div className="g-pad">
              <SessionList sessions={fx.sessions(lang).slice(1, 2)} error={T(lang, '세션 목록을 불러오지 못했습니다: 연결 안 됨', 'Could not load sessions: not connected')} onRetry={() => {}} onOpen={() => {}} />
            </div>
          </Frame>
        </div>
      </div>
    </Section>
  )
}

// ── permission ──────────────────────────────────────────────────────────────────────────────

function PermissionSection({ lang }: { lang: Lang }) {
  const [log, setLog] = useState<string[]>([])
  const respond = async (id: string, optionId: string, answers?: Record<string, string>) => {
    await new Promise((r) => setTimeout(r, 300))
    setLog((l) => [...l.slice(-4), `${id} → ${optionId}${answers ? ` ${JSON.stringify(answers)}` : ''}`])
  }
  return (
    <Section id="permission" title={T(lang, '권한 상자 — PermissionBox', 'Permission box — PermissionBox')} hint={T(lang, '변경 비교는 Edit 호출의 old/new 로 만든 diff 입니다. 답은 아래 기록에 나옵니다.', 'The change view is a diff built from the Edit call’s old/new strings. Answers are logged below.')}>
      <div className="g-grid-2">
        <div className="g-stack">
          <Text weight="semibold">{T(lang, '승인 두 건 (탭)', 'Two approvals (tabs)')}</Text>
          <PermissionBox requests={fx.permissions(lang)} onRespond={respond} />
          <Text weight="semibold">{T(lang, '질문 두 개 (한꺼번에 보내기)', 'Two questions (sent together)')}</Text>
          <PermissionBox requests={fx.questions(lang)} onRespond={respond} />
        </div>
        <div className="g-stack">
          <Text weight="semibold">{T(lang, '만료 · 대상 컴퓨터에서만', 'Expired · target computer only')}</Text>
          <PermissionBox requests={fx.blockedPermissions(lang)} onRespond={respond} now={fx.NOW} />
          <Text weight="semibold">{T(lang, '보냄 · 전달 대기', 'Sent · queued')}</Text>
          <PermissionBox requests={[{ ...fx.permissions(lang)[1]!, sendState: 'pending' }]} onRespond={respond} />
          <Text weight="semibold">DiffView — unified diff</Text>
          <DiffView lines={parseUnifiedDiff(fx.unifiedDiff)} path="src/login/useSubmit.ts" />
          <Card variant="muted" padding={2}>
            <pre className="g-log" data-testid="perm-log">{log.length ? log.join('\n') : T(lang, '(아직 답 없음)', '(no answers yet)')}</pre>
          </Card>
        </div>
      </div>
    </Section>
  )
}

// ── markdown ────────────────────────────────────────────────────────────────────────────────

function MarkdownSection({ lang }: { lang: Lang }) {
  return (
    <Section id="markdown" title={T(lang, 'Markdown 안전 (S-07) — AgentMarkdown', 'Markdown safety (S-07) — AgentMarkdown')} hint={T(lang, 'http(s) 링크만 링크로, 누르면 위쪽에 onOpenLink 결과가 나옵니다. 원격 이미지는 눌러야 불러옵니다.', 'Only http(s) links are links; clicking one shows the onOpenLink result at the top. Remote images wait for a click.')}>
      <Card>
        <div data-testid="hostile-md">
          <AgentMarkdown>{fx.hostileMarkdown(lang)}</AgentMarkdown>
        </div>
      </Card>
    </Section>
  )
}

// ── settings ────────────────────────────────────────────────────────────────────────────────

function SettingsSection({ lang }: { lang: Lang }) {
  const [roles, setRoles] = useState<Parameters<typeof AccountSettings>[0]['roleDefaults']>({ chat: { accountId: 'r-claude', model: 'opus' }, work: { accountId: 'r-claude-work' } })
  const [session, setSession] = useState({ idleTimeoutMin: 30, connectMcp: true, mcpConfigured: true as boolean | null, defaultFolderLabel: 'agent-scratch' as string | undefined })
  const noop = () => {}
  return (
    <Section id="settings" title={T(lang, '계정 설정 — AccountSettings', 'Account settings — AccountSettings')}>
      <div className="g-grid-settings">
        <div data-testid="settings-full">
          <AccountSettings
            accounts={fx.accounts(lang)}
            roleDefaults={roles}
            roles={['chat', 'work', 'screen']}
            detected={fx.detected}
            probe={{ state: 'done' }}
            session={session}
            folders={fx.folders(lang)}
            onAddAccount={noop}
            onTestAccount={noop}
            onEditModels={noop}
            onEditEnv={noop}
            onSignIn={noop}
            onRemoveAccount={noop}
            onRoleDefaultChange={(role, v) => setRoles((r) => ({ ...r, [role]: v }))}
            onProbe={noop}
            onAdopt={noop}
            onSessionChange={(p) => setSession((s) => ({ ...s, ...p }))}
            onPickDefaultFolder={noop}
            onClearDefaultFolder={() => setSession((s) => ({ ...s, defaultFolderLabel: undefined }))}
            onAddFolder={noop}
            onRepickFolder={noop}
            onFolderChange={noop}
            onRemoveFolder={noop}
          />
        </div>
        <div data-testid="settings-empty">
          <AccountSettings
            accounts={[]}
            roleDefaults={{}}
            detected={[]}
            probe={{ state: 'probing' }}
            session={{ idleTimeoutMin: 0, connectMcp: false, mcpConfigured: null }}
            folders={[]}
            error={T(lang, '이 컴퓨터의 러너를 찾지 못했습니다: 앱이 응답하지 않습니다', 'Could not look for runners on this computer: the app did not answer')}
            onAddAccount={noop}
            onProbe={noop}
            onAddFolder={noop}
            onRoleDefaultChange={noop}
          />
        </div>
      </div>
    </Section>
  )
}

// ── status & toasts ─────────────────────────────────────────────────────────────────────────

function StatusSection({ lang }: { lang: Lang }) {
  const [toasts, setToasts] = useState<ToastView[]>([])
  return (
    <Section id="status" title={T(lang, '상태 칩 · 알림 — TargetStatusChip, Toasts', 'Status chip · toasts — TargetStatusChip, Toasts')}>
      <Card>
        <div className="g-chips" data-testid="chips">
          <TargetStatusChip status="direct" metrics={{ firstEventP95Ms: 380, pollsPerMinute: 0, pending: 0 }} />
          <TargetStatusChip status="remote" />
          <TargetStatusChip status="connecting" />
          <TargetStatusChip status="needsReauth" onReconnect={() => new Promise((r) => setTimeout(r, 800))} />
          <TargetStatusChip status="disconnected" onReconnect={() => new Promise((r) => setTimeout(r, 800))} />
        </div>
      </Card>
      <HStack gap={2}>
        <Button label={T(lang, '알림 세 개 띄우기', 'Show three toasts')} onClick={() => setToasts(fx.toasts(lang))} data-testid="show-toasts" />
        <Button label={T(lang, '모두 닫기', 'Clear')} variant="ghost" onClick={() => setToasts([])} />
      </HStack>
      <Toasts toasts={toasts} onOpen={() => {}} onDismiss={(id) => setToasts((t) => t.filter((x) => x.id !== id))} />
    </Section>
  )
}

// ── floating windows ────────────────────────────────────────────────────────────────────────

function WindowsSection({ lang }: { lang: Lang }) {
  const stack = useWindowStack({ w: 520, h: 600 })
  const n = useRef(0)
  return (
    <Section
      id="windows"
      title={T(lang, '떠 있는 창 — FloatingWindow', 'Floating windows — FloatingWindow')}
      hint={T(lang, '제목 막대로 끌고, 가장자리·모서리로 크기를 바꿉니다. 화면 밖으로 나가지 않습니다. 눌러서 앞으로, 두 번 눌러 크게.', 'Drag by the title bar; resize from any edge or corner; it stays on screen. Press to raise, double-click to maximize.')}
    >
      <HStack gap={2} wrap="wrap">
        <Button label={T(lang, '대화 창 열기', 'Open a chat window')} variant="primary" onClick={() => stack.open(`w${++n.current}`)} data-testid="open-window" />
        <Button label={T(lang, '격자 배치', 'Tile grid')} isDisabled={stack.windows.length < 2} onClick={() => stack.setTile('grid')} />
        <Button label={T(lang, '나란히 배치', 'Side by side')} isDisabled={stack.windows.length < 2} onClick={() => stack.setTile('columns')} />
        <Button label={T(lang, '배치 해제', 'Untile')} variant="ghost" isDisabled={!stack.tile} onClick={() => stack.setTile(null)} />
      </HStack>
      {stack.windows.map((w, i) => (
        <FloatingWindow
          key={w.id}
          title={`${T(lang, '대화', 'Conversation')} ${w.id.slice(1)} · ${fx.sessions(lang)[i % 4]!.title ?? ''}`}
          placed={w}
          viewport={stack.viewport}
          onRaise={() => stack.raise(w.id)}
          onRectChange={(r) => stack.setRect(w.id, r)}
          onToggleMaximize={() => stack.toggleMaximize(w.id)}
          onClose={() => stack.close(w.id)}
        >
          <AgentChatWindow session={fx.chatSession(lang)} items={fx.conversation(lang)} runners={fx.runners} showTitle={false} density="compact" onSend={() => {}} />
        </FloatingWindow>
      ))}
    </Section>
  )
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <Gallery />
  </StrictMode>,
)
