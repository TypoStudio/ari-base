// The runner guide window (`shell::runner_guide`): opened in front of the app's main window at a
// launch with no usable runner, and by the agent window when a conversation is asked for with none.
// Its page holds three things — whether a runner is usable, closing itself, and opening the
// settings window — and no agent connection: it asks the app, not the agent.
import { useCallback, useEffect, useState } from 'react'
import { Button } from '@astryxdesign/core/Button'
import { Icon } from '@astryxdesign/core/Icon'
import { Plug } from 'lucide-react'
import type { AppApi } from '../platform/api'
import { ErrorNotice, useAction, useWords } from '../ui'
import { RunnerGuideSmallPrint, RunnerGuideText } from './RunnerGuide'

export function Guide({ api }: { api: AppApi }) {
  const w = useWords()
  const action = useAction()
  const [keyed, setKeyed] = useState<string | null>(null)
  // On opening, and on coming back to it (a runner may have been set up in settings meanwhile): once
  // one is usable there is nothing to guide, so the window goes.
  const check = useCallback(async () => {
    const status = await api.runnerStatus()
    if (status.usable) await api.closeRunnerGuide()
    else setKeyed(status.needsKey)
  }, [api])
  useEffect(() => {
    void check().catch(() => {})
    const again = () => void check().catch(() => {})
    window.addEventListener('focus', again)
    return () => window.removeEventListener('focus', again)
  }, [check])
  return (
    <main className="page guide-page">
      <section className="runner-guide stack" aria-labelledby="runner-guide-title">
        <RunnerGuideText keyed={keyed} />
        <ErrorNotice error={action.error} />
        <div className="actions">
          <Button
            variant="primary"
            label={w('에이전트 연결하기', 'Set up a runner')}
            icon={<Icon icon={Plug} />}
            isLoading={action.busy}
            onClick={() =>
              void action.run(async () => {
                await api.openWindow('settings', { section: 'accounts' })
                await api.closeRunnerGuide()
              })
            }
          />
          <Button label={w('나중에', 'Not now')} variant="ghost" onClick={() => void action.run(api.closeRunnerGuide)} />
        </div>
        <RunnerGuideSmallPrint />
      </section>
    </main>
  )
}
