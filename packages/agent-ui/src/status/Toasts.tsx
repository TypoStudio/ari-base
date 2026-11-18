// Agent notifications (AgentToasts.vue + AgentToastCard.vue): a stack at the bottom-start corner.
// The notify store owns the list — at most four, newest last, nothing expires by itself — so the
// Astryx Toast cards here never hide on a timer.
import { Toast } from '@astryxdesign/core/Toast'
import { Button } from '@astryxdesign/core/Button'
import { useT } from '../i18n/I18n'
import type { ToastView } from '../types'

export interface ToastsProps {
  toasts: ToastView[]
  onOpen?: (id: string) => void
  onDismiss: (id: string) => void
}

export function Toasts({ toasts, onOpen, onDismiss }: ToastsProps) {
  const t = useT()
  if (!toasts.length) return null
  return (
    <div className="aui-toasts" role="status" aria-live="polite" data-testid="toasts">
      {toasts.map((x) => (
        <Toast
          key={x.id}
          type={x.failed ? 'error' : 'info'}
          isAutoHide={false}
          autoHideDuration={0}
          data-toast-source={x.source}
          body={
            <span className="aui-toast-body">
              <span className="aui-toast-title">{x.title}</span>
              {x.body ? <span className="aui-toast-text">{x.body}</span> : null}
            </span>
          }
          endContent={
            x.hasAction && onOpen ? (
              <Button
                label={x.asks ? t('toast.answer') : t('toast.open')}
                size="sm"
                variant="secondary"
                onClick={() => {
                  onOpen(x.id)
                  onDismiss(x.id)
                }}
              />
            ) : undefined
          }
          onDismiss={() => onDismiss(x.id)}
        />
      ))}
    </div>
  )
}
