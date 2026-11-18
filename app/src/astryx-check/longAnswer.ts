// A long, realistic assistant answer (Korean + English, code blocks, lists, tables) used to judge
// scroll and render performance while streaming. Deterministic so runs are comparable.

function section(i: number): string {
  const n = i + 1
  return `
## ${n}. 단계 ${n}: 세션 저장소 ${n}번째 점검

이 단계에서는 \`sessionStore\` 의 ${n}번째 경우를 살펴봅니다. 스트리밍 중에 메시지가 길어지면 화면이 따라 내려가야 하고,
사용자가 위로 스크롤하면 자동 스크롤이 멈춰야 합니다. This paragraph mixes English so that line breaking, *emphasis*,
**strong text**, \`inline code\` and [a link](https://example.com/${n}) are all exercised in the same block.

- 첫째, 상태를 읽습니다 — \`useSyncExternalStore\` 로 구독합니다.
- 둘째, 이벤트를 적용합니다:
  - \`turn.delta\` → 본문에 이어 붙이기
  - \`tool.start\` / \`tool.done\` → 도구 호출 줄 갱신
  - \`turn.end\` → 스트리밍 표시 끄기
- 셋째, 실패하면 다시 시도합니다 (최대 ${3 + (i % 3)}회).

1. Open the window and wait for \`ready\`.
2. Send the prompt; measure time to first token.
3. Scroll up while it streams — the view must **not** jump back down.

\`\`\`ts
// step ${n}
export function applyDelta${n}(state: SessionState, ev: TurnDelta): SessionState {
  const msg = state.messages.at(-1)
  if (!msg || msg.role !== 'assistant') {
    return { ...state, messages: [...state.messages, { role: 'assistant', text: ev.text, seq: ev.seq }] }
  }
  if (ev.seq <= msg.seq) return state // duplicate or out-of-order chunk
  const next = { ...msg, text: msg.text + ev.text, seq: ev.seq }
  return { ...state, messages: [...state.messages.slice(0, -1), next] }
}
\`\`\`

| 항목 | 기대값 | 비고 |
|---|---|---|
| 첫 토큰까지 | < ${200 + i * 10} ms | 로컬 러너 |
| 프레임 시간 p95 | < 20 ms | 스트리밍 중 |
| 한글 조합 | 깨지지 않음 | Enter 로 확정 |

> 참고: 블록 인용문도 섞어 둡니다. A quoted line in English, then 한국어 문장이 이어집니다.

\`\`\`rust
// step ${n}
fn on_event_${n}(win: &WebviewWindow, ev: &Envelope) -> Result<(), Error> {
    match ev.kind.as_str() {
        "turn.delta" => win.emit("agent://delta", &ev.payload)?,
        "turn.end" => win.emit("agent://end", &ev.payload)?,
        other => log::debug!("ignored event {other}"),
    }
    Ok(())
}
\`\`\`

${i % 2 === 0 ? `\`\`\`json
{ "v": 2, "type": "turn.delta", "session": "s-${n}", "seq": ${n * 17}, "text": "안녕하세요 ${n}" }
\`\`\`
` : `\`\`\`bash
yarn test:relay --filter step-${n} && cargo test -p ari-core -- --nocapture
\`\`\`
`}
`
}

/** `prose` drops fenced code blocks and tables, to tell their effect apart from plain text growth. */
export type AnswerContent = 'full' | 'prose'

const stripCodeAndTables = (md: string) =>
  md
    .replace(/```[\s\S]*?```\n?/g, '')
    .split('\n')
    .filter((l) => !l.startsWith('|'))
    .join('\n')

export function buildLongAnswer(minChars = 24000, content: AnswerContent = 'full'): string {
  let out = `# 긴 응답 시뮬레이션\n\n아래는 스크롤 성능을 보기 위한 긴 답변입니다. Each section has lists, a table and code blocks.\n`
  let i = 0
  while (out.length < minChars) out += content === 'prose' ? stripCodeAndTables(section(i++)) : section(i++)
  out += `\n---\n\n끝. Total sections: ${i}.\n`
  return out
}
