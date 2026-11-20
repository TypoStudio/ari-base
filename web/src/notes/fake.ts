// What the in-memory agent (`@ari/agent-ui/fake`) does in a turn about notes, for the `--mode fake`
// build and the tests: asked to leave a note ("메모 남겨 줘", "add a note"), it calls add_note behind
// the permission prompt; otherwise it says what it can do.
import type { FakeTurn } from '@ari/agent-ui/fake'

const wantsNote = (text: string) => /note|메모|저장|save|add|추가/i.test(text)

export function notesReply(lang: 'ko' | 'en' = 'ko') {
  const ko = lang === 'ko'
  return async (turn: FakeTurn) => {
    const about = turn.context?.title
    if (wantsNote(turn.text)) {
      await turn.say(ko ? '좋습니다. 이어서 할 일을 메모로 남기겠습니다.' : "Sure. I'll leave a follow-up note.")
      const title = about ? (ko ? `후속: ${about}` : `Follow-up: ${about}`) : ko ? '새 메모' : 'New note'
      const body = ko ? '대화 중에 에이전트가 남긴 메모입니다.' : 'Left by the agent during a conversation.'
      const saved = !turn.stopped() && (await turn.call('add_note', { title, body }))
      if (!turn.stopped()) await turn.say(saved ? (ko ? '메모를 저장했습니다.' : 'The note is saved.') : ko ? '메모는 저장하지 않았습니다.' : 'I did not save the note.')
    } else {
      await turn.say(
        about
          ? ko
            ? `"${about}" 메모에 대해 말씀하셨습니다. 메모를 하나 남겨 드릴까요? "메모 남겨 줘"라고 해 주세요.`
            : `You asked about the note "${about}". Shall I leave a note? Say "add a note".`
          : ko
            ? '네, 듣고 있습니다.'
            : "Yes, I'm listening.",
      )
    }
  }
}

/** The two finished conversations the fake build starts with: about notes, as they were. */
export const notesSeed = (lang: 'ko' | 'en' = 'ko') => [
  { kind: 'note', id: '1', title: lang === 'ko' ? '이번 주 할 일 정리' : 'This week, sorted' },
  { kind: 'note', id: '2', title: lang === 'ko' ? '회의록 다듬기' : 'Meeting notes, tidied' },
]
