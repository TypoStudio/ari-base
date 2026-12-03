// The runner guide window (`shell::runner_guide`): opened in front of the app's main window at a
// launch with no usable runner, and by the agent window when a conversation is asked for with none.
// Its page holds a few things — whether a runner is usable, closing itself, opening the settings
// window, and setting up Claude Code (its installer, a window for its sign-in) — and no agent
// connection: it asks the app, not the agent.
import { useCallback, useEffect, useState } from 'react'
import { Button } from '@astryxdesign/core/Button'
import { CodeBlock } from '@astryxdesign/core/CodeBlock'
import { Icon } from '@astryxdesign/core/Icon'
import { Text } from '@astryxdesign/core/Text'
import { Cpu, Download, LogIn, Plug, SquareTerminal } from 'lucide-react'
import type { AppApi, ClaudeCodeView, RunnerStatusView } from '../platform/api'
import { ErrorNotice, SectionTitle, useAction, useLang, useWords } from '../ui'
import { gb } from './LocalModel'
import { RunnerGuideSmallPrint, RunnerGuideText } from './RunnerGuide'

export function Guide({ api }: { api: AppApi }) {
  const w = useWords()
  const action = useAction()
  const [keyed, setKeyed] = useState<string | null>(null)
  const [offer, setOffer] = useState<RunnerStatusView['builtInModel']>()
  const [claudeCode, setClaudeCode] = useState<ClaudeCodeView | null>(null)
  // On opening, and on coming back to it (a runner may have been set up in settings meanwhile): once
  // one is usable there is nothing to guide, so the window goes.
  const check = useCallback(async () => {
    const status = await api.runnerStatus()
    if (status.usable) await api.closeRunnerGuide()
    else {
      setKeyed(status.needsKey)
      setOffer(status.builtInModel)
      setClaudeCode(status.claudeCode)
    }
  }, [api])
  useEffect(() => {
    void check().catch(() => {})
    const again = () => void check().catch(() => {})
    window.addEventListener('focus', again)
    return () => window.removeEventListener('focus', again)
  }, [check])
  const openSettings = () =>
    void action.run(async () => {
      await api.openWindow('settings', { section: 'accounts' })
      await api.closeRunnerGuide()
    })
  // While Claude Code is still to be installed, installing it is the next step; once it is here,
  // connecting it in settings is.
  const installFirst = !!claudeCode && !claudeCode.found
  return (
    <main className="page guide-page">
      <section className="runner-guide stack" aria-labelledby="runner-guide-title">
        <RunnerGuideText keyed={keyed} />
        {offer && (
          <Text>
            {w(
              '이 컴퓨터에서 직접 돌아가는 내장 모델을 받아 바로 쓸 수도 있습니다.',
              'You can also get a built-in model that runs on this computer.',
            )}
          </Text>
        )}
        {claudeCode && <ClaudeCodeSetup api={api} view={claudeCode} onChange={setClaudeCode} />}
        <ErrorNotice error={action.error} />
        <div className="actions">
          <Button
            variant={installFirst ? 'secondary' : 'primary'}
            label={w('에이전트 연결하기', 'Set up a runner')}
            icon={<Icon icon={Plug} />}
            isLoading={action.busy}
            onClick={openSettings}
          />
          {offer && (
            <Button
              label={`${w('내장 모델 받기', 'Get the built-in model')} · ${gb(offer.bytes)}`}
              icon={<Icon icon={Cpu} />}
              isLoading={action.busy}
              onClick={openSettings}
            />
          )}
          <Button label={w('나중에', 'Not now')} variant="ghost" onClick={() => void action.run(api.closeRunnerGuide)} />
        </div>
        <RunnerGuideSmallPrint />
      </section>
    </main>
  )
}

/** What a failed install or sign-in says, by the code Rust answered with ([Korean, English]). */
const SETUP_ERRORS: Record<string, [string, string]> = {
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

function setupErrorText(error: unknown, ko: boolean): string {
  const code = error instanceof Error ? error.message : String(error)
  const text = SETUP_ERRORS[code] ?? SETUP_ERRORS.failed!
  return ko ? text[0] : text[1]
}

/**
 * Claude Code, installed with one press and signed in to in a terminal window of its own. Shown in
 * the guide whether or not it is found: not found, it offers the install; found, the sign-in.
 */
function ClaudeCodeSetup({ api, view, onChange }: { api: AppApi; view: ClaudeCodeView; onChange: (v: ClaudeCodeView) => void }) {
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
      setError(setupErrorText(e, ko))
    } finally {
      setBusy(null)
    }
  }
  const install = () =>
    void run('install', async () => {
      const after = await api.installClaudeCode()
      setUnseen(!after.found)
      onChange(after)
    })
  const signIn = () =>
    void run('signIn', async () => {
      await api.signInClaudeCode()
      setSignInOpened(true)
    })
  return (
    <section className="claude-code-setup stack" aria-labelledby="claude-code-setup-title">
      <SectionTitle icon={SquareTerminal} level={3} id="claude-code-setup-title">
        {view.found ? w('Claude Code 에 로그인하기', 'Sign in to Claude Code') : w('Claude Code 설치하기', 'Install Claude Code')}
      </SectionTitle>
      {!view.found ? (
        <>
          <Text>
            {w(
              'Anthropic 의 공식 설치 프로그램으로 이 컴퓨터에 설치합니다. 관리자 권한은 필요 없고 1–2분 걸립니다. 쓰려면 Claude Pro·Max 같은 유료 구독이나 Claude Console 계정이 있어야 합니다.',
              'Installs it with Anthropic’s official installer. No administrator rights are needed, and it takes a minute or two. Using it takes a paid Claude plan such as Pro or Max, or a Claude Console account.',
            )}
          </Text>
          {view.installable && (
            <div className="actions">
              <Button
                variant="primary"
                label={busy === 'install' ? w('설치하는 중…', 'Installing…') : w('Claude Code 설치', 'Install Claude Code')}
                icon={<Icon icon={Download} />}
                isLoading={busy === 'install'}
                isDisabled={!!busy}
                onClick={install}
              />
            </div>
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
        <>
          <Text>
            {signInOpened
              ? w(
                  '열린 창에서 브라우저로 로그인을 마친 뒤, 아래 "에이전트 연결하기"를 눌러 Claude Code 를 연결하십시오.',
                  'Finish signing in through the browser in the window that opened, then press "Set up a runner" below to connect Claude Code.',
                )
              : w(
                  '이 컴퓨터에 Claude Code 가 있습니다. 처음 쓴다면 로그인부터 하십시오. 이미 로그인했다면 "에이전트 연결하기"를 누르십시오.',
                  'Claude Code is on this computer. If it is new, sign in first. If you already have, press "Set up a runner".',
                )}
          </Text>
          {view.installable && (
            <div className="actions">
              <Button
                label={w('로그인 창 열기', 'Open sign-in window')}
                icon={<Icon icon={LogIn} />}
                isLoading={busy === 'signIn'}
                isDisabled={!!busy}
                onClick={signIn}
              />
            </div>
          )}
        </>
      )}
      {error && (
        <div role="alert">
          <Text>{error}</Text>
        </div>
      )}
      {!view.found && (
        <>
          <Text type="supporting">
            {view.command.startsWith('irm ')
              ? w('직접 설치하려면 PowerShell 에서 이 명령을 실행하십시오.', 'To install it yourself, run this in PowerShell.')
              : w('직접 설치하려면 터미널에서 이 명령을 실행하십시오.', 'To install it yourself, run this in a terminal.')}
          </Text>
          <CodeBlock code={view.command} language={view.command.startsWith('irm ') ? 'powershell' : 'bash'} hasCopyButton />
        </>
      )}
    </section>
  )
}
