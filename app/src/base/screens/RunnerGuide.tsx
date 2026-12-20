// What a runner is and where to set one up: the agent window's empty state while this computer has
// no runner the app can talk through. It belongs to the agent module's windows, never to the app's
// own screen. (The guide window, `Guide.tsx`, sets one up.)
import { useEffect, useState } from 'react'
import { useStoreSnapshot, type AgentSide, type RunnerStatus } from '@ari/agent-ui'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { Icon } from '@astryxdesign/core/Icon'
import { Text } from '@astryxdesign/core/Text'
import { Heading } from '@astryxdesign/core/Heading'
import { Check, KeyRound, MessageSquareOff, Plug, Settings } from 'lucide-react'
import type { AppApi } from '../platform/api'
import { IconTile } from '../art'
import { NoticePoints } from '../notice'
import { ErrorNotice, useAction, useWords } from '../ui'

// Probing finds the programs on this computer and the local model servers on their usual ports. An
// HTTP runner (no session protocol) added by address and key is not something it can find, so a
// probe that did not see one says nothing against it.
const usable = (r: RunnerStatus) => r.state === 'ready' || (r.state !== 'probing' && !r.protocol)

/**
 * True once the runners have been probed and none is usable. False while connecting or probing, so
 * the guide never flashes. While it is true, coming back to the window probes again: the runner may
 * have been set up in the settings window meanwhile.
 */
export function useNoRunner(agent: AgentSide): boolean {
  const target = useStoreSnapshot(agent.target)
  const runners = useStoreSnapshot(agent.runners)
  const [checked, setChecked] = useState(false)
  const direct = target.status === 'direct'
  useEffect(() => {
    if (!direct) return
    let live = true
    void agent
      .probeRunners()
      .catch(() => {})
      .finally(() => live && setChecked(true))
    return () => {
      live = false
    }
  }, [agent, direct])
  const none = checked && direct && !runners.some((r) => r.state === 'probing' || usable(r))
  useEffect(() => {
    if (!none) return
    const again = () => void agent.probeRunners().catch(() => {})
    window.addEventListener('focus', again)
    return () => window.removeEventListener('focus', again)
  }, [agent, none])
  return none
}

/** What a runner is and where to set one up. `keyed`: all probing found is a server that wants a key. */
function RunnerGuideText({ keyed }: { keyed: string | null }) {
  const w = useWords()
  return (
    <>
      <div className="art-hero">
        <IconTile icon={Plug} tone="blue" size="lg" />
        <Heading level={2} id="runner-guide-title">
          {w('대화하려면 에이전트를 연결하십시오', 'Set up a runner to start talking')}
        </Heading>
        <Text color="secondary">
          {w(
            '에이전트는 실제로 대화를 맡는 AI 프로그램이나 모델 서버입니다.',
            'A runner is the AI agent program or model server that does the talking.',
          )}
        </Text>
      </div>
      <NoticePoints
        points={[
          {
            icon: Check,
            mood: 'good',
            text: w(
              'Claude Code, Codex, Gemini CLI, API 키, 또는 Ollama·LM Studio 같은 로컬 모델 서버를 쓸 수 있습니다.',
              'Claude Code, Codex, Gemini CLI, an API key, or a local model server such as Ollama or LM Studio.',
            ),
          },
          {
            icon: MessageSquareOff,
            mood: 'bad',
            text: w(
              'Claude 데스크톱 앱이나 Windows 의 Copilot 같은 채팅 앱은 다른 앱이 대화를 맡길 수 없어 여기서 쓸 수 없습니다. Claude 계정이 있으면 Claude Code 를 설치해 쓰십시오.',
              'Chat apps such as the Claude desktop app or Copilot in Windows take no conversation from another app, so they cannot be used here. With a Claude account, install Claude Code.',
            ),
          },
          {
            icon: Settings,
            text: w(
              '설정에서 이 컴퓨터에 있는 에이전트를 찾거나 새로 추가하십시오.',
              'Settings finds the ones on this computer, or lets you add one.',
            ),
          },
          ...(keyed
            ? [
                {
                  icon: KeyRound,
                  text: w(
                    `이 컴퓨터에서 ${keyed} 를 찾았습니다 — 키가 필요합니다. 설정의 AI 에이전트 추가에서 "키와 함께 추가"를 누르십시오.`,
                    `Found ${keyed} on this computer — it needs a key. In Settings, under Add AI agent, press "Add with a key".`,
                  ),
                },
              ]
            : []),
        ]}
      />
    </>
  )
}

/** The OpenAI-compatible remark under the buttons. */
function RunnerGuideSmallPrint() {
  const w = useWords()
  return (
    <Text type="supporting">
      {w(
        'OpenAI 호환 서버는 그곳의 AI 에이전트 추가에서 주소와 API 키로 직접 추가합니다.',
        'An OpenAI-compatible server is added there by hand, under Add AI agent, by its address and API key.',
      )}
    </Text>
  )
}

/** The agent window's empty state while no runner is usable. */
export function RunnerGuide({ api }: { api: AppApi }) {
  const w = useWords()
  const action = useAction()
  // When all that probing found is a server answering only that it wants a key, the guide names it.
  const [keyed, setKeyed] = useState<string | null>(null)
  useEffect(() => {
    let live = true
    void api.agent
      .probeRunners()
      .then((found) => {
        const first = found[0]
        if (live && first && found.every((c) => c.kind === 'http' && c.needsKey)) setKeyed(first.displayName)
      })
      .catch(() => {})
    return () => {
      live = false
    }
  }, [api.agent])
  return (
    <Card>
      <section className="runner-guide stack" aria-labelledby="runner-guide-title">
        <RunnerGuideText keyed={keyed} />
        <ErrorNotice error={action.error} />
        <div className="actions art-hero-actions">
          <Button
            variant="primary"
            label={w('에이전트 연결하기', 'Set up a runner')}
            icon={<Icon icon={Plug} />}
            isLoading={action.busy}
            onClick={() => void action.run(() => api.openWindow('settings', { section: 'accounts' }))}
          />
        </div>
        <RunnerGuideSmallPrint />
      </section>
    </Card>
  )
}
