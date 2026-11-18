// A long assistant answer for the streaming demo: prose, lists, code fences and a table, so a
// streamed code block re-mounting (the WebKit follow case from P0) happens many times.
import type { Lang } from '../src'

export function longAnswer(lang: Lang, sections = 8): string {
  const out: string[] = []
  for (let i = 1; i <= sections; i++) {
    out.push(
      lang === 'ko'
        ? `## ${i}. ${i}번째 확인\n\n조합 입력을 처리하는 곳을 하나씩 살펴봅니다. 스트리밍 중에는 화면이 아래로 따라가야 하고, **위로 스크롤하면 멈춰야** 합니다. \`isComposing\` 과 \`keyCode 229\` 를 함께 봅니다.\n\n- 입력창 ${i}: Enter 를 거르는지\n- 조합이 끝난 뒤의 Enter 는 보내는지\n- Shift+Enter 는 줄을 바꾸는지\n`
        : `## ${i}. Check ${i}\n\nGo through each place that handles composed input. While this streams the view should follow, and **stop when you scroll up**. Check \`isComposing\` and \`keyCode 229\` together.\n\n- Input ${i}: is Enter filtered?\n- Does Enter after composition send?\n- Does Shift+Enter break the line?\n`,
    )
    out.push(
      '```ts\n' +
        `// step ${i}\nexport function onEnter${i}(e: KeyboardEvent, send: () => void) {\n  if (e.key !== 'Enter' || e.shiftKey) return\n  if (e.isComposing || e.keyCode === 229) return // committing a composition\n  e.preventDefault()\n  send()\n}\n` +
        Array.from({ length: 8 }, (_, k) => `// line ${k + 1}: ${'─'.repeat(10 + k)}`).join('\n') +
        '\n```\n',
    )
    out.push(lang === 'ko' ? `| 경우 | 기대 |\n|---|---|\n| 조합 중 Enter | 무시 |\n| 조합 뒤 Enter | 보냄 (${i}) |\n` : `| Case | Expected |\n|---|---|\n| Enter while composing | ignored |\n| Enter after composing | sends (${i}) |\n`)
  }
  return out.join('\n')
}
