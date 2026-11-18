// A tool-approval request (or the agent's questions), answered in place.
// Behaviour of AgentPermissionBox.vue: one tab per approval and per question; a new request never
// steals the active tab; expired and target-only requests show why instead of buttons; questions take
// one pick each (a listed option or typed text) and several are sent together.
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { Card } from '@astryxdesign/core/Card'
import { Badge } from '@astryxdesign/core/Badge'
import { Button } from '@astryxdesign/core/Button'
import { Code } from '@astryxdesign/core/Code'
import { HStack } from '@astryxdesign/core/HStack'
import { VStack } from '@astryxdesign/core/VStack'
import { Text } from '@astryxdesign/core/Text'
import { SegmentedControl, SegmentedControlItem } from '@astryxdesign/core/SegmentedControl'
import { RadioList, RadioListItem } from '@astryxdesign/core/RadioList'
import { TextInput } from '@astryxdesign/core/TextInput'
import { useT } from '../i18n/I18n'
import type { PermissionRequestView } from '../types'
import { ChangeView } from './DiffView'
import { blockedReason, changeOf, inputSummary, optionTone, slotLabel, slotsOf, type Slot } from './permissionLogic'

/** How long the buttons wait after a different request moves into view. */
const SETTLE_MS = 500

export interface PermissionBoxProps {
  requests: PermissionRequestView[]
  /** Answer one request: an option id, or 'allow' with the question → answer map. */
  onRespond: (requestId: string, optionId: string, answers?: Record<string, string>) => Promise<void> | void
  /** Epoch ms; ticks every second by itself when omitted. */
  now?: number
  formatError?: (e: unknown) => string
}

export function PermissionBox({ requests, onRespond, now: nowProp, formatError }: PermissionBoxProps) {
  const t = useT()
  const slots = useMemo(() => slotsOf(requests), [requests])
  const [activeKey, setActiveKey] = useState<string | null>(null)
  const [picks, setPicks] = useState<Record<string, string>>({})
  const [answering, setAnswering] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const ticking = nowProp === undefined && requests.some((r) => typeof r.expiresAtMs === 'number')
  const [clock, setClock] = useState(() => Date.now())
  useEffect(() => {
    if (!ticking) return
    const id = setInterval(() => setClock(Date.now()), 1000)
    return () => clearInterval(id)
  }, [ticking])
  const now = nowProp ?? clock

  // Keep showing the request the user is looking at: a new one never takes its place. When it goes
  // away (answered elsewhere, expired) another one moves in, and its buttons wait a moment so a click
  // meant for the old one does not land on the new one.
  const shownKey = slots.find((s) => s.key === activeKey)?.key ?? slots[0]?.key ?? null
  const [settling, setSettling] = useState(false)
  const lastShown = useRef<string | null>(null)
  // A layout effect, so the buttons are disabled before the new request is first painted.
  useLayoutEffect(() => {
    if (shownKey !== activeKey) setActiveKey(shownKey)
    const changed = lastShown.current !== null && shownKey !== null && lastShown.current !== shownKey
    lastShown.current = shownKey
    if (!changed) return
    setSettling(true)
    const id = setTimeout(() => setSettling(false), SETTLE_MS)
    return () => clearTimeout(id)
  }, [shownKey]) // eslint-disable-line react-hooks/exhaustive-deps

  if (!slots.length) return null
  const active = slots.find((s) => s.key === shownKey) ?? slots[0]!
  const busy = answering || settling
  // Questions of a request that has expired or must be answered on the target computer take no answers.
  const questionSlots = slots.filter((s) => s.question !== undefined && !blockedReason(s.req, now))
  const batch = questionSlots.length > 1
  const pickKey = (s: Slot) => `${s.req.id}:${s.question}`
  const answered = (s: Slot) => !!picks[pickKey(s)]?.trim()

  const run = async (f: () => Promise<void> | void) => {
    setAnswering(true)
    setError(null)
    try {
      await f()
    } catch (e) {
      setError(formatError ? formatError(e) : e instanceof Error ? e.message : String(e))
      throw e
    } finally {
      setAnswering(false)
    }
  }
  const answersOf = (req: PermissionRequestView) =>
    Object.fromEntries((req.questions ?? []).map((q, qi) => [q.question, (picks[`${req.id}:${qi}`] ?? '').trim()]))
  const clearPicks = (req: PermissionRequestView) =>
    setPicks((p) => Object.fromEntries(Object.entries(p).filter(([k]) => !k.startsWith(`${req.id}:`))))
  const sendQuestions = (req: PermissionRequestView) =>
    blockedReason(req, now) ||
    run(async () => {
      await onRespond(req.id, 'allow', answersOf(req))
      clearPicks(req)
    }).catch(() => {})
  const sendAll = () =>
    run(async () => {
      for (const req of requests.filter((r) => r.questions?.length && !blockedReason(r, now))) {
        await onRespond(req.id, 'allow', answersOf(req))
        clearPicks(req)
      }
    }).catch(() => {})
  const nextUnanswered = () => {
    const i = questionSlots.indexOf(active)
    const order = [...questionSlots.slice(i + 1), ...questionSlots.slice(0, i)]
    return order.find((s) => !answered(s))
  }

  return (
    <Card padding={3} variant="default" elevation="low">
      <VStack gap={3} data-testid="permission-box">
        {slots.length > 1 ? (
          <HStack gap={2} vAlign="center" wrap="wrap">
            <Text type="supporting">{t('perm.waitingCount', { n: slots.length })}</Text>
            <SegmentedControl size="sm" label={t('perm.waitingCount', { n: slots.length })} value={active.key} onChange={setActiveKey}>
              {slots.map((s, i) => (
                <SegmentedControlItem key={s.key} value={s.key} label={`${s.question !== undefined && answered(s) ? '✓' : i + 1} ${slotLabel(s, t('perm.toolFallback'))}`} />
              ))}
            </SegmentedControl>
          </HStack>
        ) : null}
        {active.question === undefined ? (
          <Approval slot={active} now={now} answering={busy} onPick={(optionId) => run(() => onRespond(active.req.id, optionId)).catch(() => {})} />
        ) : (
          <Question
            slot={active}
            blocked={blockedReason(active.req, now)}
            value={picks[pickKey(active)] ?? ''}
            onChange={(v, viaOption) => {
              setPicks((p) => ({ ...p, [pickKey(active)]: v }))
              if (batch && viaOption) {
                const next = questionSlots[questionSlots.indexOf(active) + 1]
                if (next) setActiveKey(next.key)
              }
            }}
            onEnter={() => {
              if (!batch) return void (active.req.questions!.every((_, qi) => picks[`${active.req.id}:${qi}`]?.trim()) && sendQuestions(active.req))
              if (questionSlots.every(answered)) return void sendAll()
              const n = nextUnanswered()
              if (n) setActiveKey(n.key)
            }}
          />
        )}
        {active.question !== undefined && !blockedReason(active.req, now) ? (
          batch ? (
            <HStack gap={2} vAlign="center" hAlign="end">
              <Text type="supporting">{t('perm.answeredCount', { done: questionSlots.filter(answered).length, total: questionSlots.length })}</Text>
              {questionSlots.indexOf(active) < questionSlots.length - 1 ? (
                <Button label={t('perm.nextQuestion')} size="sm" onClick={() => setActiveKey(questionSlots[questionSlots.indexOf(active) + 1]!.key)} />
              ) : (
                <Button label={t('perm.sendAll')} size="sm" variant="primary" isDisabled={busy || !questionSlots.every(answered)} onClick={sendAll} />
              )}
            </HStack>
          ) : (
            <HStack hAlign="end">
              <Button
                label={t('perm.sendAnswer')}
                size="sm"
                variant="primary"
                isDisabled={busy || !active.req.questions!.every((_, qi) => picks[`${active.req.id}:${qi}`]?.trim())}
                onClick={() => sendQuestions(active.req)}
              />
            </HStack>
          )
        ) : null}
        {error ? <Text color="inherit"><span className="aui-text-error">{error}</span></Text> : null}
      </VStack>
    </Card>
  )
}

function Approval({ slot, now, answering, onPick }: { slot: Slot; now: number; answering: boolean; onPick: (optionId: string) => void }) {
  const t = useT()
  const { req } = slot
  const change = changeOf(req)
  const summary = inputSummary(req, change)
  const blocked = blockedReason(req, now)
  return (
    <VStack gap={2}>
      <HStack gap={2} vAlign="center" wrap="wrap">
        <Badge variant="warning" label={t('perm.title')} />
        <Text weight="semibold">{req.title || t('perm.toolFallback')}</Text>
        {req.toolName && req.toolName !== req.title ? <Code>{req.toolName}</Code> : null}
        {blocked ? <Badge variant={blocked === 'expired' ? 'neutral' : 'info'} label={blocked === 'expired' ? t('perm.expired') : t('perm.nativeBadge')} /> : null}
      </HStack>
      {change ? <ChangeView change={change} empty={<Text type="supporting">{t('perm.noChange')}</Text>} /> : null}
      {change?.kind === 'diff' && change.wholeFile ? <Text type="supporting">{t('perm.wholeFile')}</Text> : null}
      {change?.kind === 'diff' && change.truncated ? <Text type="supporting">{t('perm.changeTruncated')}</Text> : null}
      {!change && req.changeOmitted ? <Text type="supporting">{t(req.changeOmitted === 'binary' ? 'perm.changeOmittedBinary' : 'perm.changeOmittedLarge')}</Text> : null}
      {summary ? <pre className="aui-pre aui-pre-short">{summary}</pre> : null}
      {blocked ? (
        <Text type="supporting">{blocked === 'expired' ? t('perm.expiredHint') : t('perm.nativeOnly')}</Text>
      ) : (
        <HStack gap={2} wrap="wrap">
          {req.options.map((o) => {
            const tone = optionTone(o.kind)
            return (
              <Button
                key={o.id}
                label={o.label}
                size="sm"
                variant={tone === 'allow' ? 'primary' : 'secondary'}
                isDisabled={answering}
                onClick={() => onPick(o.id)}
                data-option-tone={tone}
              />
            )
          })}
        </HStack>
      )}
      {!blocked && req.sendState === 'sent' ? <Text type="supporting">{t('perm.sent')}</Text> : null}
      {!blocked && req.sendState === 'pending' ? <Text type="supporting">{t('perm.pending')}</Text> : null}
    </VStack>
  )
}

function Question({
  slot,
  blocked,
  value,
  onChange,
  onEnter,
}: {
  slot: Slot
  blocked: 'expired' | 'native' | null
  value: string
  onChange: (v: string, viaOption: boolean) => void
  onEnter: () => void
}) {
  const t = useT()
  const q = slot.req.questions![slot.question!]!
  const options = q.options ?? []
  const listed = options.some((o) => o.label === value)
  const head = (
    <HStack gap={2} vAlign="center">
      <Badge variant="info" label={t('perm.questionTitle')} />
      {q.header ? <Text weight="semibold">{q.header}</Text> : null}
      {blocked ? <Badge variant={blocked === 'expired' ? 'neutral' : 'info'} label={blocked === 'expired' ? t('perm.expired') : t('perm.nativeBadge')} /> : null}
    </HStack>
  )
  if (blocked)
    return (
      <VStack gap={2}>
        {head}
        <Text>{q.question}</Text>
        <Text type="supporting">{blocked === 'expired' ? t('perm.expiredHint') : t('perm.nativeOnly')}</Text>
      </VStack>
    )
  return (
    <VStack gap={2}>
      {head}
      <Text>{q.question}</Text>
      {options.length ? (
        <RadioList label={q.question} isLabelHidden value={listed ? value : ''} onChange={(v) => onChange(v, true)}>
          {options.map((o) => (
            <RadioListItem key={o.label} value={o.label} label={o.label} description={o.description} />
          ))}
        </RadioList>
      ) : null}
      <div
        onKeyDown={(e) => {
          if (e.key === 'Enter' && !e.nativeEvent.isComposing && e.keyCode !== 229) {
            e.preventDefault()
            onEnter()
          }
        }}
      >
        <TextInput label={t('perm.questionFree')} value={listed ? '' : value} onChange={(v) => onChange(v, false)} placeholder={t('perm.questionFree')} isLabelHidden />
      </div>
    </VStack>
  )
}
