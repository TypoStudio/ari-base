// Items 1-3: AppShell chat built from the Chat family, a streaming simulation with a live frame
// readout, and Korean IME diagnostics on ChatComposer.
import { memo, useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import {
  ChatComposer,
  ChatLayout,
  ChatMessage,
  ChatMessageBubble,
  ChatMessageList,
  ChatToolCalls,
  type ChatToolCallItem,
} from '@astryxdesign/core/Chat'
import { Markdown, type MarkdownComponents } from '@astryxdesign/core/Markdown'
import { CodeBlock } from '@astryxdesign/core/CodeBlock'
import { Button } from '@astryxdesign/core/Button'
import { buildLongAnswer, type AnswerContent } from './longAnswer'
import { useFrameMeter } from './frameMeter'
import { clearIme, getIme, instrument, recordSubmit, subscribeIme } from './imeLog'
import { ErrorPanel } from './ErrorPanel'
import { useOwnFollow } from './ownFollow'

type Msg = { id: number; role: 'user' | 'assistant'; text: string; streaming?: boolean; tools?: ChatToolCallItem[] }

// Experiment switches, also settable from the URL (?follow=own&content=prose&render=text&code=pre)
// so automation and a human run the same cases.
//  follow  astryx   = ChatLayout scrolls itself, Astryx's useChatStreamScroll follows (as shipped)
//          own      = ChatLayout scrollRef → our scroller; our follow logic runs beside Astryx's
//          own-only = Astryx's hook is pointed at an inert element; only our follow logic runs
//  content full | prose (no code blocks, no tables)
//  render  markdown | text (plain pre-wrap text, no Markdown)
//  code    default (Markdown's CodeBlock, collapsible at 10 lines) | nocollapse (CodeBlock, not collapsible) | pre (plain <pre>)
const SWITCHES = {
  follow: ['astryx', 'own', 'own-only'],
  content: ['full', 'prose'],
  render: ['markdown', 'text'],
  code: ['default', 'nocollapse', 'pre'],
} as const
type Switches = { [K in keyof typeof SWITCHES]: (typeof SWITCHES)[K][number] }

function readSwitches(): Switches {
  const q = new URLSearchParams(location.search)
  const pick = <K extends keyof typeof SWITCHES>(k: K) =>
    ((SWITCHES[k] as readonly string[]).includes(q.get(k) ?? '') ? q.get(k) : SWITCHES[k][0]) as Switches[K]
  return { follow: pick('follow'), content: pick('content'), render: pick('render'), code: pick('code') }
}

const NoCollapseCode = ({ code, language }: { code: string; language?: string }) => <CodeBlock code={code} language={language} isWrapped />
const PreCode = ({ code }: { code: string }) => <pre style={{ whiteSpace: 'pre-wrap', margin: '8px 0' }}>{code}</pre>
const CODE_COMPONENTS: Record<Switches['code'], Partial<MarkdownComponents> | undefined> = {
  default: undefined,
  nocollapse: { code: NoCollapseCode },
  pre: { code: PreCode },
}
type RenderOpts = { render: Switches['render']; components: Partial<MarkdownComponents> | undefined }

const firstTools: ChatToolCallItem[] = [
  { name: 'read_file', target: 'src/agent/sessionStore.ts', status: 'complete', duration: '42ms' },
  { name: 'grep', target: '"turn.delta"', status: 'complete', duration: '120ms', stats: '7 matches' },
  {
    name: 'edit_file',
    target: 'src/agent/applyDelta.ts',
    status: 'complete',
    duration: '0.9s',
    additions: 12,
    deletions: 3,
    resultDetail: (
      <CodeBlock
        language="ts"
        isDiff
        code={`-  if (ev.seq < msg.seq) return state\n+  if (ev.seq <= msg.seq) return state // duplicate chunk\n+  // 한글 주석도 diff 안에서 보이는지`}
      />
    ),
  },
  { name: 'run', target: 'yarn test', status: 'error', errorMessage: '1 test failed: 한글 조합 입력' },
]

const seed: Msg[] = [
  { id: 1, role: 'user', text: '세션 저장소에서 중복 청크를 어떻게 걸러 내나요?' },
  {
    id: 2,
    role: 'assistant',
    tools: firstTools,
    text:
      '`seq` 가 마지막 메시지의 값보다 **작거나 같으면** 버립니다.\n\n' +
      '- 같은 청크가 두 번 와도 본문이 두 번 붙지 않습니다.\n- 순서가 뒤바뀐 청크도 무시합니다.\n\n' +
      '```ts\nif (ev.seq <= msg.seq) return state\n```\n\n' +
      '| 경우 | 결과 |\n|---|---|\n| 중복 | 무시 |\n| 순서 뒤바뀜 | 무시 |\n',
  },
]

const AssistantMessage = memo(function AssistantMessage({ m, opts }: { m: Msg; opts: RenderOpts }) {
  return (
    <ChatMessage sender="assistant" name="아리">
      {m.tools && (
        <ChatMessageBubble variant="ghost" width="100%">
          <ChatToolCalls calls={m.tools} defaultIsExpanded />
        </ChatMessageBubble>
      )}
      <ChatMessageBubble variant="ghost" width="100%">
        {opts.render === 'text' ? (
          <div style={{ whiteSpace: 'pre-wrap' }}>{m.text}</div>
        ) : (
          <Markdown isStreaming={m.streaming} components={opts.components}>
            {m.text}
          </Markdown>
        )}
      </ChatMessageBubble>
    </ChatMessage>
  )
})

const UserMessage = memo(function UserMessage({ m }: { m: Msg }) {
  return (
    <ChatMessage sender="user">
      <ChatMessageBubble>{m.text}</ChatMessageBubble>
    </ChatMessage>
  )
})

// Characters per second for a realistic local model: ~60 tokens/s × ~3 chars/token (mixed ko/en).
const SPEEDS = { '1× (~180 ch/s)': 1, '4×': 4, '16×': 16 } as const

export function ChatBench() {
  const [messages, setMessages] = useState<Msg[]>(seed)
  const [streaming, setStreaming] = useState(false)
  const [speed, setSpeed] = useState<number>(1)
  const [controlled, setControlled] = useState(false)
  const [draft, setDraft] = useState('')
  const [sw, setSw] = useState<Switches>(readSwitches)
  const LONG = useMemo(() => buildLongAnswer(24000, sw.content as AnswerContent), [sw.content])
  const opts = useMemo<RenderOpts>(() => ({ render: sw.render, components: CODE_COMPONENTS[sw.code] }), [sw.render, sw.code])
  const setSwitch = <K extends keyof Switches>(k: K, v: Switches[K]) => {
    const next = { ...sw, [k]: v }
    const q = new URLSearchParams(location.search)
    q.set(k, v)
    history.replaceState(null, '', `${location.pathname}?${q}${location.hash}`)
    setSw(next)
  }
  const [progress, setProgress] = useState({ sent: 0, total: LONG.length, chunks: 0 })
  const timer = useRef<number | undefined>(undefined)
  const nextId = useRef(3)
  const chatRef = useRef<HTMLDivElement>(null)
  const scrollerRef = useRef<HTMLDivElement>(null) // our scroller in the own / own-only modes
  const inertRef = useRef<HTMLDivElement>(null) // what Astryx's hook watches in own-only mode
  const own = sw.follow !== 'astryx'
  const ownFollow = useOwnFollow(scrollerRef, own)
  const frames = useFrameMeter(streaming)
  const follow = useFollowMeter(chatRef, streaming, progress.sent)

  const stop = useCallback(() => {
    clearTimeout(timer.current)
    timer.current = undefined
    setStreaming(false)
    setMessages((ms) => ms.map((m) => (m.streaming ? { ...m, streaming: false } : m)))
  }, [])

  const startStream = useCallback(
    (prompt = '긴 답변을 스트리밍해 주세요.') => {
      if (timer.current) return
      const id = nextId.current++
      const uid = nextId.current++
      setMessages((ms) => [
        ...ms,
        { id: uid, role: 'user', text: prompt },
        { id, role: 'assistant', text: '', streaming: true, tools: [{ name: 'think', status: 'running', target: '긴 답변' }] },
      ])
      setStreaming(true)
      let pos = 0
      let chunks = 0
      const tickMs = 33 // ~30 updates/s, the rate a relay typically batches deltas at
      const step = () => {
        const n = Math.max(1, Math.round((180 * speed * tickMs) / 1000) + Math.floor(Math.random() * 3) - 1)
        pos = Math.min(LONG.length, pos + n)
        chunks++
        const text = LONG.slice(0, pos)
        const done = pos >= LONG.length
        setMessages((ms) =>
          ms.map((m) =>
            m.id === id
              ? { ...m, text, streaming: !done, tools: [{ name: 'think', status: done ? 'complete' : 'running', target: '긴 답변' }] }
              : m,
          ),
        )
        setProgress({ sent: pos, total: LONG.length, chunks })
        if (done) {
          timer.current = undefined
          setStreaming(false)
        } else timer.current = window.setTimeout(step, tickMs)
      }
      timer.current = window.setTimeout(step, tickMs)
    },
    [speed, LONG],
  )

  useEffect(() => () => clearTimeout(timer.current), [])

  // IME instrumentation around the composer's contentEditable.
  useEffect(() => {
    const root = chatRef.current
    if (!root) return
    return instrument(root, 'astryx', (el) => el instanceof HTMLElement && el.isContentEditable)
  }, [])

  const readEditor = () => chatRef.current?.querySelector<HTMLElement>('[contenteditable="true"]')?.textContent ?? ''

  const onSubmit = (value: string) => {
    recordSubmit('astryx', value, readEditor)
    if (value.trim() === '/stream') return startStream()
    setMessages((ms) => [...ms, { id: nextId.current++, role: 'user', text: value }])
    if (controlled) setDraft('')
  }

  return (
    <div className="bench-main">
      <div className="bench-chat" ref={chatRef}>
        <div className="bench-toolbar">
          <Button
            label={streaming ? '스트리밍 중…' : '긴 응답 스트리밍 시작'}
            variant="primary"
            size="sm"
            isDisabled={streaming}
            onClick={() => startStream()}
            data-testid="stream-start"
          />
          <Button label="중지" size="sm" isDisabled={!streaming} onClick={stop} data-testid="stream-stop" />
          <label>
            속도{' '}
            <select value={speed} onChange={(e) => setSpeed(Number(e.target.value))} data-testid="stream-speed">
              {Object.entries(SPEEDS).map(([k, v]) => (
                <option key={k} value={v}>
                  {k}
                </option>
              ))}
            </select>
          </label>
          <label>
            <input type="checkbox" checked={controlled} onChange={(e) => setControlled(e.target.checked)} /> controlled
            composer (value/onChange)
          </label>
          <Button label="대화 비우기" size="sm" variant="ghost" onClick={() => (stop(), setMessages(seed))} />
          {(Object.keys(SWITCHES) as (keyof Switches)[]).map((k) => (
            <label key={k}>
              {k}{' '}
              <select value={sw[k]} disabled={streaming} onChange={(e) => setSwitch(k, e.target.value as Switches[typeof k])} data-testid={`sw-${k}`}>
                {SWITCHES[k].map((v) => (
                  <option key={v} value={v}>
                    {v}
                  </option>
                ))}
              </select>
            </label>
          ))}
          <span className="bench-mono">
            {progress.sent.toLocaleString()} / {progress.total.toLocaleString()} chars · {progress.chunks} chunks
          </span>
        </div>
        {own ? <div ref={inertRef} hidden /> : null}
        <ChatFrame own={own} scrollerRef={scrollerRef} onJump={ownFollow.jumpToBottom}>
        <ChatLayout
          key={sw.follow}
          data-testid={own ? undefined : 'bench-scroller'}
          scrollRef={sw.follow === 'own' ? scrollerRef : sw.follow === 'own-only' ? inertRef : undefined}
          scrollButton={sw.follow === 'own-only' ? null : undefined}
          composer={
            <ChatComposer
              placeholder="한글로 입력하고 Enter — 조합 중 Enter 가 먼저 보내지면 오른쪽 로그에 WARN"
              onSubmit={onSubmit}
              onStop={stop}
              isStopShown={streaming}
              {...(controlled ? { value: draft, onChange: setDraft } : {})}
            />
          }
        >
          <ChatMessageList>
            {messages.map((m) => (m.role === 'user' ? <UserMessage key={m.id} m={m} /> : <AssistantMessage key={m.id} m={m} opts={opts} />))}
          </ChatMessageList>
        </ChatLayout>
        </ChatFrame>
      </div>
      <aside className="bench-side">
        <FramePanel stats={frames} />
        <FollowPanel f={follow} />
        <ImePanel />
        <BaselineTextarea />
        <ErrorPanel />
      </aside>
    </div>
  )
}

// In scrollRef mode ChatLayout's dock is position: fixed with inset 0. The frame's `contain: paint`
// makes it the dock's containing block, so the dock stays at the bottom of the chat column while
// the inner div scrolls.
function ChatFrame({ own, scrollerRef, onJump, children }: { own: boolean; scrollerRef: React.RefObject<HTMLDivElement | null>; onJump: () => void; children: React.ReactNode }) {
  if (!own) return <>{children}</>
  return (
    <div className="bench-frame">
      <div className="bench-scroller" ref={scrollerRef} data-testid="bench-scroller">
        {children}
      </div>
      <button className="bench-jump" onClick={onJump} data-testid="own-jump">맨 아래로 (own follow)</button>
    </div>
  )
}

function FramePanel({ stats: s }: { stats: ReturnType<typeof useFrameMeter> }) {
  const bad = s.dropped / Math.max(1, s.frames) > 0.05 || s.p95Ms > s.refreshMs * 1.5
  return (
    <div className="bench-box bench-mono" data-testid="frame-panel">
      <h3>프레임 (streaming {s.running ? 'ON' : 'off'})</h3>
      <div>refresh ≈ {s.refreshMs.toFixed(1)} ms · elapsed {s.elapsedS.toFixed(1)} s</div>
      <div>
        frames {s.frames} · avg {s.avgMs.toFixed(1)} · p95 <b>{s.p95Ms.toFixed(1)}</b> · max {s.maxMs.toFixed(0)} ms
      </div>
      <div className={s.frames ? (bad ? 'bench-warn' : 'bench-ok') : ''}>
        dropped (&gt;1.5× refresh) {s.dropped} ({((100 * s.dropped) / Math.max(1, s.frames)).toFixed(1)}%) · &gt;50 ms {s.janky}
      </div>
      <div>long tasks: {s.longTasks === null ? 'n/a in this engine' : `${s.longTasks} (${s.longTaskMs.toFixed(0)} ms)`}</div>
    </div>
  )
}

// Does ChatLayout keep the view pinned to the bottom while the answer grows? "Lost" = more than
// 200 px from the bottom for over a second with no wheel/touch/key input from the user.
type Follow = { distance: number; max: number; lostAtChars: number | null; userScrolled: boolean }

function useFollowMeter(ref: React.RefObject<HTMLDivElement | null>, active: boolean, sent: number): Follow {
  const [f, setF] = useState<Follow>({ distance: 0, max: 0, lostAtChars: null, userScrolled: false })
  const sentRef = useRef(sent)
  sentRef.current = sent
  useEffect(() => {
    if (!active) return
    const root = ref.current
    const el = root?.querySelector<HTMLElement>('[data-testid="bench-scroller"]')
    if (!root || !el) return
    let user = false
    let farSince = 0
    let max = 0
    let lost: number | null = null
    const mark = () => (user = true)
    const evs = ['wheel', 'touchmove', 'keydown', 'pointerdown'] as const
    evs.forEach((e) => el.addEventListener(e, mark, { passive: true }))
    const iv = setInterval(() => {
      const d = Math.round(el.scrollHeight - el.scrollTop - el.clientHeight)
      max = Math.max(max, d)
      const now = performance.now()
      if (d > 200) farSince ||= now
      else farSince = 0
      if (lost === null && !user && farSince && now - farSince > 1000) lost = sentRef.current
      setF({ distance: d, max, lostAtChars: lost, userScrolled: user })
    }, 250)
    return () => {
      clearInterval(iv)
      evs.forEach((e) => el.removeEventListener(e, mark))
    }
  }, [active, ref])
  return f
}

function FollowPanel({ f }: { f: Follow }) {
  return (
    <div className="bench-box bench-mono" data-testid="follow-panel">
      <h3>자동 따라가기 (바닥과의 거리)</h3>
      <div>now {f.distance}px · max {f.max}px · user scrolled {String(f.userScrolled)}</div>
      <div className={f.lostAtChars === null ? 'bench-ok' : 'bench-warn'}>
        {f.lostAtChars === null ? 'following' : `LOST without user input at ~${f.lostAtChars.toLocaleString()} chars`}
      </div>
    </div>
  )
}

function ImePanel() {
  const log = useSyncExternalStore(subscribeIme, getIme)
  const box = useRef<HTMLDivElement>(null)
  useEffect(() => {
    box.current?.scrollTo(0, box.current.scrollHeight)
  }, [log])
  const warns = log.filter((e) => e.level === 'warn').length
  return (
    <div className="bench-box" data-testid="ime-panel">
      <h3>
        한글 IME 로그 · <span className={warns ? 'bench-warn' : 'bench-ok'}>WARN {warns}</span>{' '}
        <button onClick={clearIme}>clear</button>
      </h3>
      <div>
        시험: 「안녕하세요」를 치고 마지막 글자 조합 중에 Enter. 보낸 문자열·입력창 잔여물을 확인. Shift+Enter 줄바꿈도.
      </div>
      <div className="bench-mono bench-log" ref={box}>
        {log.map((e, i) => (
          <div key={i} className={e.level === 'warn' ? 'bench-warn' : e.level === 'ok' ? 'bench-ok' : ''}>
            {String(e.t).padStart(6)} [{e.src}] {e.text}
          </div>
        ))}
      </div>
    </div>
  )
}

// Baseline: a plain textarea with the same Enter guard, so a WebKit-level problem can be told
// apart from an Astryx one.
function BaselineTextarea() {
  const ref = useRef<HTMLTextAreaElement>(null)
  useEffect(() => {
    const el = ref.current
    if (!el) return
    return instrument(el.parentElement!, 'textarea', (t) => t === el)
  }, [])
  return (
    <div className="bench-box">
      <h3>기준선: 일반 textarea (같은 Enter 규칙)</h3>
      <div>
        <textarea
          ref={ref}
          rows={2}
          style={{ width: '100%', boxSizing: 'border-box' }}
          placeholder="같은 시험을 여기서도"
          onKeyDown={(e) => {
            if (e.key !== 'Enter' || e.shiftKey) return
            if (e.nativeEvent.isComposing || e.keyCode === 229) return
            e.preventDefault()
            const v = e.currentTarget.value.trim()
            if (!v) return
            e.currentTarget.value = ''
            recordSubmit('textarea', v, () => ref.current?.value ?? '')
          }}
        />
      </div>
    </div>
  )
}
