// /sessions — every conversation, grouped by what it needs; `?state=` narrows it to one tile's set.
import { useState } from 'react'
import { Banner } from '@astryxdesign/core/Banner'
import { SegmentedControl, SegmentedControlItem } from '@astryxdesign/core/SegmentedControl'
import { Heading } from '@astryxdesign/core/Heading'
import { VStack } from '@astryxdesign/core/VStack'
import { SessionList } from '@ari/agent-ui'
import { useAgent, useStore } from '../agent/AgentProvider'
import { OutsideNotice } from '../OutsideNotice'
import { navigate } from '../router'
import { matchesFilter, SESSION_FILTERS, type SessionFilter } from '../sessions/filters'
import { useText } from '../text'

export function Sessions({ filter }: { filter: SessionFilter | null }) {
  const t = useText()
  const agent = useAgent()
  const all = useStore(agent.sessions)
  const [failed, setFailed] = useState(false)
  const shown = filter ? all.filter((s) => matchesFilter(s, filter)) : [...all]
  return (
    <VStack gap={4}>
      <Heading level={1}>{t('sessions.title')}</Heading>
      {!agent.inApp ? (
        <OutsideNotice />
      ) : (
        <>
          {failed && <Banner status="error" title={t('action.failed')} collapsible={false} isDismissable onDismiss={() => setFailed(false)} />}
          <SegmentedControl label={t('sessions.filter')} value={filter ?? 'all'} onChange={(v) => navigate(v === 'all' ? '/sessions' : `/sessions?state=${v}`)}>
            <SegmentedControlItem value="all" label={t('sessions.all')} />
            {SESSION_FILTERS.map((f) => (
              <SegmentedControlItem key={f} value={f} label={t(`tiles.${f}`)} />
            ))}
          </SegmentedControl>
          <SessionList sessions={shown} onOpen={(id) => navigate(`/sessions/${encodeURIComponent(id)}`)} onStop={(id) => void agent.end(id).then(() => setFailed(false), () => setFailed(true))} />
        </>
      )}
    </VStack>
  )
}
