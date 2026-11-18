// The message box: Astryx ChatComposer, controlled, with this package's send rules on top.
//  - Enter sends, Shift+Enter breaks the line; an Enter that commits an IME composition (Korean,
//    Japanese) never sends — Astryx's input guards it and so does `blockEnter` below.
//  - The draft is cleared when the send starts and put back if it fails, so a failed send is retried
//    by pressing Enter again (AgentLiveDialog behaviour).
//  - Files come in by the clip button, paste or drop; the host uploads them and reports progress.
import { useCallback, useEffect, useRef, useState, type ClipboardEvent, type DragEvent, type KeyboardEvent, type ReactNode } from 'react'
import { ChatComposer, ChatComposerDrawer, ChatComposerInput, ChatSendButton } from '@astryxdesign/core/Chat'
import { IconButton } from '@astryxdesign/core/IconButton'
import { Icon } from '@astryxdesign/core/Icon'
import { useT } from '../i18n/I18n'
import { useUrlContext } from '../markdown/AgentMarkdown'
import { imageDecision } from '../markdown/urlPolicy'
import { PaperclipIcon, FileIcon } from '../icons'
import type { AttachmentChipView } from '../types'
import { composerMode, type ComposerState } from './chatLogic'

export interface AgentComposerProps extends Omit<ComposerState, 'draft' | 'sending'> {
  draft: string
  onDraftChange: (draft: string) => void
  /** Resolve when the message was accepted; reject to keep the draft and show the error. */
  onSend: (text: string) => Promise<void> | void
  onInterrupt?: () => void
  placeholder?: string
  attachments?: AttachmentChipView[]
  canAttach?: boolean
  onAddFiles?: (files: File[]) => void
  onRemoveAttachment?: (key: string) => void
  /** Left of the footer: runner, model, effort, permission pickers. */
  footerActions?: ReactNode
  /** Right of the header: what the agent is doing, elapsed time. */
  headerContext?: ReactNode
  /** A message from the host (e.g. offline), shown under the composer. */
  status?: { type: 'error' | 'warning'; message: string }
  /** How a rejected send's error is worded. */
  formatError?: (e: unknown) => string
  density?: 'compact' | 'balanced'
}

const isImeEnter = (e: KeyboardEvent) => e.nativeEvent.isComposing || e.keyCode === 229

export function AgentComposer(props: AgentComposerProps) {
  const t = useT()
  const { draft, onDraftChange, onSend, canPrompt, offline, running } = props
  const [sending, setSending] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const fileInput = useRef<HTMLInputElement>(null)
  const { canSend, stopMode } = composerMode({ draft, canPrompt, offline, sending, running })
  const canSendRef = useRef(canSend)
  canSendRef.current = canSend
  const draftRef = useRef(draft)
  draftRef.current = draft
  // A send that settles after this composer is gone (the window moved to another session) must not
  // write its text into whatever composer took its place.
  const mounted = useRef(true)
  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])

  const submit = useCallback(
    (text: string) => {
      // Astryx empties the box right after this returns; a refused send puts it back.
      if (!canSendRef.current) {
        queueMicrotask(() => onDraftChange(text))
        return
      }
      setError(null)
      setSending(true)
      Promise.resolve()
        .then(() => onSend(text))
        .then(
          () => mounted.current && setSending(false),
          (e: unknown) => {
            if (!mounted.current) return
            setSending(false)
            // Put the text back only if nothing new was typed while it was being sent.
            if (!draftRef.current.trim()) onDraftChange(text)
            setError(t('chat.sendFailed', { error: props.formatError ? props.formatError(e) : e instanceof Error ? e.message : String(e) }))
          },
        )
    },
    [onDraftChange, onSend, props.formatError, t],
  )

  // Enter that would submit while sending is not allowed: swallow it so the draft stays as typed.
  const blockEnter = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== 'Enter' || e.shiftKey || isImeEnter(e)) return
    if (!canSendRef.current) e.preventDefault()
  }

  const addFiles = (files: FileList | File[] | null | undefined) => {
    const list = files ? Array.from(files) : []
    if (list.length && props.canAttach && canPrompt) props.onAddFiles?.(list)
  }
  const onPaste = (e: ClipboardEvent) => {
    const files = Array.from(e.clipboardData?.files ?? [])
    if (!files.length) return // a text paste is the editor's business
    e.preventDefault()
    addFiles(files)
  }
  const [dragOver, setDragOver] = useState(0)
  const hasFiles = (e: DragEvent) => Array.from(e.dataTransfer?.types ?? []).includes('Files')
  const dropHandlers = props.canAttach
    ? {
        onDragEnter: (e: DragEvent) => hasFiles(e) && setDragOver((n) => n + 1),
        onDragLeave: (e: DragEvent) => hasFiles(e) && setDragOver((n) => Math.max(0, n - 1)),
        onDragOver: (e: DragEvent) => hasFiles(e) && e.preventDefault(),
        onDrop: (e: DragEvent) => {
          if (!hasFiles(e)) return
          e.preventDefault()
          setDragOver(0)
          addFiles(e.dataTransfer.files)
        },
      }
    : {}

  const chips = props.attachments ?? []
  const status = error ? { type: 'error' as const, message: error } : props.status

  return (
    <div className="aui-composer" data-drag-over={dragOver > 0 || undefined} onPaste={onPaste} {...dropHandlers}>
      <ChatComposer
        value={draft}
        onChange={(v) => {
          if (error) setError(null)
          onDraftChange(v)
        }}
        onSubmit={submit}
        onStop={props.onInterrupt}
        isStopShown={stopMode}
        isDisabled={!canPrompt}
        density={props.density}
        placeholder={props.placeholder ?? t('chat.placeholder')}
        status={status}
        input={<ChatComposerInput onKeyDown={blockEnter} />}
        sendButton={<ChatSendButton isStopShown={stopMode} isDisabled={!canSend} onStop={props.onInterrupt} />}
        drawer={
          chips.length ? (
            <ChatComposerDrawer label={t('chat.attachments')}>
              <div className="aui-chips">
                {chips.map((c) => (
                  <AttachmentChip key={c.key} chip={c} onRemove={props.onRemoveAttachment} />
                ))}
              </div>
            </ChatComposerDrawer>
          ) : undefined
        }
        headerActions={
          props.canAttach ? (
            <>
              <IconButton label={t('chat.attach')} tooltip={t('chat.attach')} icon={<Icon icon={PaperclipIcon} />} size="sm" variant="ghost" isDisabled={!canPrompt} onClick={() => fileInput.current?.click()} />
              <input
                ref={fileInput}
                type="file"
                multiple
                hidden
                data-testid="attach-input"
                onChange={(e) => {
                  addFiles(e.currentTarget.files)
                  e.currentTarget.value = ''
                }}
              />
            </>
          ) : undefined
        }
        headerContext={props.headerContext}
        footerActions={props.footerActions}
      />
    </div>
  )
}

function AttachmentChip({ chip, onRemove }: { chip: AttachmentChipView; onRemove?: (key: string) => void }) {
  const t = useT()
  const ctx = useUrlContext()
  const thumb = chip.preview ? imageDecision(chip.preview, ctx) : null
  const pct = Math.floor((chip.sent / Math.max(chip.size, 1)) * 100)
  return (
    <span className="aui-chip" data-state={chip.state} title={chip.error ?? chip.name}>
      {thumb?.load === 'direct' ? <img className="aui-chip-thumb" src={thumb.src} alt="" /> : <Icon icon={FileIcon} size="sm" />}
      <span className="aui-chip-name">{chip.name}</span>
      {chip.state === 'uploading' ? <span className="aui-chip-meta">{pct}%</span> : null}
      {chip.state === 'failed' ? <span className="aui-chip-meta aui-text-error">{t('chat.attachFailed')}</span> : null}
      {onRemove ? <IconButton label={t('chat.removeAttachment', { name: chip.name })} icon={<Icon icon="close" />} size="sm" variant="ghost" onClick={() => onRemove(chip.key)} /> : null}
    </span>
  )
}
