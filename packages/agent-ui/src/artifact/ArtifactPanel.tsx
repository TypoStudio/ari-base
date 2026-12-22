// What a conversation made, beside the conversation — the artifact half of Astryx's AI chat template:
// a card in the transcript under the call that made the thing, and the thing itself in a panel at the
// conversation's side, as wide as the person drags it. In a window too narrow for two columns the
// panel is a full-window dialog instead.
//
// The text is drawn by the safe Markdown (no raw HTML; links and images by the page's policy): a
// document the agent wrote is agent text like any other.
import { useEffect, useRef, useState, type CSSProperties } from 'react'
import { ClickableCard } from '@astryxdesign/core/ClickableCard'
import { Dialog, DialogHeader } from '@astryxdesign/core/Dialog'
import { Icon } from '@astryxdesign/core/Icon'
import { IconButton } from '@astryxdesign/core/IconButton'
import { Layout, LayoutContent } from '@astryxdesign/core/Layout'
import { ResizeHandle, useResizable } from '@astryxdesign/core/Resizable'
import { Spinner } from '@astryxdesign/core/Spinner'
import { Toolbar } from '@astryxdesign/core/Toolbar'
import { useT } from '../i18n/I18n'
import { AgentMarkdown } from '../markdown/AgentMarkdown'
import { AllowIcon, CopyIcon, DocumentIcon } from '../icons'
import type { ArtifactText, ChatArtifact } from '../types'

/** What the panel has to draw for an artifact right now. */
export interface ArtifactView {
  /** The thing is being read. `text`, if any, is what was shown before. */
  loading: boolean
  text?: string
  partial?: boolean
  /** The read failed; `text` is what the conversation itself carried. */
  error?: string
}

/**
 * An artifact's text: read by `read` when the artifact names a local file and the host can read one
 * — again for each newer state of the same thing — and otherwise what the artifact carries. While a
 * newer state is read, the one before stays on screen.
 */
export function useArtifactText(artifact: ChatArtifact | undefined, read?: (artifact: ChatArtifact) => Promise<ArtifactText>, formatError?: (e: unknown) => string): ArtifactView {
  const key = artifact && read && artifact.path && !artifact.render ? `${artifact.id}\n${artifact.callKey}` : null
  const [got, setGot] = useState<{ id: string; key: string; text?: string; partial?: boolean; error?: string } | null>(null)
  const latest = useRef({ artifact, read, formatError })
  latest.current = { artifact, read, formatError }
  useEffect(() => {
    if (!key) return
    let live = true
    const { artifact: a, read: r } = latest.current
    r!(a!).then(
      (v) => live && setGot({ id: a!.id, key, text: v.text, partial: v.partial }),
      (e: unknown) => live && setGot({ id: a!.id, key, error: latest.current.formatError ? latest.current.formatError(e) : e instanceof Error ? e.message : String(e) }),
    )
    return () => {
      live = false
    }
  }, [key])
  if (!artifact) return { loading: false }
  if (!key) return { loading: false, text: artifact.text, partial: artifact.partial }
  if (got?.key === key) return got.error === undefined ? { loading: false, text: got.text, partial: got.partial } : { loading: false, text: artifact.text, partial: artifact.partial, error: got.error }
  return got?.id === artifact.id && got.error === undefined ? { loading: true, text: got.text, partial: got.partial } : { loading: true }
}

/** In the transcript, under the call that made it: opens the panel. */
export function ArtifactCard({ artifact, onOpen }: { artifact: ChatArtifact; onOpen?: (artifact: ChatArtifact) => void }) {
  const t = useT()
  return (
    <ClickableCard label={t('artifact.open', { title: artifact.title })} onClick={onOpen ? () => onOpen(artifact) : undefined} isDisabled={!onOpen} variant="muted" padding={3} width="100%" maxWidth={360} data-testid="artifact-card">
      <span className="aui-artifact-card">
        <Icon icon={DocumentIcon} size="md" color="secondary" />
        <span className="aui-artifact-name">
          <span className="aui-artifact-title">{artifact.title}</span>
          <span className="aui-artifact-sub">{artifact.label ?? t('artifact.document')}</span>
        </span>
        {onOpen ? <Icon icon="chevronRight" size="sm" color="secondary" /> : null}
      </span>
    </ClickableCard>
  )
}

function ArtifactBody({ artifact, view }: { artifact: ChatArtifact; view: ArtifactView }) {
  const t = useT()
  if (artifact.render) return <div className="aui-artifact-body">{artifact.render()}</div>
  return (
    <div className="aui-artifact-body" data-testid="artifact-body" aria-busy={view.loading || undefined}>
      {view.error !== undefined ? (
        <div className="aui-notice" data-tone="warning" role="status">
          <span className="aui-notice-text">{t('artifact.unreadable', { error: view.error })}</span>
        </div>
      ) : null}
      {view.partial ? (
        <div className="aui-notice" role="status">
          <span className="aui-notice-text">{t('artifact.partial')}</span>
        </div>
      ) : null}
      {view.text === undefined ? (
        view.loading ? (
          <div className="aui-artifact-none">
            <Spinner size="md" />
          </div>
        ) : (
          <div className="aui-artifact-none">{t('artifact.noContent')}</div>
        )
      ) : artifact.format === 'text' ? (
        <pre className="aui-artifact-text">{view.text}</pre>
      ) : (
        <AgentMarkdown>{view.text}</AgentMarkdown>
      )}
    </div>
  )
}

/** Copies the artifact's text as it is shown. Nothing to copy, no button. */
function CopyText({ text }: { text?: string }) {
  const t = useT()
  const [state, setState] = useState<'idle' | 'copied' | 'failed'>('idle')
  useEffect(() => {
    if (state === 'idle') return
    const id = setTimeout(() => setState('idle'), 1500)
    return () => clearTimeout(id)
  }, [state])
  if (!text) return null
  const label = state === 'copied' ? t('chat.copied') : state === 'failed' ? t('chat.copyFailed') : t('chat.copy')
  return (
    <IconButton
      label={label}
      tooltip={label}
      size="sm"
      variant="ghost"
      icon={<Icon icon={state === 'copied' ? AllowIcon : CopyIcon} size="sm" color="inherit" />}
      onClick={() => {
        Promise.resolve()
          .then(() => navigator.clipboard.writeText(text))
          .then(
            () => setState('copied'),
            () => setState('failed'),
          )
      }}
    />
  )
}

const subtitleOf = (artifact: ChatArtifact, document: string) => [artifact.label ?? document, artifact.path].filter(Boolean).join(' · ')

export interface ArtifactPanelProps {
  artifact: ChatArtifact
  view: ArtifactView
  onClose: () => void
}

/** At the conversation's side: a drag handle, then a header (what it is, copy, close) over the thing itself. */
export function ArtifactPanel({ artifact, view, onClose }: ArtifactPanelProps) {
  const t = useT()
  const resize = useResizable({ defaultSize: 520, minSize: 360, maxSize: 960, autoSaveId: 'aui-artifact-panel' })
  const subtitle = subtitleOf(artifact, t('artifact.document'))
  return (
    <>
      <ResizeHandle direction="horizontal" resizable={resize.props} isReversed pillPlacement="start" hasDivider label={t('artifact.resize')} className="aui-artifact-handle" />
      <aside className="aui-artifact" style={{ '--aui-artifact-width': `${resize.size}px` } as CSSProperties} aria-label={artifact.title} data-testid="artifact-panel">
        <Toolbar
          label={t('artifact.actions')}
          dividers={['bottom']}
          startContent={
            <span className="aui-artifact-card">
              <Icon icon={DocumentIcon} size="sm" color="secondary" />
              <span className="aui-artifact-name">
                <span className="aui-artifact-title">{artifact.title}</span>
                <span className="aui-artifact-sub" title={subtitle}>
                  {subtitle}
                </span>
              </span>
            </span>
          }
          endContent={
            <>
              {view.loading ? <Spinner size="sm" /> : null}
              <CopyText text={artifact.render ? undefined : view.text} />
              <IconButton label={t('artifact.close')} tooltip={t('artifact.close')} size="sm" variant="ghost" icon={<Icon icon="close" size="sm" color="inherit" />} onClick={onClose} />
            </>
          }
        />
        <div className="aui-artifact-scroll">
          <ArtifactBody artifact={artifact} view={view} />
        </div>
      </aside>
    </>
  )
}

/** The same, over the whole window: where there is no room for a second column. */
export function ArtifactDialog({ artifact, view, onClose }: ArtifactPanelProps) {
  const t = useT()
  const close = (open: boolean) => {
    if (!open) onClose()
  }
  return (
    <Dialog isOpen onOpenChange={close} purpose="info" variant="fullscreen">
      <Layout
        header={<DialogHeader title={artifact.title} subtitle={subtitleOf(artifact, t('artifact.document'))} hasDivider onOpenChange={close} endContent={<CopyText text={artifact.render ? undefined : view.text} />} />}
        content={
          <LayoutContent padding={0}>
            <div className="aui-artifact-scroll" data-testid="artifact-dialog">
              <ArtifactBody artifact={artifact} view={view} />
            </div>
          </LayoutContent>
        }
      />
    </Dialog>
  )
}
