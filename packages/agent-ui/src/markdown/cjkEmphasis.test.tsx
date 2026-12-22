import { describe, expect, test } from 'vitest'
import { renderUi } from '../../test/render'
import { AgentMarkdown } from './AgentMarkdown'
import { withCjkEmphasis } from './cjkEmphasis'

const J = '&#8288;'

describe('withCjkEmphasis', () => {
  test('a run that closes with punctuation inside and a CJK letter outside is made a closer', () => {
    expect(withCjkEmphasis("제가 **'오케스트레이터(Orchestrator)'**가 되어 10개의 **'계산 에이전트(Worker Agents)'**에게")).toBe(
      `제가 **'오케스트레이터(Orchestrator)'**${J}가 되어 10개의 **'계산 에이전트(Worker Agents)'**${J}에게`,
    )
    expect(withCjkEmphasis('**굵게(영문)**입니다')).toBe(`**굵게(영문)**${J}입니다`)
    expect(withCjkEmphasis('*기울임(영문)*입니다')).toBe(`*기울임(영문)*${J}입니다`)
  })
  test('a run that opens with a CJK letter outside and punctuation inside is made an opener', () => {
    expect(withCjkEmphasis("이것은**'중요'**합니다")).toBe(`이것은${J}**'중요'**${J}합니다`)
    expect(withCjkEmphasis('これは**「重要」**です')).toBe(`これは${J}**「重要」**${J}です`)
  })
  test('runs that already work are not touched', () => {
    for (const md of ['**굵게**입니다', '**메인 에이전트:** 전체', "그는 '**굵게**'라고 했다", '**굵게**.', '(**굵게**)이다', '**bold** and *italic*', 'a **(b)** c', '2*(3+4)*5', '별표 * 하나', '별표 없음']) {
      expect(withCjkEmphasis(md), md).toBe(md)
    }
  })
  test('code is not Markdown: spans, fences and indented blocks are left as they are', () => {
    for (const md of ["`**'가'**나`", "```\n**'가'**나\n```", "글\n\n    **'가'**나", "``a ` **'가'**나 ``"]) {
      expect(withCjkEmphasis(md), md).toBe(md)
    }
    // Text indented under a list item is not code.
    expect(withCjkEmphasis("- 항목\n\n    **'가'**나")).toBe(`- 항목\n\n    **'가'**${J}나`)
    expect(withCjkEmphasis("`code` 뒤 **'가'**나")).toBe(`\`code\` 뒤 **'가'**${J}나`)
  })
  test('an escaped asterisk is not a run, and what is open does not carry into another block or cell', () => {
    expect(withCjkEmphasis("\\*\\*'가'\\*\\*나")).toBe("\\*\\*'가'\\*\\*나")
    // Nothing open on the second item's line: its run is an opener as it stands.
    expect(withCjkEmphasis("- **'가\n- '**나")).toBe("- **'가\n- '**나")
    expect(withCjkEmphasis("| **'가 | '**나 |")).toBe("| **'가 | '**나 |")
    // Within a paragraph it does.
    expect(withCjkEmphasis("**'가\n나'**다")).toBe(`**'가\n나'**${J}다`)
  })
})

describe('AgentMarkdown beside Korean text', () => {
  const strong = (md: string) => {
    const r = renderUi(<AgentMarkdown>{md}</AgentMarkdown>)
    const found = { bold: [...r.container.querySelectorAll('strong')].map((e) => e.textContent), text: r.container.textContent ?? '' }
    r.unmount()
    return found
  }
  test('bold closes before a particle, whatever punctuation it ends with', () => {
    const a = strong("제가 **'오케스트레이터(Orchestrator)'**가 되어 10개의 **'계산 에이전트(Worker Agents)'**에게 작업을 할당")
    expect(a.bold).toEqual(["'오케스트레이터(Orchestrator)'", "'계산 에이전트(Worker Agents)'"])
    expect(a.text).not.toContain('*')
    // What was added draws nothing: the text reads as written.
    expect(a.text.replace(/⁠/g, '')).toBe("제가 '오케스트레이터(Orchestrator)'가 되어 10개의 '계산 에이전트(Worker Agents)'에게 작업을 할당")
    expect(strong('이것은**"중요"**합니다').bold).toEqual(['"중요"'])
    expect(strong('**굵게(영문)**입니다').bold).toEqual(['굵게(영문)'])
  })
  test('what worked before is drawn as before', () => {
    const a = strong('**메인 에이전트:** 전체 **굵게**입니다')
    expect(a.bold).toEqual(['메인 에이전트:', '굵게'])
    expect(a.text).not.toContain('⁠')
    expect(strong('2*(3+4)*5 는 `**코드**가`').text).toBe('2*(3+4)*5 는 **코드**가')
  })
})
