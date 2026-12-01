// The runner guide window (`shell::runner_guide`): opened in front of the app's main window at a
// launch with no usable runner, and by the agent window when a conversation is asked for with none.
// Its page holds three things — whether a runner is usable, closing itself, and opening the
// settings window — and no agent connection: it asks the app, not the agent.
import { useCallback, useEffect, useState } from 'react'
import { Button } from '@astryxdesign/core/Button'
import { Icon } from '@astryxdesign/core/Icon'
import { Text } from '@astryxdesign/core/Text'
import { Cpu, Plug } from 'lucide-react'
import type { AppApi, RunnerStatusView } from '../platform/api'
import { ErrorNotice, useAction, useWords } from '../ui'
import { gb } from './LocalModel'
import { RunnerGuideSmallPrint, RunnerGuideText } from './RunnerGuide'

export function Guide({ api }: { api: AppApi }) {
  const w = useWords()
  const action = useAction()
  const [keyed, setKeyed] = useState<string | null>(null)
  const [offer, setOffer] = useState<RunnerStatusView['builtInModel']>()
  // On opening, and on coming back to it (a runner may have been set up in settings meanwhile): once
  // one is usable there is nothing to guide, so the window goes.
  const check = useCallback(async () => {
    const status = await api.runnerStatus()
    if (status.usable) await api.closeRunnerGuide()
    else {
      setKeyed(status.needsKey)
      setOffer(status.builtInModel)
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
        <ErrorNotice error={action.error} />
        <div className="actions">
          <Button
            variant="primary"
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
