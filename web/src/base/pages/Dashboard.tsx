// The dashboard (F4): session tiles and runners, which need the agent, and below them the cards of
// the app's features (`cards`, from whoever composes the app), which show how a feature meets the
// agent in both directions.
import { useEffect, useState, type ReactNode } from 'react'
import { Banner } from '@astryxdesign/core/Banner'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { ClickableCard } from '@astryxdesign/core/ClickableCard'
import { Grid } from '@astryxdesign/core/Grid'
import { Heading } from '@astryxdesign/core/Heading'
import { HStack } from '@astryxdesign/core/HStack'
import { StatusDot } from '@astryxdesign/core/StatusDot'
import { Text } from '@astryxdesign/core/Text'
import { VStack } from '@astryxdesign/core/VStack'
import type { RunnerStatus } from '../agent/agent'
import { useAgent, useStore } from '../agent/AgentProvider'
import { OutsideNotice } from '../OutsideNotice'
import { matchesFilter, SESSION_FILTERS } from '../sessions/filters'
import { useText } from '../text'

export function Dashboard({ cards }: { cards?: ReactNode }) {
  const t = useText()
  const agent = useAgent()
  return (
    <VStack gap={6}>
      <Heading level={1}>{t('dashboard.title')}</Heading>
      {agent.inApp ? (
        <>
          <SessionTiles />
          <Runners />
        </>
      ) : (
        <OutsideNotice />
      )}
      {cards}
    </VStack>
  )
}

function SessionTiles() {
  const t = useText()
  const sessions = useStore(useAgent().sessions)
  return (
    <Grid columns={{ minWidth: 180 }} gap={4}>
      {SESSION_FILTERS.map((f) => {
        const count = sessions.filter((s) => matchesFilter(s, f)).length
        return (
          <ClickableCard key={f} label={`${t(`tiles.${f}`)} ${count}`} href={`/sessions?state=${f}`}>
            <VStack gap={1}>
              <Text type="supporting">{t(`tiles.${f}`)}</Text>
              <Text type="display-2" hasTabularNumbers>
                {count}
              </Text>
            </VStack>
          </ClickableCard>
        )
      })}
    </Grid>
  )
}

const DOT: Record<RunnerStatus['state'], 'success' | 'neutral' | 'warning' | 'error'> = { ready: 'success', probing: 'neutral', missing: 'warning', error: 'error' }

function Runners() {
  const t = useText()
  const agent = useAgent()
  const runners = useStore(agent.runners)
  const [failed, setFailed] = useState(false)
  const reporting = (action: () => Promise<unknown>) => () => action().then(() => setFailed(false), () => setFailed(true))
  useEffect(() => void reporting(() => agent.probeRunners())(), [agent])
  return (
    <Card>
      <VStack gap={3}>
        <HStack gap={2} vAlign="center" justify="between" wrap="wrap">
          <Heading level={2}>{t('runners.title')}</Heading>
          <HStack gap={2}>
            <Button label={t('runners.recheck')} size="sm" clickAction={reporting(() => agent.probeRunners())} />
            <Button label={t('runners.settings')} size="sm" clickAction={reporting(() => agent.openSettings())} />
          </HStack>
        </HStack>
        {failed && <Banner status="error" title={t('action.failed')} collapsible={false} isDismissable onDismiss={() => setFailed(false)} />}
        {runners.length === 0 && <Text type="supporting">{t('runners.none')}</Text>}
        {runners.map((r) => (
          <HStack key={r.id} gap={2} vAlign="center" data-testid={`runner-${r.id}`}>
            <StatusDot variant={DOT[r.state]} label={t(`runners.state.${r.state}`)} isPulsing={r.state === 'probing'} />
            <Text weight="medium">{r.name}</Text>
            <Text type="supporting">{[t(`runners.state.${r.state}`), r.version, r.detail].filter(Boolean).join(' · ')}</Text>
          </HStack>
        ))}
      </VStack>
    </Card>
  )
}
