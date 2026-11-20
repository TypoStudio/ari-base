// The notes card's words, Korean and English, on top of the base's (it says 'action.failed' too).
import { baseText, textHook } from '../base/text'

const notesKo = {
  'notes.title': '메모',
  'notes.newTitle': '새 메모 제목',
  'notes.add': '추가',
  'notes.empty': '메모가 없습니다',
  'notes.emptyHint': '제목을 적어 첫 메모를 만드십시오.',
  'notes.talk': '에이전트와 이야기',
  'notes.summarise': '요약',
  'notes.summary': '요약',
  'notes.loadFailed': '메모를 불러오지 못했습니다',
  'notes.unauthorized': '이 서버는 앱 창에서만 메모를 보여 줍니다.',
}

const notesEn: Record<keyof typeof notesKo, string> = {
  'notes.title': 'Notes',
  'notes.newTitle': 'New note title',
  'notes.add': 'Add',
  'notes.empty': 'No notes yet',
  'notes.emptyHint': 'Type a title to make the first one.',
  'notes.talk': 'Talk to the agent',
  'notes.summarise': 'Summarise',
  'notes.summary': 'Summary',
  'notes.loadFailed': 'Could not load the notes',
  'notes.unauthorized': 'This server shows notes in an app window only.',
}

const ko = { ...baseText.ko, ...notesKo }
export type NotesTextKey = keyof typeof ko
export const useNotesText = textHook<NotesTextKey>({ ko, en: { ...baseText.en, ...notesEn } })
