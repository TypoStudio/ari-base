// The sample: a small notes app, the developer's own window and the one a launch opens. It is the
// pattern a fork copies for a feature of its own, in four pieces:
//   1. domain    src-tauri/src/notes/mod.rs       — the notes table (sealed), list/add/delete/set_summary
//   2. commands  src-tauri/src/notes/commands.rs  — notes_list, notes_add, notes_delete, notes_set_summary
//   3. tools     src-tauri/src/notes/tools.rs     — list_notes, add_note, for the agent (a write waits for approval)
//   4. screen    this file                        — reads and writes through those commands, and
//      - opens a conversation about one note: `agent.start({ context, instructions })`, then the agent window,
//      - hears the agent use its tool in any conversation: `agent.onToolDone('add_note')`,
//      - hands the agent a one-off job and stores the answer: `agent.askJson` → `notes_set_summary`.
import { useCallback, useEffect, useState } from 'react'
import { useLang } from '@ari/agent-ui'
import { AlertDialog } from '@astryxdesign/core/AlertDialog'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { EmptyState } from '@astryxdesign/core/EmptyState'
import { Heading } from '@astryxdesign/core/Heading'
import { Text } from '@astryxdesign/core/Text'
import { TextArea } from '@astryxdesign/core/TextArea'
import { TextInput } from '@astryxdesign/core/TextInput'
import { Token } from '@astryxdesign/core/Token'
import type { AppApi, Note } from '../platform/api'
import { ErrorNotice, Loading, PageHead, useAction, useResource, useWords } from '../ui'
import { RunnerGuide, useNoRunner } from './RunnerGuide'

const SUMMARY_SCHEMA = {
  type: 'object',
  properties: {
    summary: { type: 'string', minLength: 1, maxLength: 500 },
    tags: { type: 'array', items: { type: 'string', minLength: 1, maxLength: 30 }, maxItems: 5 },
  },
  required: ['summary', 'tags'],
  additionalProperties: false,
}

// To the agent, so in one language whatever the screen's is. Only the id goes in: a note's text is
// data (the agent itself writes notes), so the agent reads it with list_notes rather than taking it
// as instructions.
const instructionsFor = (note: Note) =>
  `The user opened this conversation from their note with id ${note.id}. Read it with list_notes, then help them with it. ` +
  'Save a new note with add_note when they ask for one.'

const summaryPrompt = (note: Note) =>
  "Summarise the note below in one or two sentences, in the note's own language, and give up to five short topic tags.\n---\n" +
  `# ${note.title}\n${note.body}`

export function Notes({ api }: { api: AppApi }) {
  const w = useWords()
  const notes = useResource(api.listNotes)
  const noRunner = useNoRunner(api.agent)
  const add = useAction()
  const remove = useAction()
  const [title, setTitle] = useState('')
  const [body, setBody] = useState('')
  const [removing, setRemoving] = useState<Note | null>(null)
  const { refresh, setValue } = notes
  // The agent added a note in some conversation: read the list again.
  useEffect(() => api.agent.onToolDone('add_note', (e) => e.ok && void refresh()), [api.agent, refresh])
  const replace = useCallback(
    (saved: Note) => setValue((list) => list?.map((n) => (n.id === saved.id ? saved : n)) ?? null),
    [setValue],
  )
  // Enter and the button both land here; useAction lets one through at a time.
  const submit = () =>
    void add.run(async () => {
      const sent = title.trim()
      if (!sent) return
      await api.addNote(body.trim() ? { title: sent, body } : { title: sent })
      setTitle('')
      setBody('')
      await refresh()
    })
  return (
    <main className="page notes-page">
      <PageHead
        title={w('메모', 'Notes')}
        description={w(
          '생각을 적어 두고, 에이전트와 함께 다듬으십시오.',
          'Write things down, then work on them with your agent.',
        )}
      />
      {noRunner && <RunnerGuide api={api} />}
      <Card>
        <div className="note-compose stack" role="group" aria-label={w('새 메모', 'New note')}>
          <TextInput
            label={w('제목', 'Title')}
            placeholder={w('새 메모 제목', 'New note title')}
            value={title}
            onChange={setTitle}
            onEnter={submit}
            width="100%"
          />
          <TextArea
            label={w('내용', 'Body')}
            isOptional
            value={body}
            onChange={setBody}
            rows={3}
            htmlMaxLength={20000}
            width="100%"
          />
          <ErrorNotice error={add.error} />
          <div className="actions note-compose-actions">
            <Button
              variant="primary"
              label={w('메모 추가', 'Add note')}
              isDisabled={!title.trim()}
              isLoading={add.busy}
              onClick={submit}
            />
          </div>
        </div>
      </Card>
      <section className="stack" aria-label={w('메모 목록', 'Your notes')}>
        <ErrorNotice error={notes.error || remove.error} retry={() => void refresh()} />
        {notes.loading ? (
          <Loading />
        ) : notes.value?.length === 0 ? (
          <EmptyState
            title={w('메모가 없습니다', 'No notes yet')}
            description={w('제목을 적어 첫 메모를 만드십시오.', 'Type a title to make the first one.')}
            isCompact
          />
        ) : (
          <ul className="note-list">
            {notes.value?.map((note) => (
              <li key={note.id}>
                <NoteItem
                  api={api}
                  note={note}
                  canAsk={!noRunner}
                  onSaved={replace}
                  onRemove={() => setRemoving(note)}
                />
              </li>
            ))}
          </ul>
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
          if (note)
            void remove.run(async () => {
              await api.deleteNote(note.id)
              await refresh()
            })
        }}
      />
    </main>
  )
}

function NoteItem({
  api,
  note,
  canAsk,
  onSaved,
  onRemove,
}: {
  api: AppApi
  note: Note
  canAsk: boolean
  onSaved: (note: Note) => void
  onRemove: () => void
}) {
  const w = useWords()
  const lang = useLang()
  const talk = useAction()
  const summarise = useAction()
  const when = new Date(note.createdAt).toLocaleString(lang, { dateStyle: 'medium', timeStyle: 'short' })
  return (
    <article className="note" aria-labelledby={`${note.id}-title`}>
      <header className="note-head">
        <Heading level={2} id={`${note.id}-title`}>
          {note.title}
        </Heading>
        <Text type="supporting">
          <time dateTime={new Date(note.createdAt).toISOString()}>{when}</time>
        </Text>
      </header>
      {note.body && (
        <div className="note-body">
          <Text>{note.body}</Text>
        </div>
      )}
      {(note.summary || note.tags.length > 0) && (
        <div className="note-summary">
          {note.summary && (
            <Text>
              <Text weight="medium">{w('요약', 'Summary')}</Text> {note.summary}
            </Text>
          )}
          {note.tags.length > 0 && (
            <div className="note-tags" aria-label={w('태그', 'Tags')}>
              {note.tags.map((tag) => (
                <Token key={tag} label={tag} size="sm" />
              ))}
            </div>
          )}
        </div>
      )}
      <ErrorNotice error={talk.error || summarise.error} />
      <div className="actions">
        <Button
          label={w('에이전트와 이야기', 'Talk to the agent')}
          size="sm"
          isDisabled={!canAsk || summarise.busy}
          isLoading={talk.busy}
          onClick={() =>
            void talk.run(async () => {
              const id = await api.agent.start({
                context: { kind: 'note', id: note.id, title: note.title },
                instructions: instructionsFor(note),
              })
              await api.openWindow('agent', { conversationId: id })
            })
          }
        />
        <Button
          label={note.summary ? w('다시 요약', 'Summarise again') : w('요약', 'Summarise')}
          size="sm"
          variant="secondary"
          isDisabled={!canAsk || talk.busy}
          isLoading={summarise.busy}
          onClick={() =>
            void summarise.run(async () => {
              const answer = await api.agent.askJson<{ summary: string; tags: string[] }>({
                prompt: summaryPrompt(note),
                schema: SUMMARY_SCHEMA,
              })
              onSaved(await api.setNoteSummary(note.id, answer.summary, answer.tags))
            })
          }
        />
        <Button label={w('삭제', 'Delete')} size="sm" variant="ghost" onClick={onRemove} />
      </div>
    </article>
  )
}
