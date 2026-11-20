// Where the conversation runs and whether it is reachable (AgentTargetStatusChip.vue).
import { useState } from 'react'
import { Badge } from '@astryxdesign/core/Badge'
import { Button } from '@astryxdesign/core/Button'
import { HStack } from '@astryxdesign/core/HStack'
import { Icon } from '@astryxdesign/core/Icon'
import { StatusDot } from '@astryxdesign/core/StatusDot'
import { Tooltip } from '@astryxdesign/core/Tooltip'
import { useT } from '../i18n/I18n'
import { RefreshIcon } from '../icons'
import type { TargetMetricsView, TargetStatus } from '../types'

// Tinted badges with a solid dot, so the dot stays visible against the badge.
const VARIANT: Record<TargetStatus, { badge: 'green' | 'blue' | 'orange' | 'red'; dot: 'success' | 'accent' | 'warning' | 'error' }> = {
  direct: { badge: 'green', dot: 'success' },
  remote: { badge: 'blue', dot: 'accent' },
  connecting: { badge: 'blue', dot: 'accent' },
  needsReauth: { badge: 'orange', dot: 'warning' },
  disconnected: { badge: 'red', dot: 'error' },
}

export const isOffline = (s: TargetStatus | undefined) => s === 'disconnected' || s === 'needsReauth'

export interface TargetStatusChipProps {
  status: TargetStatus
  metrics?: TargetMetricsView | null
  /** Shows a Reconnect button while offline. Resolve when the attempt is over. */
  onReconnect?: () => Promise<void> | void
}

export function TargetStatusChip({ status, metrics, onReconnect }: TargetStatusChipProps) {
  const t = useT()
  const [retrying, setRetrying] = useState(false)
  const v = VARIANT[status]
  const label = t(`target.${status}`)
  const tip = metrics
    ? `${t('target.label')} · ${t('target.metrics', { first: metrics.firstEventP95Ms ?? '—', polls: metrics.pollsPerMinute, pending: metrics.pending })}`
    : t('target.label')
  return (
    <HStack gap={2} vAlign="center" data-testid="target-chip" data-status={status}>
      <Tooltip content={tip}>
        <span className="aui-chip-anchor" tabIndex={0}>
          <Badge variant={v.badge} label={label} icon={<StatusDot variant={v.dot} label={label} isPulsing={status === 'connecting'} />} />
        </span>
      </Tooltip>
      {onReconnect && isOffline(status) ? (
        <Button
          label={t('target.reconnect')}
          icon={<Icon icon={RefreshIcon} size="sm" />}
          size="sm"
          variant="secondary"
          isLoading={retrying}
          onClick={async (e) => {
            e.stopPropagation()
            setRetrying(true)
            try {
              await onReconnect()
            } finally {
              setRetrying(false)
            }
          }}
        />
      ) : null}
    </HStack>
  )
}
