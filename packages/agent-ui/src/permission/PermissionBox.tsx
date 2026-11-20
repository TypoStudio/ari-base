// A tool-approval request (or the agent's questions), answered in place.
// Behaviour and shape of AgentPermissionBox.vue: a tinted card with a small badge, the call's detail,
// and allow / always allow / reject; one pill tab per approval and per question; a new request never
// steals the active tab; expired and target-only requests show why instead of buttons; questions are
// numbered option rows taking one pick each (a listed option or typed text), several sent together.
// Unlike the Vue box, an edit is shown as a coloured diff (DiffView).
import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react'
import { Button } from '@astryxdesign/core/Button'
import { Icon } from '@astryxdesign/core/Icon'
import { TextInput } from '@astryxdesign/core/TextInput'
import { SMALL, SMALL_DANGER } from '../buttonStyle'
import { useT } from '../i18n/I18n'
import { AllowIcon, AlwaysIcon, QuestionIcon, RejectIcon, SendIcon, ShieldIcon } from '../icons'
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
    <div className="aui-perm" data-testid="permission-box">
      {slots.length > 1 ? (
        <div className="aui-perm-tabs">
          <span className="aui-perm-count">{t('perm.waitingCount', { n: slots.length })}</span>
          <div className="aui-perm-tabs" role="tablist" aria-label={t('perm.waitingCount', { n: slots.length })} onKeyDown={(e) => moveFocus(e, '[role="tab"]', 'ArrowLeft', 'ArrowRight')}>
            {slots.map((s, i) => (
              <button key={s.key} type="button" role="tab" className="aui-perm-tab" aria-selected={s.key === active.key} tabIndex={s.key === active.key ? 0 : -1} onClick={() => setActiveKey(s.key)}>
                <span className="aui-perm-no">{s.question !== undefined && answered(s) ? '✓' : i + 1}</span>
                <span className="aui-perm-tab-label">{slotLabel(s, t('perm.toolFallback'))}</span>
              </button>
            ))}
          </div>
        </div>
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
          <div className="aui-perm-actions" data-align="end">
            <span className="aui-perm-hint">{t('perm.answeredCount', { done: questionSlots.filter(answered).length, total: questionSlots.length })}</span>
            {questionSlots.indexOf(active) < questionSlots.length - 1 ? (
              <Button label={t('perm.nextQuestion')} size="sm" style={SMALL} onClick={() => setActiveKey(questionSlots[questionSlots.indexOf(active) + 1]!.key)} />
            ) : (
              <Button label={t('perm.sendAll')} icon={<Icon icon={SendIcon} size="sm" />} size="sm" variant="primary" style={SMALL} isDisabled={busy || !questionSlots.every(answered)} onClick={sendAll} />
            )}
          </div>
        ) : (
          <div className="aui-perm-actions" data-align="end">
            <Button
              label={t('perm.sendAnswer')}
              icon={<Icon icon={SendIcon} size="sm" />}
              size="sm"
              variant="primary"
              style={SMALL}
              isDisabled={busy || !active.req.questions!.every((_, qi) => picks[`${active.req.id}:${qi}`]?.trim())}
              onClick={() => sendQuestions(active.req)}
            />
          </div>
        )
      ) : null}
      {error ? <div className="aui-perm-error">{error}</div> : null}
    </div>
  )
}

/** Arrow keys move among a group's buttons (tabs, option rows); activating one stays a click. */
function moveFocus(e: KeyboardEvent<HTMLElement>, selector: string, prevKey: string, nextKey: string) {
  if (e.key !== prevKey && e.key !== nextKey) return
  const all = [...e.currentTarget.querySelectorAll<HTMLElement>(selector)]
  const i = all.indexOf(document.activeElement as HTMLElement)
  if (i < 0) return
  e.preventDefault()
  all[(i + (e.key === nextKey ? 1 : -1) + all.length) % all.length]!.focus()
}

/** The box sits above the composer, so its diff is kept short: the buttons stay in sight without scrolling. */
const DIFF_MAX = 'min(220px, 22vh)'

/** The small pill that says a request is expired, or must be answered on the target computer. */
function BlockedBadge({ blocked }: { blocked: 'expired' | 'native' }) {
  const t = useT()
  return (
    <span className="aui-badge" data-tone={blocked === 'expired' ? undefined : 'info'}>
      {blocked === 'expired' ? t('perm.expired') : t('perm.nativeBadge')}
    </span>
  )
}

function Approval({ slot, now, answering, onPick }: { slot: Slot; now: number; answering: boolean; onPick: (optionId: string) => void }) {
  const t = useT()
  const { req } = slot
  const change = changeOf(req)
  const summary = inputSummary(req, change)
  const blocked = blockedReason(req, now)
  return (
    <div className="aui-perm-section">
      <div className="aui-perm-head">
        <span className="aui-badge" data-tone="accent">
          <Icon icon={ShieldIcon} size="xsm" color="inherit" />
          {t('perm.title')}
        </span>
        <span className="aui-perm-title">{req.title || t('perm.toolFallback')}</span>
        {req.toolName && req.toolName !== req.title ? <span className="aui-perm-tool">{req.toolName}</span> : null}
        {blocked ? <BlockedBadge blocked={blocked} /> : null}
      </div>
      {change ? <ChangeView change={change} maxHeight={DIFF_MAX} empty={<div className="aui-perm-hint">{t('perm.noChange')}</div>} /> : null}
      {change?.kind === 'diff' && change.wholeFile ? <div className="aui-perm-hint">{t('perm.wholeFile')}</div> : null}
      {change?.truncated ? <div className="aui-perm-hint">{t('perm.changeTruncated')}</div> : null}
      {!change && req.changeOmitted ? <div className="aui-perm-hint">{t(req.changeOmitted === 'binary' ? 'perm.changeOmittedBinary' : 'perm.changeOmittedLarge')}</div> : null}
      {summary ? <pre className="aui-pre aui-pre-short">{summary}</pre> : null}
      {blocked ? (
        <div className="aui-perm-hint">{blocked === 'expired' ? t('perm.expiredHint') : t('perm.nativeOnly')}</div>
      ) : (
        <div className="aui-perm-actions">
          {req.options.map((o) => {
            const tone = optionTone(o.kind)
            return (
              <Button
                key={o.id}
                label={o.label}
                icon={<Icon icon={tone === 'allow' ? AllowIcon : tone === 'reject' ? RejectIcon : AlwaysIcon} size="sm" />}
                size="sm"
                variant={tone === 'allow' ? 'primary' : tone === 'reject' ? 'ghost' : 'secondary'}
                style={tone === 'reject' ? SMALL_DANGER : SMALL}
                isDisabled={answering}
                onClick={() => onPick(o.id)}
                data-option-tone={tone}
              />
            )
          })}
        </div>
      )}
      {!blocked && req.sendState === 'sent' ? <div className="aui-perm-hint">{t('perm.sent')}</div> : null}
      {!blocked && req.sendState === 'pending' ? <div className="aui-perm-hint">{t('perm.pending')}</div> : null}
    </div>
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
  const id = useId()
  const q = slot.req.questions![slot.question!]!
  const options = q.options ?? []
  const listed = options.some((o) => o.label === value)
  const head = (
    <div className="aui-perm-head">
      <span className="aui-badge" data-tone="info">
        <Icon icon={QuestionIcon} size="xsm" color="inherit" />
        {t('perm.questionTitle')}
      </span>
      {q.header ? <span className="aui-perm-title">{q.header}</span> : null}
      {blocked ? <BlockedBadge blocked={blocked} /> : null}
    </div>
  )
  if (blocked)
    return (
      <div className="aui-perm-section">
        {head}
        <div className="aui-pre-wrap">{q.question}</div>
        <div className="aui-perm-hint">{blocked === 'expired' ? t('perm.expiredHint') : t('perm.nativeOnly')}</div>
      </div>
    )
  // The row a Tab lands on: the picked one, else the first.
  const tabStop = listed ? value : options[0]?.label
  return (
    <div className="aui-perm-section">
      {head}
      <div className="aui-pre-wrap">{q.question}</div>
      {options.length ? (
        <div
          className="aui-perm-opts"
          role="radiogroup"
          aria-label={q.question}
          onKeyDown={(e) => {
            // As a radio group does: the arrows move and pick. Picking this way stays on the
            // question — only a click or Space/Enter on a row goes on to the next one.
            const before = document.activeElement
            moveFocus(e, '[role="radio"]', 'ArrowUp', 'ArrowDown')
            const now = document.activeElement
            const label = now !== before ? now?.getAttribute('aria-label') : null
            if (label) onChange(label, false)
          }}
        >
          {options.map((o, i) => (
            <button
              key={o.label}
              type="button"
              role="radio"
              className="aui-perm-opt"
              aria-checked={value === o.label}
              aria-label={o.label}
              aria-describedby={o.description ? `${id}-d${i}` : undefined}
              tabIndex={o.label === tabStop ? 0 : -1}
              onClick={() => onChange(o.label, true)}
            >
              <span className="aui-perm-no">{i + 1}</span>
              <span className="aui-perm-opt-text">
                <span className="aui-perm-opt-label">{o.label}</span>
                {o.description ? (
                  <span className="aui-perm-opt-desc" id={`${id}-d${i}`}>
                    {o.description}
                  </span>
                ) : null}
              </span>
            </button>
          ))}
        </div>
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
    </div>
  )
}
