// The sample: a small notes app, the developer's own window and the one a launch opens. It is the
// pattern a fork copies for a feature of its own, in four pieces:
//   1. domain    src-tauri/src/notes/mod.rs       — the notes table (sealed), list/search/get/add/update/delete
//   2. commands  src-tauri/src/notes/commands.rs  — notes_list, notes_get, notes_add, notes_update, notes_delete
//   3. tools     src-tauri/src/notes/tools.rs     — the agent's list/search/read/add/update (writes wait for approval)
//   4. screen    this file (and ./notes/)          — the list and search on the left, the open note on the right
// It is the app's own screen: nothing of the agent is here. The agent works on notes from the
// conversation window through the tools; when it changes one, the app tells this page
// (`app-notes-changed`) and the list is read again.
import { useCallback, useEffect, useRef, useState } from 'react'
import { AlertDialog } from '@astryxdesign/core/AlertDialog'
import { Button } from '@astryxdesign/core/Button'
import { EmptyState } from '@astryxdesign/core/EmptyState'
import { Text } from '@astryxdesign/core/Text'
import { TextInput } from '@astryxdesign/core/TextInput'
import type { AppApi, Note, NoteSummary } from '../platform/api'
import { ErrorNotice, Loading, useAction, useLang, useResource, useWords } from '../ui'
import { MarkdownEditor } from './notes/MarkdownEditor'
import { useDraft, type SaveState } from './notes/useDraft'

export function Notes({ api }: { api: AppApi }) {
  const w = useWords()
  const [query, setQuery] = useState('')
  const [searched, setSearched] = useState('')
  const list = useResource(useCallback(() => api.listNotes(searched), [api, searched]))
  const action = useAction()
  const [removing, setRemoving] = useState<Note | null>(null)
  const titleField = useRef<HTMLInputElement>(null)
  const { refresh } = list
  const draft = useDraft(api, () => void refresh())
  const { open } = draft

  // Searching waits for a pause in typing.
  useEffect(() => {
    const t = setTimeout(() => setSearched(query.trim()), 200)
    return () => clearTimeout(t)
  }, [query])

  // Something else (an agent's tool, another memo tab) changed the notes: read the list again, and
  // the open note too unless it has edits of its own here, which are kept and win at their next
  // write. A note that is gone (deleted in another tab) leaves the pane, so nothing is typed into
  // it that could not be stored.
  const draftRef = useRef(draft)
  draftRef.current = draft
  useEffect(() => {
    const changed = () => {
      void refresh()
      const d = draftRef.current
      if (d.note && !d.dirty())
        void api.getNote(d.note.id).then(d.replace, (e) => {
          const gone = /^not_found\b/.test(e instanceof Error ? e.message : String(e))
          if (gone && !draftRef.current.dirty()) void draftRef.current.open(null)
        })
    }
    window.addEventListener('app-notes-changed', changed)
    return () => window.removeEventListener('app-notes-changed', changed)
  }, [api, refresh])

  // The window's tab reads the open note's title: the page keeps it in `document.title`, and the
  // app puts that on the tab (macOS, where 새 메모 탭 opens memo windows side by side).
  const tabTitle = (draft.note && draft.title.trim()) || w('메모', 'Notes')
  useEffect(() => {
    document.title = tabTitle
  }, [tabTitle])

  // The first note opens by itself.
  const opened = useRef(false)
  useEffect(() => {
    const first = list.value?.[0]
    if (opened.current || !first) return
    opened.current = true
    void action.run(async () => open(await api.getNote(first.id)))
  }, [list.value, api, open, action])

  const select = (row: NoteSummary) => {
    if (row.id !== draft.note?.id) void action.run(async () => open(await api.getNote(row.id)))
  }
  const create = () =>
    void action.run(async () => {
      const note = await api.addNote({ title: w('제목 없음', 'Untitled') })
      setQuery('')
      setSearched('')
      await open(note)
      await refresh()
      titleField.current?.select()
    })
  const pin = (note: Note) =>
    void action.run(async () => {
      await draft.flush()
      draft.stored(await api.updateNote(note.id, { pinned: !note.pinned }))
      await refresh()
    })
  const remove = (note: Note) =>
    void action.run(async () => {
      await api.deleteNote(note.id)
      await open(null)
      opened.current = false
      await refresh()
    })

  const rows = list.value ?? []
  return (
    <main className="notes-app">
      <aside className="notes-pane" aria-label={w('메모 목록', 'Notes')}>
        <div className="notes-pane-head">
          <TextInput
            type="search"
            label={w('메모 검색', 'Search notes')}
            isLabelHidden
            placeholder={w('검색', 'Search')}
            value={query}
            onChange={setQuery}
            hasClear
            width="100%"
          />
          <Button label={w('새 메모', 'New note')} variant="primary" onClick={create} />
        </div>
        <ErrorNotice error={list.error} retry={() => void refresh()} />
        {list.loading ? (
          <Loading />
        ) : rows.length === 0 ? (
          searched ? (
            <EmptyState
              title={w('찾는 메모가 없습니다', 'No matching notes')}
              description={w(`“${searched}” 이(가) 든 메모가 없습니다.`, `No note contains “${searched}”.`)}
              isCompact
            />
          ) : (
            <EmptyState
              title={w('메모가 없습니다', 'No notes yet')}
              description={w('새 메모를 눌러 첫 메모를 만드십시오.', 'Press New note to write the first one.')}
              isCompact
            />
          )
        ) : (
          <ul className="notes-list">
            {rows.map((row) => (
              <li key={row.id}>
                <NoteRow row={row} active={row.id === draft.note?.id} onSelect={() => select(row)} />
              </li>
            ))}
          </ul>
        )}
      </aside>
      <section className="note-pane" aria-label={w('메모', 'Note')}>
        <ErrorNotice error={action.error || draft.error} />
        {draft.note ? (
          <>
            <header className="note-pane-head">
              <input
                ref={titleField}
                className="note-title"
                aria-label={w('제목', 'Title')}
                placeholder={w('제목', 'Title')}
                value={draft.title}
                maxLength={200}
                onChange={(e) => draft.setTitle(e.target.value)}
              />
              <div className="actions">
                <SaveStatus state={draft.state} />
                <Button
                  label={draft.note.pinned ? w('고정 해제', 'Unpin') : w('고정', 'Pin')}
                  size="sm"
                  variant="ghost"
                  onClick={() => draft.note && pin(draft.note)}
                />
                <Button
                  label={w('삭제', 'Delete')}
                  size="sm"
                  variant="ghost"
                  onClick={() => setRemoving(draft.note)}
                />
              </div>
            </header>
            <MarkdownEditor
              key={`${draft.note.id}:${draft.revision}`}
              label={w('내용', 'Body')}
              value={draft.body}
              onChange={draft.setBody}
            />
          </>
        ) : (
          <div className="note-pane-empty">
            <EmptyState
              title={rows.length ? w('메모를 고르십시오', 'Choose a note') : w('여기에 메모가 열립니다', 'Your note opens here')}
              description={w('왼쪽 목록에서 고르거나 새 메모를 만드십시오.', 'Pick one on the left, or make a new one.')}
            />
          </div>
        )}
      </section>
      <AlertDialog
        isOpen={removing !== null}
        onOpenChange={(o) => !o && setRemoving(null)}
        title={w('이 메모를 지우시겠습니까?', 'Delete this note?')}
        description={removing?.title ?? ''}
        actionLabel={w('삭제', 'Delete')}
        cancelLabel={w('취소', 'Cancel')}
        onAction={() => {
          const note = removing
          setRemoving(null)
          if (note) remove(note)
        }}
      />
    </main>
  )
}

function NoteRow({ row, active, onSelect }: { row: NoteSummary; active: boolean; onSelect: () => void }) {
  const w = useWords()
  const lang = useLang()
  const when = new Date(row.updatedAt)
  const today = when.toDateString() === new Date().toDateString()
  const label = when.toLocaleString(lang, today ? { timeStyle: 'short' } : { dateStyle: 'medium' })
  return (
    <button type="button" className="note-row" aria-current={active || undefined} onClick={onSelect}>
      <span className="note-row-title">
        {row.pinned && <PinMark label={w('고정됨', 'Pinned')} />}
        <Text weight="medium">{row.title}</Text>
      </span>
      <span className="note-row-meta">
        <Text type="supporting" size="sm">
          <time dateTime={when.toISOString()}>{label}</time>
        </Text>
        {row.excerpt && (
          <Text type="supporting" size="sm">
            {row.excerpt}
          </Text>
        )}
      </span>
    </button>
  )
}

function PinMark({ label }: { label: string }) {
  return (
    <svg className="pin-mark" viewBox="0 0 16 16" width="12" height="12" role="img" aria-label={label}>
      <path fill="currentColor" d="M10.5 1.5 14.5 5.5 12.6 6.2 9.8 9 10 12.3 8.9 13.4 6.3 10.8 2.6 14.5 1.5 13.4 5.2 9.7 2.6 7.1 3.7 6 7 6.2 9.8 3.4z" />
    </svg>
  )
}

function SaveStatus({ state }: { state: SaveState }) {
  const w = useWords()
  const text = {
    saved: w('저장됨', 'Saved'),
    pending: w('저장 대기', 'Edited'),
    saving: w('저장 중…', 'Saving…'),
    failed: w('저장하지 못함', 'Not saved'),
  }[state]
  return (
    <span className="save-status" role="status" data-state={state}>
      <Text type="supporting" size="sm">
        {text}
      </Text>
    </span>
  )
}
