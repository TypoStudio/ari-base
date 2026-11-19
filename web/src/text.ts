// This app's own words, Korean and English. The language is @ari/agent-ui's (AgentUiI18nProvider),
// so the conversation screens and these pages always agree.
import { useLang, type Lang } from '@ari/agent-ui'

const ko = {
  'nav.dashboard': '대시보드',
  'nav.sessions': '대화',
  'dashboard.title': '대시보드',
  'tiles.needsReply': '응답 필요',
  'tiles.running': '실행 중',
  'tiles.endedToday': '오늘 끝남',
  'runners.title': '에이전트',
  'runners.recheck': '다시 확인',
  'runners.settings': '설정 열기',
  'runners.none': '등록된 에이전트가 없습니다. 앱 설정에서 AI 에이전트를 추가하십시오.',
  'runners.state.probing': '확인 중',
  'runners.state.ready': '사용 가능',
  'runners.state.missing': '찾을 수 없음',
  'runners.state.error': '오류',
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
  'sessions.title': '대화',
  'sessions.filter': '보기',
  'sessions.all': '모두',
  'session.back': '대화 목록',
  'session.notFound': '이 대화를 찾을 수 없습니다',
  'session.notFoundHint': '끝났거나 다른 창에서 지워졌을 수 있습니다.',
  'action.failed': '작업을 마치지 못했습니다',
  'outside.title': '앱에서 여십시오',
  'outside.body': '에이전트와 대화하고 등록된 에이전트를 보려면 {product} 앱의 창에서 이 페이지를 여십시오. 일반 브라우저에서는 이 컴퓨터의 에이전트에 닿을 수 없습니다.',
  'notFound.title': '없는 페이지입니다',
  'notFound.home': '대시보드로',
}

const en: Record<keyof typeof ko, string> = {
  'nav.dashboard': 'Dashboard',
  'nav.sessions': 'Conversations',
  'dashboard.title': 'Dashboard',
  'tiles.needsReply': 'Needs reply',
  'tiles.running': 'Running',
  'tiles.endedToday': 'Finished today',
  'runners.title': 'Runners',
  'runners.recheck': 'Check again',
  'runners.settings': 'Open settings',
  'runners.none': 'No runners registered. Add an AI agent in the app settings.',
  'runners.state.probing': 'Checking',
  'runners.state.ready': 'Ready',
  'runners.state.missing': 'Not found',
  'runners.state.error': 'Error',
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
  'sessions.title': 'Conversations',
  'sessions.filter': 'Show',
  'sessions.all': 'All',
  'session.back': 'Conversations',
  'session.notFound': 'This conversation is not here',
  'session.notFoundHint': 'It may have ended, or been deleted in another window.',
  'action.failed': 'That did not finish',
  'outside.title': 'Open this in the app',
  'outside.body': 'To talk to an agent and see the runners, open this page in a window of the {product} app. An ordinary browser cannot reach the agents on this computer.',
  'notFound.title': 'No such page',
  'notFound.home': 'To the dashboard',
}

export type TextKey = keyof typeof ko
const DICTS: Record<Lang, Record<TextKey, string>> = { ko, en }

export const browserLang = (): Lang => (navigator.language.toLowerCase().startsWith('ko') ? 'ko' : 'en')

export function useText() {
  const dict = DICTS[useLang()]
  return (key: TextKey, vars: Record<string, string> = {}) => dict[key].replace(/\{(\w+)\}/g, (m, k: string) => vars[k] ?? m)
}
