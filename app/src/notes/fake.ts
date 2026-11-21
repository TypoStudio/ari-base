// The memo sample's in-memory side, for its tests and the gallery: the notes store with the same
// rules as the app's, the tools as the app's tool host answers them, and the pretend agent's script
// over them — all on top of the base's fake (`createFakeApi`), which this hands its part of the agent.
import type { FakeTurn } from '@ari/agent-ui/fake'
import { createFakeApi, type FakeState } from '../base/platform/fake'
import type { Note, NotePatch, NotesApi } from './api'

const wantsNote = (text: string) => /note|메모|저장|save|add|추가/i.test(text)
const wantsEdit = (text: string) => /고쳐|고치|수정|바꿔|다듬|rewrite|revise|fix|edit|change/i.test(text)

export function createFakeNotes(options: { lang?: 'ko' | 'en'; state?: FakeState; stepMs?: number } = {}) {
  const ko = options.lang !== 'en'
  const state = options.state ?? 'ready'
  const copy = <T>(v: T): T => structuredClone(v)
  let serial = 0
  // The notes sample's store, with the same rules as `src-tauri/src/notes`: pinned first, then the
  // last edited; search over title and body, every word, any case.
  const minute = 60_000
  const now = Date.now()
  const seed = (id: string, title: string, body: string, ago: number, pinned = false): Note => ({
    id,
    title,
    body,
    pinned,
    fileMissing: false,
    createdAt: now - ago - 7 * minute,
    updatedAt: now - ago,
  })
  let notes: Note[] =
    state === 'empty'
      ? []
      : ko
        ? [
            seed('note_1', '장 볼 것', '- 우유\n- 달걀\n- 사과\n', 1440 * minute),
            seed('note_2', '다음 주 발표 준비', SAMPLE_TALK_KO, 5 * minute),
            seed('note_3', '읽을 책', '1. 『작별하지 않는다』\n2. *The Pragmatic Programmer*\n', 300 * minute, true),
            seed('note_4', '여행 계획', '## 부산\n\n- [x] 기차표\n- [ ] 숙소\n\n> 바다 보이는 곳이면 좋겠다.\n', 2880 * minute),
          ]
        : [
            seed('note_1', 'Groceries', '- Milk\n- Eggs\n- Apples\n', 1440 * minute),
            seed('note_2', 'Prepare next week’s talk', SAMPLE_TALK_EN, 5 * minute),
            seed('note_3', 'Reading list', '1. *The Pragmatic Programmer*\n2. _A Philosophy of Software Design_\n', 300 * minute, true),
            seed('note_4', 'Trip to Busan', '## Busan\n\n- [x] Train tickets\n- [ ] Hotel\n\n> Somewhere with a view of the sea.\n', 2880 * minute),
          ]
  const ordered = () => [...notes].sort((x, y) => Number(y.pinned) - Number(x.pinned) || y.updatedAt - x.updatedAt)
  // As the Rust excerpt: the Markdown's marks out, one line of text.
  const excerpt = (body: string) => {
    const text = body
      .split('\n')
      .map((l) => l.trim().replace(/^[#>*+\- ]+/, '').replace(/^\[[ xX]\] /, ''))
      .filter((l) => l && !l.startsWith('```') && !l.startsWith('~~~') && !l.startsWith('|'))
      .join(' ')
      .replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1')
      .replace(/[*`~[\]]/g, '')
      .split(/\s+/)
      .map((word) => word.replace(/^_+|_+$/g, ''))
      .join(' ')
    return [...text].length > 140 ? `${[...text].slice(0, 140).join('')}…` : text
  }
  const summaryOf = ({ body, ...rest }: Note) => ({ ...rest, excerpt: excerpt(body) })
  const valid = (title: string, body: string) => {
    if (!title.trim() || [...title].length > 200 || [...body].length > 100_000) throw new Error('invalid_note')
  }
  const findNote = (id: string) => {
    const note = notes.find((n) => n.id === id)
    if (!note) throw new Error('not_found')
    return note
  }
  const addNote = (input: { title?: unknown; body?: unknown }): Note => {
    const title = typeof input.title === 'string' ? input.title : ''
    const body = typeof input.body === 'string' ? input.body : ''
    valid(title, body)
    const at = Date.now()
    const note: Note = { id: `note_${++serial + 100}`, title, body, pinned: false, fileMissing: false, createdAt: at, updatedAt: at }
    notes = [note, ...notes]
    return note
  }
  const updateNote = (id: string, patch: NotePatch): Note => {
    const note = findNote(id)
    if (note.fileMissing && patch.body !== undefined) throw new Error('file_missing')
    const title = patch.title ?? note.title
    const body = patch.body ?? note.body
    valid(title, body)
    const edited = title !== note.title || body !== note.body
    Object.assign(note, { title, body, pinned: patch.pinned ?? note.pinned })
    if (edited) note.updatedAt = Math.max(Date.now(), note.updatedAt + 1)
    return note
  }
  // What a runner reaches through the app's tool host: the same store as the notes window.
  // An agent's tool changed the notes: the app tells the memo window, as Rust does (`app-notes-changed`).
  const tools: Record<string, (args: Record<string, unknown>) => Promise<unknown>> = {
    add_note: async (args) => {
      const id = addNote(args).id
      window.dispatchEvent(new Event('app-notes-changed'))
      return { id }
    },
    // As the app's own tools answer (`notes/tools.rs`): the note under `note`.
    read_note: async (args) => {
      const { chatId: _, workspaceKey: __, ...note } = findNote(String(args.id))
      if (note.fileMissing) throw new Error('file_missing')
      return { note: copy(note) }
    },
    update_note: async (args) => {
      const { chatId: _, workspaceKey: __, ...note } = copy(updateNote(String(args.id), { body: String(args.body) }))
      window.dispatchEvent(new Event('app-notes-changed'))
      return { note }
    },
  }

  /**
   * The note the conversation is about, rewritten: the line the user pointed at (the quote leading
   * their message) is set in bold, or a line is added at the end when there is none to find.
   */
  async function reviseNote(turn: FakeTurn, noteId: string) {
    const read = (await tools.read_note!({ id: noteId })) as { note?: { body?: unknown } }
    const body = typeof read.note?.body === 'string' ? read.note.body : ''
    const line = /^> (.+)$/m.exec(turn.text)?.[1]?.trim()
    const lines = body.split('\n')
    const at = line ? lines.findIndex((l) => l.includes(line)) : -1
    if (at >= 0) lines[at] = lines[at]!.replace(line!, `**${line}**`)
    else lines.push(ko ? '에이전트가 더한 줄입니다.' : 'A line the agent added.')
    return turn.call('update_note', { id: noteId, body: lines.join('\n') })
  }
  // The pretend agent's turn: in a conversation about a note it rewrites the note when asked to, and
  // anywhere it leaves a follow-up note when asked to; each write waits for the permission prompt.
  const reply = async (turn: FakeTurn) => {
    const { text, context } = turn
    const about = context?.title
    if (context?.kind === 'note' && wantsEdit(text)) {
      await turn.say(ko ? '메모를 읽고 고치겠습니다.' : "I'll read the note and change it.")
      const saved = !turn.stopped() && (await reviseNote(turn, context.id))
      if (!turn.stopped()) await turn.say(saved ? (ko ? '메모를 고쳤습니다.' : 'The note is changed.') : ko ? '메모는 고치지 않았습니다.' : 'I did not change the note.')
    } else if (wantsNote(text)) {
      await turn.say(ko ? '좋습니다. 이어서 할 일을 메모로 남기겠습니다.' : "Sure. I'll leave a follow-up note.")
      const title = about ? (ko ? `후속: ${about}` : `Follow-up: ${about}`) : ko ? '새 메모' : 'New note'
      const saved =
        !turn.stopped() &&
        (await turn.call('add_note', { title, body: ko ? '대화 중에 에이전트가 남긴 메모입니다.' : 'Left by the agent during a conversation.' }))
      if (!turn.stopped()) await turn.say(saved ? (ko ? '메모를 저장했습니다.' : 'The note is saved.') : ko ? '메모는 저장하지 않았습니다.' : 'I did not save the note.')
    } else {
      await turn.say(about ? (ko ? `"${about}" 메모에 대해 말씀하셨습니다. 메모를 하나 남겨 드릴까요? "메모 남겨 줘"라고 해 주세요.` : `You asked about the note "${about}". Shall I leave a note? Say "add a note".`) : ko ? '네, 듣고 있습니다.' : "Yes, I'm listening.")
    }
  }
  const fake = createFakeApi({
    ...options,
    agent: {
      tools,
      reply,
      seed: [
        { kind: 'note', id: '1', title: ko ? '이번 주 할 일 정리' : 'This week, sorted' },
        { kind: 'note', id: '2', title: ko ? '회의록 다듬기' : 'Meeting notes, tidied' },
      ],
    },
  })
  const { record, check } = fake
  const notesApi: NotesApi = {
    listNotes: async (query) => {
      check()
      const words = (query ?? '').toLowerCase().split(/\s+/).filter(Boolean)
      const hit = (n: Note) => words.every((w) => n.title.toLowerCase().includes(w) || n.body.toLowerCase().includes(w))
      record('listNotes', query)
      return copy(ordered().filter(hit).map(summaryOf))
    },
    getNote: async (id) => {
      check()
      return copy(findNote(id))
    },
    addNote: async (input) => {
      check()
      return copy(addNote(input))
    },
    updateNote: async (id, patch) => {
      check()
      const note = updateNote(id, patch)
      record('updateNote', { id, ...patch })
      return copy(note)
    },
    restoreNote: async (id, body) => {
      const note = findNote(id)
      if (!note.fileMissing) throw new Error('file_exists')
      valid(note.title, body)
      note.body = body
      note.fileMissing = false
      note.updatedAt = Date.now()
      record('restoreNote', { id, body })
      return copy(note)
    },
    setNoteChat: async (id, chatId, replace) => {
      check()
      const note = findNote(id)
      // The first id stays, as in the app's store, unless the screen replaces it.
      if (replace) note.chatId = chatId
      else note.chatId ??= chatId
      record('setNoteChat', replace ? { id, chatId, replace } : { id, chatId })
      return copy(note)
    },
    deleteNote: async (id) => {
      const before = notes.length
      notes = notes.filter((n) => n.id !== id)
      record('deleteNote', id)
      return notes.length < before
    },
  }
  fake.api.subjectChat = async (subject, update) => {
    if (subject.kind !== 'note') throw new Error('subject_unsupported')
    const note = findNote(subject.id)
    if (update) {
      if (note.chatId !== update.expectedChatId) throw new Error('subject_chat_changed')
      await notesApi.setNoteChat(note.id, update.chatId, !!note.chatId)
      note.workspaceKey = update.workspaceKey
      window.dispatchEvent(new Event('app-notes-changed'))
    }
    return { chatId: note.chatId, title: note.title, workspaceKey: note.workspaceKey ?? `notes/${note.id}`, instructions: `Note ${note.id}` }
  }
  return { ...fake, notes: notesApi, removeFile: (id: string) => {
    const note = findNote(id)
    note.fileMissing = true
    note.body = ''
  } }
}

const SAMPLE_TALK_EN = `# Next week’s talk

Ten slides, one demo, **time for questions**.

## Outline

1. Why a desktop app
2. What the app owns
   - its data, sealed
   - its own windows
3. Demo

- [x] Book the room
- [ ] Rehearse the demo

| Part | Minutes |
|:-----|-------:|
| Talk | 20 |
| Q&A  | 10 |

\`\`\`ts
const minutes = slides.length * 2
\`\`\`

See [the manual](https://example.com/manual) for the details.
`

const SAMPLE_TALK_KO = `# 다음 주 발표

슬라이드 열 장, 데모 하나, **질문 받을 시간**.

## 순서

1. 왜 데스크톱 앱인가
2. 앱이 가진 것
   - 봉인된 데이터
   - 자기 창
3. 데모

- [x] 발표실 예약
- [ ] 데모 연습

| 순서 | 분 |
|:-----|---:|
| 발표 | 20 |
| 질문 | 10 |

\`\`\`ts
const minutes = slides.length * 2
\`\`\`

자세한 내용은 [설명서](https://example.com/manual)를 보십시오.
`
