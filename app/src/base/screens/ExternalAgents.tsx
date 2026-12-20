// The settings window's card for agents already on this computer (Claude Code, Codex, Gemini CLI,
// Claude Desktop): whether they may use this app's tools, and putting the app into each of them or
// taking it out. Rust finds the agents and edits their settings; the page names an agent only.
import { useEffect, useState } from 'react'
import { Badge } from '@astryxdesign/core/Badge'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { Switch } from '@astryxdesign/core/Switch'
import { Text } from '@astryxdesign/core/Text'
import { vendorOf } from '@ari/agent-ui'
import { Bot, Plug } from 'lucide-react'
import type { AppApi, ExternalAgentView, ExternalAgentsView } from '../platform/api'
import { IconRow, IconTile, VendorTile } from '../art'
import { ErrorNotice, Loading, SectionTitle, useAction, useResource, useWords } from '../ui'

const SMALL = { fontSize: 'var(--font-size-sm)' } as const

export function ExternalAgents({ api, active = true }: { api: AppApi; active?: boolean }) {
  const w = useWords()
  const resource = useResource(api.externalAgentsStatus)
  const action = useAction()
  // An agent installed or set up while the window was elsewhere: read again on coming back.
  useEffect(() => {
    if (!active) return
    const refresh = () => void resource.refresh()
    window.addEventListener('focus', refresh)
    return () => window.removeEventListener('focus', refresh)
  }, [active, resource.refresh])
  // The button pressed, so only it spins: `<agent>:add` or `<agent>:remove`.
  const [pressed, setPressed] = useState<string | null>(null)
  const apply = (fn: () => Promise<ExternalAgentsView>, button: string | null = null) =>
    action.run(async () => {
      setPressed(button)
      try {
        resource.setValue(await fn())
      } finally {
        setPressed(null)
      }
    })
  const v = resource.value
  const product = __BRAND__.productName
  const installed = (v?.agents ?? []).filter((a) => a.status !== 'not_installed')
  const listed = (a: ExternalAgentView) => a.status === 'registered' || a.status === 'registered_elsewhere'
  // While off, only what is still added somewhere is listed — so it can be taken out.
  const rows = v?.enabled ? installed : installed.filter(listed)

  const statusBadge = (a: ExternalAgentView) =>
    a.status === 'registered' ? (
      <Badge variant="success" label={w('추가됨', 'Added')} />
    ) : a.status === 'registered_elsewhere' ? (
      <Badge variant="warning" label={w('수정 필요', 'Needs an update')} />
    ) : null
  const statusLine = (a: ExternalAgentView) =>
    a.status === 'registered'
      ? w(`${product}의 기능을 쓸 수 있습니다`, `Can use ${product}'s features`)
      : a.status === 'registered_elsewhere'
        ? w(
            `다른 위치에 있던 ${product}를 가리키고 있습니다. 앱을 옮겼거나 예전 복사본일 수 있습니다.`,
            `Points to ${product} in another place. The app may have moved, or it is an older copy.`,
          )
        : w('아직 추가하지 않았습니다', 'Not added yet')
  const row = (a: ExternalAgentView) => {
    const add = (label: string) => (
      <Button
        label={label}
        size="sm" style={SMALL}
        variant="primary"
        isLoading={pressed === `${a.agent}:add`}
        isDisabled={action.busy}
        onClick={() => void apply(() => api.externalAgentsRegister(a.agent), `${a.agent}:add`)}
      />
    )
    const remove = (
      <Button
        label={w('제거', 'Remove')}
        size="sm" style={SMALL}
        isLoading={pressed === `${a.agent}:remove`}
        isDisabled={action.busy}
        onClick={() => void apply(() => api.externalAgentsUnregister(a.agent), `${a.agent}:remove`)}
      />
    )
    return (
      <div className="aui-item" role="group" aria-label={a.name} key={a.agent}>
        <div className="aui-item-main">
          <IconRow art={<AgentMark agent={a.agent} />} align="start">
            <div className="aui-item-title">
              <Text weight="semibold">{a.name}</Text>
              {statusBadge(a)}
            </div>
            <Text type="supporting">{statusLine(a)}</Text>
          </IconRow>
        </div>
        <div className="aui-item-side">
          {v?.enabled && a.status === 'not_registered' && add(w('추가', 'Add'))}
          {v?.enabled && a.status === 'registered_elsewhere' && add(w('수정', 'Update'))}
          {listed(a) && remove}
        </div>
      </div>
    )
  }

  return (
    <Card>
      <div className="stack">
        <div className="lm-head">
          <SectionTitle icon={Plug} level={3}>{w('이 컴퓨터의 에이전트', 'Agents on this computer')}</SectionTitle>
          <Text type="supporting">
            {w(
              `이 컴퓨터에 이미 설치된 AI 에이전트(Claude Code 같은)가 ${product}의 기능을 쓰게 할 수 있습니다.`,
              `AI agents already installed on this computer, such as Claude Code, can use ${product}'s features.`,
            )}
          </Text>
        </div>
        <ErrorNotice error={action.error || resource.error} retry={() => void resource.refresh()} />
        {resource.loading && !v ? (
          <Loading />
        ) : v ? (
          <>
            <Switch
              label={w(`이 컴퓨터의 에이전트가 ${product}의 기능을 쓰게 하기`, `Let agents on this computer use ${product}'s features`)}
              description={w(
                '에이전트가 처음 쓸 때와, 무언가를 바꾸려 할 때마다 이 컴퓨터에서 먼저 묻습니다.',
                'You are asked on this computer when an agent first uses them, and every time it wants to change something.',
              )}
              value={v.enabled}
              isDisabled={action.busy}
              onChange={(on) => void apply(() => api.externalAgentsSetEnabled(on))}
            />
            {v.enabled && installed.length === 0 && (
              <Text type="supporting">
                {w('이 컴퓨터에서 찾은 에이전트가 없습니다.', 'No agents were found on this computer.')}
              </Text>
            )}
            {!v.enabled && rows.length > 0 && (
              <Text type="supporting">
                {w(
                  `꺼 두는 동안 아래 에이전트가 쓰려고 하면, 여기서 켜라는 안내를 받습니다.`,
                  `While this is off, the agents below are told to turn it on here if they try.`,
                )}
              </Text>
            )}
            {rows.length > 0 && <div className="aui-list">{rows.map(row)}</div>}
            {v.enabled && installed.length > 0 && (
              <Text type="supporting">
                {w(
                  '추가하면 그 에이전트의 다음 새 대화부터 쓸 수 있습니다. Claude Desktop 은 다시 열어야 합니다.',
                  'Once added, it works from the agent’s next new conversation. Claude Desktop needs to be reopened.',
                )}
              </Text>
            )}
          </>
        ) : null}
      </div>
    </Card>
  )
}

/** An agent's picture: its company's mark on a tile. */
function AgentMark({ agent }: { agent: ExternalAgentView['agent'] }) {
  const vendor = vendorOf(agent)
  return vendor ? <VendorTile vendor={vendor} /> : <IconTile icon={Bot} size="md" />
}
