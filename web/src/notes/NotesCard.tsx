// The example feature's card. The pattern for a new feature: a service + route + tool on the server,
// and one card here that
//   - reads and writes through REST (notesApi.ts),
//   - opens a conversation about one of its objects: `start({ context, instructions })`,
//   - hears the agent use its tool during any conversation: `onToolDone('add_note')` (F5),
//   - hands the agent a one-off job and stores the answer: `askJson` → `saveSummary` (F6).
import { useCallback, useEffect, useRef, useState } from 'react'
import { Banner } from '@astryxdesign/core/Banner'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { EmptyState } from '@astryxdesign/core/EmptyState'
import { Heading } from '@astryxdesign/core/Heading'
import { HStack } from '@astryxdesign/core/HStack'
import { Text } from '@astryxdesign/core/Text'
import { TextInput } from '@astryxdesign/core/TextInput'
import { Token } from '@astryxdesign/core/Token'
import { VStack } from '@astryxdesign/core/VStack'
import { ApiError } from '../base/api'
import { useAgent } from '../base/agent/AgentProvider'
import { navigate } from '../base/router'
import { addNote, listNotes, saveSummary, type Note, type NoteSummary } from './notesApi'
import { useNotesText, type NotesTextKey } from './text'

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

export function NotesCard() {
  const t = useNotesText()
  const agent = useAgent()
  const [notes, setNotes] = useState<Note[] | null>(null)
  const [error, setError] = useState<NotesTextKey | null>(null)
  const [title, setTitle] = useState('')
  const adding = useRef(false)
  const loads = useRef(0)

  // Only the latest load is shown: an older answer arriving late does not overwrite a newer list.
  const reload = useCallback(() => {
    const n = ++loads.current
    return listNotes().then(
      (list) => n === loads.current && (setNotes(list), setError(null)),
      (e) => n === loads.current && setError(e instanceof ApiError && e.status === 401 && !agent.inApp ? 'notes.unauthorized' : 'notes.loadFailed'),
    )
  }, [agent])
  useEffect(() => void reload(), [reload])
  // The agent added a note in some conversation: read the list again. A card that is not on screen
  // at the time reads it when it next mounts.
  useEffect(() => agent.onToolDone('add_note', (e) => e.ok && void reload()), [agent, reload])

  const failing =
    (action: () => Promise<unknown>) =>
    async (): Promise<void> => {
      setError(null)
      await action().catch(() => setError('action.failed'))
    }

  // Enter and the button both land here; one note per title, however fast they come.
  const add = failing(async () => {
    const sent = title.trim()
    if (!sent || adding.current) return
    adding.current = true
    try {
      await addNote({ title: sent })
      setTitle((now) => (now.trim() === sent ? '' : now))
      await reload()
    } finally {
      adding.current = false
    }
  })

  const talk = (note: Note) =>
    failing(async () => {
      const id = await agent.start({ context: { kind: 'note', id: String(note.id), title: note.title }, instructions: instructionsFor(note) })
      navigate(`/sessions/${encodeURIComponent(id)}`)
    })

  const summarise = (note: Note) =>
    failing(async () => {
      const answer = await agent.askJson<NoteSummary>({ prompt: summaryPrompt(note), schema: SUMMARY_SCHEMA })
      const saved = await saveSummary(note.id, answer)
      setNotes((list) => list?.map((n) => (n.id === saved.id ? saved : n)) ?? null)
    })

  return (
    <Card>
      <VStack gap={4}>
        <Heading level={2}>{t('notes.title')}</Heading>
        {error && <Banner status={error === 'notes.unauthorized' ? 'info' : 'error'} title={t(error)} collapsible={false} />}
        {notes && (
          <div className="web-add">
            <TextInput label={t('notes.newTitle')} isLabelHidden placeholder={t('notes.newTitle')} value={title} onChange={setTitle} onEnter={add} width="100%" />
            <Button label={t('notes.add')} variant="primary" clickAction={add} isDisabled={!title.trim()} />
          </div>
        )}
        {notes?.length === 0 && <EmptyState title={t('notes.empty')} description={t('notes.emptyHint')} isCompact />}
        {notes?.map((note) => (
          <article key={note.id} className="web-note" data-testid={`note-${note.id}`}>
            <VStack gap={1}>
              <Text weight="semibold">{note.title}</Text>
              {note.body && (
                <Text type="supporting" maxLines={2}>
                  {note.body}
                </Text>
              )}
              {note.summary && (
                <Text>
                  <Text weight="medium">{t('notes.summary')}</Text> {note.summary}
                </Text>
              )}
              {note.tags.length > 0 && (
                <HStack gap={1} wrap="wrap">
                  {note.tags.map((tag) => (
                    <Token key={tag} label={tag} size="sm" />
                  ))}
                </HStack>
              )}
            </VStack>
            {agent.inApp && (
              <HStack gap={2}>
                <Button label={t('notes.talk')} size="sm" clickAction={talk(note)} />
                <Button label={t('notes.summarise')} size="sm" clickAction={summarise(note)} />
              </HStack>
            )}
          </article>
        ))}
      </VStack>
    </Card>
  )
}
