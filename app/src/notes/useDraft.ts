// The open note's draft and its autosave. Edits are kept here and written after a short pause, one
// write at a time; switching notes, hiding the window and leaving the page write what is pending
// first, so nothing typed is lost to a switch or a close.
import { useCallback, useEffect, useRef, useState } from 'react'
import type { AppApi } from '../base/platform/api'
import type { Note, NotePatch } from './api'

/** How long typing has to pause before a write. */
export const SAVE_AFTER_MS = 500

export type SaveState = 'saved' | 'pending' | 'saving' | 'failed'

export function useDraft(api: AppApi, onSaved: (note: Note) => void) {
  const [note, setNote] = useState<Note | null>(null)
  const [title, setTitle] = useState('')
  const [body, setBody] = useState('')
  const [state, setState] = useState<SaveState>('saved')
  const [error, setError] = useState<unknown>(null)
  // Counts the times the body was replaced from outside: the editor is made again from the new text.
  const [revision, setRevision] = useState(0)
  // What is on screen and what the store has, read by the writes without waiting for a render.
  const live = useRef({ note: null as Note | null, title: '', body: '' })
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined)
  const writing = useRef<Promise<void>>(Promise.resolve())
  // Why the last write did not happen, until one does.
  const failed = useRef<unknown>(null)
  const saved = useRef(onSaved)
  saved.current = onSaved

  /** The fields that differ from the stored note. A blank title is not written: the store refuses it. */
  const patch = (): NotePatch | null => {
    const { note, title, body } = live.current
    if (!note) return null
    const change: NotePatch = {}
    if (title.trim() && title !== note.title) change.title = title
    if (body !== note.body) change.body = body
    return Object.keys(change).length ? change : null
  }

  /** Writes what is pending, after any write already under way. */
  const flush = useCallback((): Promise<void> => {
    clearTimeout(timer.current)
    writing.current = writing.current.then(async () => {
      const change = patch()
      const id = live.current.note?.id
      if (!change || !id) return
      setState('saving')
      try {
        const stored = await api.updateNote(id, change)
        if (live.current.note?.id === id) live.current.note = stored
        setNote((n) => (n?.id === id ? stored : n))
        failed.current = null
        setError(null)
        setState(patch() ? 'pending' : 'saved')
        saved.current(stored)
      } catch (e) {
        failed.current = e
        setError(e)
        setState('failed')
      }
    })
    return writing.current
  }, [api])

  const edit = (field: 'title' | 'body', value: string) => {
    live.current[field] = value
    ;(field === 'title' ? setTitle : setBody)(value)
    setState('pending')
    clearTimeout(timer.current)
    timer.current = setTimeout(() => void flush(), SAVE_AFTER_MS)
  }

  /** Shows `next` (or nothing), after writing what is pending for the one on screen. */
  const open = useCallback(
    async (next: Note | null) => {
      await flush()
      live.current = { note: next, title: next?.title ?? '', body: next?.body ?? '' }
      setNote(next)
      setTitle(live.current.title)
      setBody(live.current.body)
      setState('saved')
      setError(null)
    },
    [flush],
  )

  // Hiding or closing the window, or leaving the page: write now rather than after the pause.
  useEffect(() => {
    const now = () => void flush()
    const hidden = () => document.visibilityState === 'hidden' && now()
    window.addEventListener('blur', now)
    window.addEventListener('pagehide', now)
    document.addEventListener('visibilitychange', hidden)
    return () => {
      window.removeEventListener('blur', now)
      window.removeEventListener('pagehide', now)
      document.removeEventListener('visibilitychange', hidden)
      void flush()
    }
  }, [flush])

  return {
    note,
    title,
    body,
    revision,
    state,
    error,
    /** Whether there are edits the store does not have yet. */
    dirty: () => patch() !== null,
    setTitle: (v: string) => edit('title', v),
    setBody: (v: string) => edit('body', v),
    open,
    flush,
    /** As `flush`, for one who goes on only if the store has it (the agent reads the note there): rejects when the write failed. */
    save: useCallback(async () => {
      await flush()
      if (failed.current) throw failed.current
    }, [flush]),
    /**
     * The stored note changed without an edit here (a tool call): take it as it is — unless another
     * note is open by now, or something was typed while it was being read; those edits are kept.
     */
    replace: (stored: Note) => {
      if (live.current.note?.id !== stored.id || patch()) return
      if (stored.body !== live.current.body) setRevision((n) => n + 1)
      live.current = { note: stored, title: stored.title, body: stored.body }
      setNote(stored)
      setTitle(stored.title)
      setBody(stored.body)
    },
    /** The store's note after a change that is not an edit (a pin): the text on screen stays. */
    stored: (stored: Note) => {
      if (live.current.note?.id !== stored.id) return
      live.current.note = stored
      setNote(stored)
    },
  }
}
