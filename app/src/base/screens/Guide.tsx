// The guide window (`shell::runner_guide`, `agent_setup`): opened in front of the app's main window
// at a launch with no usable agent, by the agent window when a conversation is asked for with none,
// and from Settings ("Set up an AI agent…"). It offers the app's built-in model (downloaded here and
// run only on this computer — `localmodel`), what is already on this computer with one press, and
// Claude Code for signing in (its installer, a window for its sign-in — `shell::claude_code_setup`).
// It asks the app, not the agent: its page holds no agent connection.
import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react'
import { vendorOf } from '@ari/agent-ui'
import { Badge } from '@astryxdesign/core/Badge'
import { Banner } from '@astryxdesign/core/Banner'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { CodeBlock } from '@astryxdesign/core/CodeBlock'
import { Heading } from '@astryxdesign/core/Heading'
import { Icon, type IconType } from '@astryxdesign/core/Icon'
import { ProgressBar } from '@astryxdesign/core/ProgressBar'
import { Text } from '@astryxdesign/core/Text'
import {
  Bot,
  CreditCard,
  Download,
  ExternalLink,
  Gauge,
  HardDrive,
  KeyRound,
  Lock,
  LogIn,
  MemoryStick,
  Pause,
  Play,
  Radar,
  RefreshCw,
  Server,
  Sparkles,
  SquareTerminal,
  UserRoundX,
} from 'lucide-react'
import type { AppApi, ClaudeCodeView, LocalModelStatus, SetupOffer, SetupStatusView } from '../platform/api'
import { IconRow, IconTile, VendorTile, type ArtTone } from '../art'
import { NoticePoints } from '../notice'
import { addErrorTexts, ErrorNotice, Loading, useAction, useLang, useResource, useWords } from '../ui'
import { gb, mb, mbps, useRate } from './LocalModel'

addErrorTexts({
  NOT_FOUND: ['이 컴퓨터에서 더는 찾을 수 없습니다. "다시 확인"을 누르십시오.', 'It is no longer on this computer. Press “Check again”.'],
  NEEDS_KEY: ['이것은 키가 있어야 쓸 수 있습니다. 설정에서 키와 함께 추가하십시오.', 'This one needs a key. Add it with its key in Settings.'],
})

/** How often the built-in model's status is asked for while a download or a start is under way. */
const POLL_MS = 1000

/** Memory as the operating system says it: whole binary gigabytes. */
const memory = (bytes: number) => `${Math.round(bytes / 2 ** 30)} GB`

type Downloading = Extract<LocalModelStatus['phase'], { state: 'downloading' }>

/**
 * Minutes left, from the rate this part of the download (the engine, or the model) has actually come
 * in at — only after five seconds of it. `null` until then.
 */
export function minutesLeft(
  first: { what: Downloading['what']; at: number; done: number },
  now: { what: Downloading['what']; at: number; done: number; total: number },
): number | null {
  const seconds = (now.at - first.at) / 1000
  const rate = (now.done - first.done) / seconds
  if (first.what !== now.what || seconds < 5 || !(rate > 0) || !now.total) return null
  return Math.ceil((now.total - now.done) / rate / 60)
}

export function Guide({ api }: { api: AppApi }) {
  const w = useWords()
  const action = useAction()
  // The built-in model card's own presses: one press at a time in the whole window.
  const local = useAction()
  const busy = action.busy || local.busy
  const [status, setStatus] = useState<SetupStatusView | null>(null)
  const [loadError, setLoadError] = useState<unknown>(null)
  const [checking, setChecking] = useState(false)
  // Unusable at the last look: something set up meanwhile (in Settings) is what closes the window.
  // Opened on purpose while an agent works (from Settings), it stays.
  const wasUsable = useRef<boolean | null>(null)
  const check = useCallback(async () => {
    setChecking(true)
    try {
      const next = await api.setupStatus()
      if (wasUsable.current === false && next.usable) {
        await api.closeRunnerGuide()
        return
      }
      wasUsable.current = next.usable
      setStatus(next)
      setLoadError(null)
    } catch (e) {
      setLoadError(e)
    } finally {
      setChecking(false)
    }
  }, [api])
  useEffect(() => {
    void check()
    const again = () => void check()
    window.addEventListener('focus', again)
    return () => window.removeEventListener('focus', again)
  }, [check])

  if (!status) {
    return (
      <main className="page guide-page">
        {loadError ? <ErrorNotice error={loadError} retry={() => void check()} /> : <Loading />}
      </main>
    )
  }
  const useThis = (offer: SetupOffer) =>
    void action.run(async () => {
      await api.useFound(offer.key)
      await api.closeRunnerGuide()
    })
  const toSettings = () =>
    void action.run(async () => {
      await api.openWindow('settings', { section: 'accounts' })
      await api.closeRunnerGuide()
    })
  return (
    <main className="page guide-page">
      <section className="runner-guide stack" aria-labelledby="setup-title">
        <div className="art-hero">
          <IconTile icon={Bot} tone="blue" size="lg" />
          <Heading level={2} id="setup-title">
            {w('AI 에이전트 준비하기', 'Set up an AI agent')}
          </Heading>
          <Text color="secondary">
            {w(
              'AI 에이전트는 이 앱에서 부탁한 일을 알아듣고 대신 해 주는 AI 입니다. 한 번만 준비하면 됩니다.',
              'An AI agent is the AI that understands what you ask for in this app and does it for you. You only need to set it up once.',
            )}
          </Text>
        </div>
        <ErrorNotice error={action.error} />

        <BuiltInModelCard api={api} action={local} otherBusy={action.busy} />

        {status.offers.length > 0 && (
          <Card>
            <div className="stack">
              <CardHead icon={Radar} tone="blue" title={w('이 컴퓨터에 이미 있는 AI', 'Already on this computer')} />
              <ul className="setup-offers" aria-label={w('이 컴퓨터에서 찾은 것', 'Found on this computer')}>
                {status.offers.map((offer) => (
                  <li key={offer.key} className="setup-offer">
                    <IconRow
                      art={<OfferArt offer={offer} />}
                      end={
                        offer.needsKey ? (
                          <Button label={w('설정에서 키 입력', 'Add its key in Settings')} isDisabled={busy} onClick={toSettings} />
                        ) : (
                          <Button
                            variant="primary"
                            label={w('사용하기', 'Use this')}
                            tooltip={offer.name}
                            isDisabled={busy}
                            onClick={() => useThis(offer)}
                          />
                        )
                      }
                    >
                      <Text>
                        <strong>{offer.name}</strong>{' '}
                        {offer.usedBefore && <Badge variant="neutral" label={w('전에 쓰던 것', 'Used before')} />}
                      </Text>
                      <Text type="supporting">
                        {offer.kind === 'cli'
                          ? w('AI 에이전트 프로그램', 'AI agent program') + (offer.version ? ` · ${offer.version}` : '')
                          : offer.needsKey
                            ? w('키가 있어야 쓸 수 있습니다', 'Needs a key to use')
                            : w(`이 컴퓨터의 AI 서버 · 모델 ${offer.models}개`, `AI server on this computer · ${offer.models} model${offer.models === 1 ? '' : 's'}`) +
                              (offer.modelNames.length > 0
                                ? `: ${offer.modelNames.join(', ')}${offer.modelNames.length < offer.models ? ', …' : ''}`
                                : '')}
                      </Text>
                    </IconRow>
                  </li>
                ))}
              </ul>
            </div>
          </Card>
        )}

        <Card>
          <div className="stack">
            <CardHead
              art={<VendorTile vendor="claude" />}
              title={w('로그인해서 쓰기', 'Sign in and use')}
              line={w('Claude 구독으로 쓰기', 'Use your Claude subscription')}
            />
            {status.claudeCodeFound ? (
              <>
                <Text>
                  {w(
                    '이 컴퓨터에 Claude Code 가 있습니다. 처음 쓴다면 로그인부터 하고, 위 목록에서 Claude Code 옆의 "사용하기"를 누르십시오.',
                    'Claude Code is on this computer. If it is new, sign in first, then press “Use this” next to it above.',
                  )}
                </Text>
                <ClaudeCodeSetup api={api} view={status.claudeCode} onChange={() => void check()} />
              </>
            ) : (
              <>
                <NoticePoints
                  label={w('필요한 것', 'What it needs')}
                  points={[
                    { icon: CreditCard, text: w('Claude 의 유료 요금제(Pro 또는 Max)가 필요합니다.', 'Needs a paid Claude plan (Pro or Max).') },
                    {
                      icon: Download,
                      text: w(
                        'Claude 를 만든 회사(Anthropic)에서 Claude Code 를 설치합니다.',
                        'Install Claude Code from Anthropic, the company that makes Claude.',
                      ),
                    },
                    {
                      icon: RefreshCw,
                      text: w(
                        '설치하고 로그인한 뒤 "다시 확인"을 누르면 위 목록에 나타납니다.',
                        'Once it’s installed and you’ve signed in, press “Check again” and it shows up above.',
                      ),
                    },
                  ]}
                />
                <ClaudeCodeSetup api={api} view={status.claudeCode} onChange={() => void check()} />
                <div className="actions">
                  <Button
                    label={w('설치 안내 열기', 'Open the install page')}
                    icon={<Icon icon={ExternalLink} />}
                    isDisabled={busy}
                    onClick={() => void action.run(() => api.openInstallPage('claude-code'))}
                  />
                  <Button
                    label={w('다시 확인', 'Check again')}
                    icon={<Icon icon={RefreshCw} />}
                    isLoading={checking}
                    isDisabled={busy}
                    onClick={() => void check()}
                  />
                </div>
              </>
            )}
          </div>
        </Card>

        <div className="actions">
          <Button label={w('나중에', 'Not now')} variant="ghost" onClick={() => void action.run(api.closeRunnerGuide)} />
        </div>
      </section>
    </main>
  )
}

/** A card's heading: its picture on a tile, the title, and a short line under it. */
function CardHead({ icon, tone, art, title, line }: { icon?: IconType; tone?: ArtTone; art?: ReactNode; title: string; line?: string }) {
  return (
    <IconRow icon={icon} tone={tone} size="md" art={art}>
      <Heading level={3}>{title}</Heading>
      {line && <Text type="supporting">{line}</Text>}
    </IconRow>
  )
}

/** What a found agent looks like: its company's mark, else a program or a server. */
function OfferArt({ offer }: { offer: SetupOffer }) {
  const vendor = offer.kind === 'cli' ? vendorOf(offer.key.slice('cli:'.length)) : undefined
  if (vendor) return <VendorTile vendor={vendor} />
  return <IconTile icon={offer.needsKey ? KeyRound : offer.kind === 'cli' ? SquareTerminal : Server} size="md" />
}

/**
 * The app's built-in model (`localmodel`): what this computer can run, the download one press agrees
 * to, its progress and pause, and the model once it is here. A model this window downloaded, continued
 * or chose becomes the default for conversations as soon as it is ready, and the window goes.
 */
function BuiltInModelCard({ api, action, otherBusy }: { api: AppApi; action: ReturnType<typeof useAction>; otherBusy: boolean }) {
  const w = useWords()
  const ko = useLang() === 'ko'
  const [poll, setPoll] = useState(0)
  const resource = useResource(api.localModelStatus, poll)
  const v = resource.value
  const phase = v?.phase.state
  // No events: ask again once a second, only while a download or a start is under way.
  useEffect(() => setPoll(phase === 'downloading' || phase === 'starting' ? POLL_MS : 0), [phase])
  // Set when this window started a download, a continue or a use: the model it ends with is used.
  const started = useRef(false)
  // The model this window's download is of, for the progress bar's words.
  const startedLabel = useRef<string | null>(null)
  const done = (next: LocalModelStatus) =>
    started.current &&
    !!next.selected &&
    !next.selected.missing &&
    !['downloading', 'starting', 'failed'].includes(next.phase.state)
  const finish = async (next: LocalModelStatus) => {
    if (!done(next)) return
    started.current = false
    await api.useBuiltInModel()
    await api.closeRunnerGuide()
  }
  const apply = (call: () => Promise<LocalModelStatus>, start = false) =>
    void action.run(async () => {
      if (start) started.current = true
      const next = await call()
      resource.setValue(next)
      await finish(next)
    })
  // A status the poll brought: the download or start this window began may have ended. (A status a
  // press brought is looked at by that press, which still holds the action.)
  useEffect(() => {
    if (v && done(v)) void action.run(() => finish(v))
  }, [v]) // eslint-disable-line react-hooks/exhaustive-deps
  // Minutes left: measured from the first status of the part (engine, model) being downloaded.
  const first = useRef<{ what: Downloading['what']; at: number; done: number } | null>(null)
  const [minutes, setMinutes] = useState<number | null>(null)
  const downloading = v?.phase.state === 'downloading' ? v.phase : null
  const rate = useRate(downloading?.received ?? null, !!downloading && !downloading.checking)
  useEffect(() => {
    if (v?.phase.state !== 'downloading' || v.phase.checking) {
      first.current = null
      setMinutes(null)
      return
    }
    const p = v.phase
    const at = Date.now()
    if (!first.current || first.current.what !== p.what || p.received < first.current.done) first.current = { what: p.what, at, done: p.received }
    setMinutes(minutesLeft(first.current, { what: p.what, at, done: p.received, total: p.total }))
  }, [v])

  const disabled = action.busy || otherBusy
  const download = (id: string, label: string) => {
    startedLabel.current = label
    apply(() => api.localModelDownload(id), true)
  }
  const useBuiltIn = () =>
    void action.run(async () => {
      await api.useBuiltInModel()
      await api.closeRunnerGuide()
    })
  const caveatText = w(
    '이 컴퓨터에서 도는 작은 모델이라, 클라우드에서 도는 AI 보다 느리고 할 수 있는 일도 적습니다.',
    'A small model running on this computer is slower and less capable than an AI running in the cloud.',
  )
  const caveat = (
    <ul className="hint-list">
      <Hint icon={Gauge}>{caveatText}</Hint>
    </ul>
  )
  const otherWays = <Text>{w('아래의 다른 방법을 쓰십시오.', 'Use one of the other ways below.')}</Text>

  const body = () => {
    if (resource.loading) return <Loading />
    if (!v) return <ErrorNotice error={resource.error} retry={() => void resource.refresh()} />
    if (!v.supported || v.phase.state === 'unsupported') {
      const generic = w('내장 모델은 Apple Silicon Mac 과 Windows x64 PC 에서 돌아갑니다.', 'The built-in model runs on Apple Silicon Macs and on Windows x64 PCs.')
      return (
        <>
          <Banner status="warning" title={w('이 컴퓨터에서는 쓸 수 없습니다', 'Not available on this computer')} description={ko ? (v.reason ?? generic) : generic} />
          {otherWays}
        </>
      )
    }
    const sel = v.selected && !v.selected.missing ? v.selected : null
    if (v.phase.state === 'downloading') {
      const p = v.phase
      return (
        <div className="stack">
          <ProgressBar
            label={
              p.checking
                ? w('다운로드한 부분을 확인하는 중', 'Checking what was already downloaded')
                : p.what === 'engine'
                  ? w('AI 엔진 다운로드 중', 'Downloading the AI engine')
                  : startedLabel.current
                    ? w(`AI 모델 다운로드 중: ${startedLabel.current}`, `Downloading the model: ${startedLabel.current}`)
                    : w('AI 모델 다운로드 중', 'Downloading the model')
            }
            value={p.received}
            max={Math.max(p.total, 1)}
            isIndeterminate={!p.total}
          />
          <Text role="status" aria-live="polite">
            {`${mb(p.received)} / ${p.total > 0 ? mb(p.total) : '…'}` +
              (rate != null ? ` · ${mbps(rate)}` : '') +
              (minutes !== null
                ? minutes <= 1
                  ? w(' · 1분쯤 남았습니다', ' · about a minute left')
                  : w(` · 약 ${minutes}분 남았습니다`, ` · about ${minutes} minutes left`)
                : '')}
          </Text>
          <div className="actions">
            <Button label={w('일시정지', 'Pause')} icon={<Icon icon={Pause} />} isDisabled={disabled} onClick={() => apply(api.localModelCancel)} />
          </div>
        </div>
      )
    }
    if (sel && (v.phase.state === 'ready' || v.phase.state === 'running' || v.phase.state === 'starting')) {
      return (
        <>
          <ModelLine label={`${sel.label} · ${gb(sel.bytes)}`}>
            <Badge
              variant={v.phase.state === 'running' ? 'success' : 'neutral'}
              label={v.phase.state === 'running' ? w('실행 중', 'Running') : v.phase.state === 'starting' ? w('시작 중', 'Starting') : w('준비됨', 'Ready')}
            />
          </ModelLine>
          <Text>{w('이 컴퓨터에 다운로드한 내장 모델로 바로 대화할 수 있습니다.', 'The built-in model is on this computer, ready to talk.')}</Text>
          {caveat}
          <div className="actions">
            <Button variant="primary" label={w('사용하기', 'Use this')} tooltip={sel.label} isDisabled={disabled} onClick={useBuiltIn} />
          </div>
        </>
      )
    }
    const failed = v.phase.state === 'failed' && (
      <div role="alert">
        <Banner status="error" title={w('내장 모델이 멈췄습니다', 'The built-in model stopped')} description={v.phase.message} />
      </div>
    )
    if (v.paused) {
      const paused = v.paused
      return (
        <>
          {failed}
          <Text role="status">
            {w(
              `${paused.label} 다운로드를 ${gb(paused.received)} / ${gb(paused.total)} 에서 일시정지했습니다. 이어서 다운로드하면 멈춘 곳부터 이어집니다.`,
              `The download of ${paused.label} stopped at ${gb(paused.received)} of ${gb(paused.total)}. Continuing picks up where it stopped.`,
            )}
          </Text>
          <div className="actions">
            <Button variant="primary" label={w('이어서 다운로드', 'Continue')} icon={<Icon icon={Play} />} isDisabled={disabled} onClick={() => download(paused.id, paused.label)} />
          </div>
        </>
      )
    }
    if (sel) {
      // Selected, but it failed to start: try it again.
      return (
        <>
          {failed}
          <ModelLine label={`${sel.label} · ${gb(sel.bytes)}`} />
          <div className="actions">
            <Button variant="primary" label={w('다시 시도', 'Try again')} isDisabled={disabled} onClick={() => apply(() => api.localModelUse(sel.id), true)} />
          </div>
        </>
      )
    }
    const missing = v.selected?.missing && (
      <Text>
        {w(
          `전에 선택한 모델(${v.selected.label})의 파일이 없어졌거나 바뀌었습니다.`,
          `The model chosen before (${v.selected.label}) is gone: its file was removed or has changed.`,
        )}
      </Text>
    )
    // Another model added earlier whose file is there: made the default and used, with no download.
    const other = v.added.find((a) => !a.missing && a.id !== v.selected?.id) ?? null
    if (other) {
      return (
        <>
          {failed}
          {missing}
          <ModelLine label={`${other.label} · ${gb(other.bytes)}`} />
          <Text>{w('이 컴퓨터에 다운로드한 모델이 있습니다. 다시 다운로드하지 않고 바로 씁니다.', 'A model downloaded earlier is on this computer. It is used as it is, with no new download.')}</Text>
          {caveat}
          <div className="actions">
            <Button variant="primary" label={w('다운로드한 모델 사용', 'Use the downloaded model')} isDisabled={disabled} onClick={() => apply(() => api.localModelUse(other.id), true)} />
          </div>
        </>
      )
    }
    const m = v.models.find((m) => m.recommended && m.fits)
    if (!m) {
      const smallest = v.models.length > 0 ? Math.min(...v.models.map((m) => m.minRamBytes)) : null
      return (
        <>
          {failed}
          {missing}
          <Text>
            {smallest !== null
              ? w(
                  `이 컴퓨터의 램(RAM)은 ${memory(v.ramBytes)} 라서 내장 모델을 돌리기에 부족합니다. 가장 작은 모델도 램이 ${memory(smallest)} 필요합니다.`,
                  `This computer’s memory (${memory(v.ramBytes)}) is too little to run the built-in model. The smallest one needs ${memory(smallest)}.`,
                )
              : w(
                  `이 컴퓨터의 램(RAM)은 ${memory(v.ramBytes)} 라서 내장 모델을 돌리기에 부족합니다.`,
                  `This computer’s memory (${memory(v.ramBytes)}) is too little to run the built-in model.`,
                )}
          </Text>
          {otherWays}
        </>
      )
    }
    return (
      <>
        {failed}
        {missing}
        <ModelLine label={`${m.label} · ${gb(m.bytes)}`} />
        <ul className="hint-list">
          <Hint icon={MemoryStick}>
            {w(
              `이 컴퓨터의 램(RAM)이 ${memory(v.ramBytes)} 라서, 이 컴퓨터에서 무리 없이 돌아가는 이 모델을 선택했습니다.`,
              `This computer has ${memory(v.ramBytes)} of memory, so it picked this model, which runs comfortably on it.`,
            )}
            {v.freeDiskBytes != null && ` ${w('남은 디스크', 'Free disk')}: ${gb(v.freeDiskBytes)}.`}
          </Hint>
          <Hint icon={Pause}>
            {w(
              '다운로드 도중에 일시정지했다가 나중에 이어서 다운로드할 수 있고, 앱을 껐다 켜도 이어집니다.',
              'You can pause the download and continue it later, even after quitting the app.',
            )}
          </Hint>
          <Hint icon={Gauge}>{caveatText}</Hint>
        </ul>
        <div className="actions">
          <Button
            variant="primary"
            label={`${w('내장 모델 다운로드', 'Get the built-in model')} · ${gb(m.bytes)}`}
            icon={<Icon icon={Download} />}
            isDisabled={disabled}
            onClick={() => download(m.id, m.label)}
          />
        </div>
      </>
    )
  }
  return (
    <Card>
      <div className="stack">
        <CardHead icon={HardDrive} tone="teal" title={w('내 컴퓨터에서만 돌리기', 'Run only on my computer')} />
        <NoticePoints
          label={w('내장 모델', 'The built-in model')}
          points={[
            { icon: Download, text: w('이 앱이 내장 AI 모델을 이 컴퓨터에 다운로드합니다.', 'The app downloads its built-in AI model to this computer.') },
            { icon: UserRoundX, text: w('계정은 필요 없습니다.', 'No account is needed.'), mood: 'good' },
            { icon: Lock, text: w('대화는 이 컴퓨터 안에서만 처리됩니다.', 'Your conversations are processed only on this computer.'), mood: 'good' },
          ]}
        />
        <ErrorNotice error={action.error} />
        {body()}
      </div>
    </Card>
  )
}

/** A model's name and size, after its picture; `children` beside it (a badge). */
function ModelLine({ label, children }: { label: string; children?: ReactNode }) {
  return (
    <IconRow icon={Sparkles} tone="teal" size="sm">
      <Text>
        <strong>{label}</strong> {children}
      </Text>
    </IconRow>
  )
}

/** A small line of advice with its icon (in a `ul.hint-list`). */
function Hint({ icon, children }: { icon: IconType; children: ReactNode }) {
  return (
    <li className="hint">
      <Icon icon={icon} size="sm" color="secondary" />
      <Text type="supporting">{children}</Text>
    </li>
  )
}

/** What a failed Claude Code install or sign-in says, by the code Rust answered with
 *  (`claude_code_setup::codes`, [Korean, English]). */
const CLAUDE_CODE_ERRORS: Record<string, [string, string]> = {
  busy: ['설치가 이미 진행 중입니다. 끝날 때까지 기다리십시오.', 'An install is already running. Wait for it to finish.'],
  unsupported: [
    '이 컴퓨터에서는 바로 설치할 수 없습니다. 아래 명령을 직접 실행하십시오.',
    'It cannot be installed from here on this computer. Run the command below yourself.',
  ],
  failed: [
    '설치하지 못했습니다. 인터넷 연결을 확인하고 다시 누르거나, 아래 명령을 직접 실행하십시오. 자세한 내용은 활동 로그에 있습니다.',
    'It could not be installed. Check the internet connection and press again, or run the command below yourself. The activity log has the details.',
  ],
  timed_out: [
    '설치가 10분 안에 끝나지 않아 멈췄습니다. 인터넷 연결을 확인하고 다시 누르십시오.',
    'The install did not finish within 10 minutes and was stopped. Check the internet connection and press again.',
  ],
  not_found: [
    '이 컴퓨터에서 Claude Code 를 찾지 못했습니다. 먼저 설치하십시오.',
    'Claude Code was not found on this computer. Install it first.',
  ],
}

function claudeCodeErrorText(error: unknown, ko: boolean): string {
  const code = error instanceof Error ? error.message : String(error)
  const text = CLAUDE_CODE_ERRORS[code] ?? CLAUDE_CODE_ERRORS.failed!
  return ko ? text[0] : text[1]
}

/**
 * Claude Code, installed with one press and signed in to in a terminal window of its own (macOS and
 * Windows, where `view.installable`). Not found, it offers the install and the documented command
 * to run by hand; found, the sign-in. `onChange` asks the window to look again.
 */
function ClaudeCodeSetup({ api, view, onChange }: { api: AppApi; view: ClaudeCodeView; onChange: () => void }) {
  const w = useWords()
  const ko = useLang() === 'ko'
  const [busy, setBusy] = useState<'install' | 'signIn' | null>(null)
  const [error, setError] = useState<string | null>(null)
  // Set when the installer finished but detection still does not see Claude Code.
  const [unseen, setUnseen] = useState(false)
  const [signInOpened, setSignInOpened] = useState(false)
  const run = async (which: 'install' | 'signIn', step: () => Promise<void>) => {
    if (busy) return
    setBusy(which)
    setError(null)
    try {
      await step()
    } catch (e) {
      setError(claudeCodeErrorText(e, ko))
    } finally {
      setBusy(null)
    }
  }
  const install = () =>
    void run('install', async () => {
      const after = await api.installClaudeCode()
      setUnseen(!after.found)
      onChange()
    })
  const signIn = () =>
    void run('signIn', async () => {
      await api.signInClaudeCode()
      setSignInOpened(true)
    })
  const powershell = view.command.startsWith('irm ')
  return (
    <div className="claude-code-setup stack">
      {!view.found ? (
        <>
          {view.installable && (
            <>
              <Text type="supporting">
                {w(
                  'Anthropic 의 공식 설치 프로그램으로 이 컴퓨터에 설치합니다. 관리자 권한은 필요 없고 1–2분 걸립니다.',
                  'Installs it with Anthropic’s official installer. No administrator rights are needed, and it takes a minute or two.',
                )}
              </Text>
              <div className="actions">
                <Button
                  label={busy === 'install' ? w('설치하는 중…', 'Installing…') : w('Claude Code 설치', 'Install Claude Code')}
                  icon={<Icon icon={Download} />}
                  isLoading={busy === 'install'}
                  isDisabled={!!busy}
                  onClick={install}
                />
              </div>
            </>
          )}
          {unseen && (
            <Text>
              {w(
                '설치는 끝났지만 아직 Claude Code 를 찾지 못했습니다. 앱을 다시 시작해 보십시오.',
                'The installer finished, but Claude Code is not found yet. Try restarting the app.',
              )}
            </Text>
          )}
        </>
      ) : (
        view.installable && (
          <>
            {signInOpened && (
              <Text>
                {w(
                  '열린 창에서 브라우저로 로그인을 마친 뒤, 위 목록에서 Claude Code 옆의 "사용하기"를 누르십시오.',
                  'Finish signing in through the browser in the window that opened, then press “Use this” next to Claude Code above.',
                )}
              </Text>
            )}
            <div className="actions">
              <Button
                label={w('로그인 창 열기', 'Open sign-in window')}
                icon={<Icon icon={LogIn} />}
                isLoading={busy === 'signIn'}
                isDisabled={!!busy}
                onClick={signIn}
              />
            </div>
          </>
        )
      )}
      {error && (
        <div role="alert">
          <Text>{error}</Text>
        </div>
      )}
      {!view.found && (
        <>
          <Text type="supporting">
            {powershell
              ? w('직접 설치하려면 PowerShell 에서 이 명령을 실행하십시오.', 'To install it yourself, run this in PowerShell.')
              : w('직접 설치하려면 터미널에서 이 명령을 실행하십시오.', 'To install it yourself, run this in a terminal.')}
          </Text>
          <CodeBlock code={view.command} language={powershell ? 'powershell' : 'bash'} hasCopyButton />
        </>
      )}
    </div>
  )
}
