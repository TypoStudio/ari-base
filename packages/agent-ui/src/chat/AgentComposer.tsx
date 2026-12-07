// The message box, in the shape of AgentLiveDialog.vue's composer: one flat card holding the
// attachment chips, the text, and one bar — attach, the pickers, what the agent is doing, send.
// The text field is Astryx's ChatComposerInput and the button its ChatSendButton, each used on its
// own; the card and the bar are this package's.
//  - Enter sends, Shift+Enter breaks the line; an Enter that commits an IME composition (Korean,
//    Japanese) never sends — Astryx's input guards it and so does `blockEnter` below.
//  - A new line is always a line break (`<br>`), never a paragraph: the field reads its text back
//    from its DOM and only a `<br>` counts as a newline there. WebKit (the macOS app's webview) makes
//    a paragraph (`<div>`) when the Return comes through the input method — Shift+Enter right after
//    a Korean syllable — and those lines were joined into one when sent (`keepLineBreaks`).
//  - The draft is cleared when the send starts and put back if it fails, so a failed send is retried
//    by pressing Enter again (AgentLiveDialog behaviour).
//  - Files come in by the attach button, paste or drop; the host uploads them and reports progress.
import { useCallback, useEffect, useRef, useState, type ClipboardEvent, type DragEvent, type KeyboardEvent, type MouseEvent, type ReactNode } from 'react'
import { ChatComposerInput, ChatSendButton, type ChatComposerInputHandle } from '@astryxdesign/core/Chat'
import { IconButton } from '@astryxdesign/core/IconButton'
import { Icon } from '@astryxdesign/core/Icon'
import { useT } from '../i18n/I18n'
import { useUrlContext } from '../markdown/AgentMarkdown'
import { imageDecision } from '../markdown/urlPolicy'
import { PlusIcon, FileIcon } from '../icons'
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
  /** In the bar, after the attach button: runner, model, effort, permission pickers. */
  pickers?: ReactNode
  /** In the bar, before the send button: what the agent is doing, elapsed time. */
  workIndicator?: ReactNode
  /** The text field is `extra` CSS px taller than at rest (its minimum height), as its text takes more lines. */
  onInputGrow?: (extra: number) => void
  /** A message from the host (e.g. offline), shown under the composer. */
  status?: { type: 'error' | 'warning'; message: string }
  /** How a rejected send's error is worded. */
  formatError?: (e: unknown) => string
}

const isImeEnter = (e: KeyboardEvent) => e.nativeEvent.isComposing || e.keyCode === 229

/** Turns every paragraph the field's editor would make into a line break. Returns the undo. */
export function keepLineBreaks(box: HTMLElement | null): (() => void) | undefined {
  const editable = box?.matches('[contenteditable]') ? box : box?.querySelector<HTMLElement>('[contenteditable]')
  if (!editable) return undefined
  const onBeforeInput = (e: Event) => {
    if ((e as InputEvent).inputType !== 'insertParagraph') return
    e.preventDefault()
    editable.ownerDocument.execCommand('insertLineBreak')
  }
  editable.addEventListener('beforeinput', onBeforeInput)
  return () => editable.removeEventListener('beforeinput', onBeforeInput)
}

export function AgentComposer(props: AgentComposerProps) {
  const t = useT()
  const { draft, onDraftChange, onSend, canPrompt, offline, running } = props
  const [sending, setSending] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const fileInput = useRef<HTMLInputElement>(null)
  const input = useRef<ChatComposerInputHandle>(null)
  const inputBox = useRef<HTMLDivElement>(null)
  const onInputGrow = useRef(props.onInputGrow)
  onInputGrow.current = props.onInputGrow
  const watchesGrowth = !!props.onInputGrow
  // The field sizes itself to its text (Astryx: 22 px a line, up to its own max height, then it
  // scrolls); measured against its resting height, the `min-height` this package gives it.
  useEffect(() => {
    const box = inputBox.current
    if (!box || !watchesGrowth || typeof ResizeObserver === 'undefined') return
    const rest = parseFloat(getComputedStyle(box).minHeight) || 0
    const observer = new ResizeObserver(() => onInputGrow.current?.(Math.max(0, box.offsetHeight - rest)))
    observer.observe(box)
    return () => observer.disconnect()
  }, [watchesGrowth])
  useEffect(() => keepLineBreaks(inputBox.current), [])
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

  const send = useCallback(
    (text: string) => {
      // The box is emptied right after this returns; a refused send puts it back.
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
  // Enter in the field and the send button both end here: the trimmed text goes out, the box empties.
  const submit = (value: string) => {
    const text = value.trim()
    if (!text || !canPrompt) return
    send(text)
    onDraftChange('')
  }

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
  // A click on the card's empty space goes to the text, as it would in one big field.
  const focusText = (e: MouseEvent) => {
    if ((e.target as HTMLElement).closest('button, a, input, [role="combobox"], [role="listbox"], [role="option"], [contenteditable="true"]')) return
    input.current?.focus()
  }

  const chips = props.attachments ?? []
  const status = error ? { type: 'error' as const, message: error } : props.status

  return (
    <div className="aui-composer-wrap">
      <div className="aui-composer" data-drag-over={dragOver > 0 || undefined} data-disabled={!canPrompt || undefined} onPaste={onPaste} onClick={focusText} {...dropHandlers}>
        {chips.length ? (
          <div className="aui-chips" role="group" aria-label={t('chat.attachments')}>
            {chips.map((c) => (
              <AttachmentChip key={c.key} chip={c} onRemove={props.onRemoveAttachment} />
            ))}
          </div>
        ) : null}
        <ChatComposerInput
          className="aui-composer-input"
          ref={inputBox}
          handleRef={input}
          value={draft}
          onChange={(v) => {
            if (error) setError(null)
            onDraftChange(v)
          }}
          onSubmit={submit}
          onKeyDown={blockEnter}
          placeholder={props.placeholder ?? t('chat.placeholder')}
          isDisabled={!canPrompt}
        />
        <div className="aui-composer-bar">
          {props.canAttach ? (
            <>
              <IconButton label={t('chat.attach')} tooltip={t('chat.attach')} icon={<Icon icon={PlusIcon} />} size="sm" variant="ghost" style={{ width: 'var(--size-element-sm)', height: 'var(--size-element-sm)' }} isDisabled={!canPrompt} onClick={() => fileInput.current?.click()} />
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
          ) : null}
          {props.pickers}
          <span className="aui-workslot">{props.workIndicator}</span>
          <ChatSendButton isStopShown={stopMode} isDisabled={!canSend} onSend={() => submit(draft)} onStop={props.onInterrupt} />
        </div>
      </div>
      {status ? (
        <div className="aui-composer-status" data-type={status.type} role={status.type === 'error' ? 'alert' : 'status'}>
          {status.message}
        </div>
      ) : null}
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
