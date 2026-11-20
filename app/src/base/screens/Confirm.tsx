import { useEffect, useRef, useState } from 'react'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { EmptyState } from '@astryxdesign/core/EmptyState'
import { Icon } from '@astryxdesign/core/Icon'
import { Text } from '@astryxdesign/core/Text'
import { Check, CircleCheck, Globe, X } from 'lucide-react'
import type { AppApi, ConfirmView } from '../platform/api'
import { ErrorNotice, Loading, PageHead, useWords } from '../ui'
export function validQuestion(q: ConfirmView): boolean {
  return (
    Number.isSafeInteger(q.id) &&
    q.id > 0 &&
    typeof q.deploymentId === 'string' &&
    typeof q.summary === 'string' &&
    typeof q.detail === 'string'
  )
}
// One mount loads ONE question. No query, hash, message listener, window.name, Markdown, HTML,
// row parser, whitespace trimming or follow-up pending read may change what an answer refers to.
export function Confirm({ api }: { api: AppApi }) {
  const w = useWords()
  const [view, setView] = useState<ConfirmView | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<unknown>(null)
  const [busy, setBusy] = useState(false)
  const current = useRef<ConfirmView | null>(null)
  const decided = useRef(false)
  const deny = useRef<HTMLButtonElement>(null)
  useEffect(() => {
    let live = true
    // Closing the window refuses in Rust (deny_if_current). Deliberately no close listener here:
    // registering one would stop the native close (see platform/tauri.ts).
    void api
      .confirmPending()
      .then((q) => {
        if (!live) return
        if (q && !validQuestion(q)) throw new Error('invalid_confirmation')
        current.current = q
        setView(q)
      })
      .catch((e) => {
        if (live) setError(e)
      })
      .finally(() => {
        if (live) setLoading(false)
      })
    return () => {
      live = false
      current.current = null
    }
  }, [api])
  useEffect(() => {
    if (view) deny.current?.focus()
  }, [view])
  const answer = async (approved: boolean) => {
    const q = current.current
    if (!q || decided.current) return
    decided.current = true
    setBusy(true)
    setError(null)
    try {
      await api.confirmAnswer(q.id, approved)
      current.current = null
      setView(null)
    } catch (e) {
      setError(e)
      decided.current = false
    } finally {
      setBusy(false)
    }
  }
  return (
    <main
      className="page confirm-page"
      onKeyDown={(e) => {
        if (e.key === 'Escape') {
          e.preventDefault()
          void answer(false)
        }
      }}
    >
      <Text type="supporting">{__BRAND__.productName}</Text>
      {loading ? (
        <Loading />
      ) : view ? (
        <>
          <PageHead title={view.summary} />
          <Card>
            <div className="stack">
              <div className="section-title">
                <Icon icon={Globe} size="sm" color="secondary" />
                <Text weight="semibold">{w('요청 출처', 'Request origin')}</Text>
              </div>
              <pre data-testid="confirm-origin" className="exact-text">
                {view.deploymentId}
              </pre>
            </div>
          </Card>
          <Card>
            <pre data-testid="confirm-detail" className="exact-text">
              {view.detail}
            </pre>
          </Card>
        </>
      ) : !error ? (
        <EmptyState
          icon={<Icon icon={CircleCheck} color="secondary" />}
          title={w('이미 처리된 확인입니다', 'This question is closed')}
          description={w('이 창을 닫아도 됩니다.', 'You can close this window.')}
        />
      ) : null}
      <ErrorNotice error={error} />
      <footer className="confirm-actions">
        <Button ref={deny} label={w('거부', 'Deny')} icon={<Icon icon={X} />} isDisabled={!view || busy} onClick={() => void answer(false)} />
        <Button
          label={w('허용', 'Allow')}
          icon={<Icon icon={Check} />}
          variant="primary"
          isDisabled={!view || busy || loading}
          isLoading={busy}
          onClick={() => void answer(true)}
        />
      </footer>
    </main>
  )
}
