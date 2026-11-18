// Ported from the issue tracker's `relay-agent-notify-issue-dedupe.test.ts` (IST-82): one card per
// subject. The issue code is `about` here — a conversation or context id — and nothing else changed.

import { describe, expect, it } from 'vitest'

import { NotifyStore } from './notifyStore'

const store = () => new NotifyStore({ hasFocus: () => true, systemNotify: () => {} })
const titles = (n: NotifyStore) => n.getSnapshot().toasts.map((t) => t.title)

describe('agent toasts keyed by what they are about', () => {
  it('a newer card for the same subject replaces the older one across sources', () => {
    const n = store()
    n.notice({ source: 'job', title: 'note-81 작업 시작', about: 'note-81' })
    n.agentFinished({ source: 'job', title: 'note-81 작업 완료', visible: false, about: 'note-81' })
    n.agentFinished({ source: 'session', title: 'note-81 에이전트 작업 완료', visible: false, about: 'note-81' })
    expect(titles(n)).toEqual(['note-81 에이전트 작업 완료'])
  })

  it('leaves other subjects and subject-less cards alone', () => {
    const n = store()
    n.agentFinished({ source: 'session', title: '답변 1', visible: false })
    n.agentFinished({ source: 'session', title: 'A-1 완료', visible: false, about: 'A-1' })
    n.agentFinished({ source: 'session', title: '답변 2', visible: false })
    n.agentFinished({ source: 'session', title: 'B-1 완료', visible: false, about: 'B-1' })
    expect(titles(n)).toEqual(['답변 1', 'A-1 완료', '답변 2', 'B-1 완료'])
  })

  it('a pending question is not replaced, and goes when answered', () => {
    const n = store()
    n.agentAsks({ source: 'session', title: '승인 필요', visible: false, key: 's1:r1', about: 'A-1' })
    n.agentFinished({ source: 'session', title: 'A-1 완료', visible: false, about: 'A-1' })
    expect(titles(n)).toEqual(['승인 필요', 'A-1 완료'])
    n.dismissByKey('s1:r1')
    expect(titles(n)).toEqual(['A-1 완료'])
  })

  it('a new question replaces an older non-question card of the same subject', () => {
    const n = store()
    n.notice({ source: 'job', title: 'A-1 작업 시작', about: 'A-1' })
    n.agentAsks({ source: 'job', title: 'A-1 승인 필요', visible: false, about: 'A-1' })
    expect(titles(n)).toEqual(['A-1 승인 필요'])
  })
})

// New in the port: the routing rules in the store's header, which the original tested only through screens.
describe('where a completion goes', () => {
  it('shows nothing when the surface is on screen and the window has focus', () => {
    const notified: string[] = []
    const n = new NotifyStore({ hasFocus: () => true, systemNotify: (title) => notified.push(title) })
    n.agentFinished({ source: 'session', title: '끝', visible: true })
    expect(titles(n)).toEqual([])
    expect(notified).toEqual([])
  })

  it('adds a system notification when the window is in the back, and passes the subject as its tag', () => {
    const notified: Array<[string, string | undefined]> = []
    const n = new NotifyStore({ hasFocus: () => false, systemNotify: (title, _b, _a, tag) => notified.push([title, tag]) })
    n.agentAsks({ source: 'session', title: '승인 필요', visible: true, about: 'conv_1' })
    expect(notified).toEqual([['승인 필요', 'conv_1']])
    // A notice never interrupts the OS.
    n.notice({ source: 'notice', title: '팁' })
    expect(notified).toHaveLength(1)
  })

  it('keeps the four newest cards', () => {
    const n = store()
    for (const i of [1, 2, 3, 4, 5]) n.agentFinished({ source: 'session', title: `${i}`, visible: false })
    expect(titles(n)).toEqual(['2', '3', '4', '5'])
  })

  // The agent waits on it; a card that is gone cannot be answered, and `dismissByKey` finds nothing.
  it('keeps a pending question on screen however many notices follow it', () => {
    const n = store()
    n.agentAsks({ source: 'session', title: 'Approve the edit?', key: 'perm_1', about: 'conv_1', visible: false })
    for (const i of [1, 2, 3, 4, 5]) n.notice({ source: 'notice', title: `tip ${i}` })
    expect(titles(n)).toEqual(['Approve the edit?', 'tip 3', 'tip 4', 'tip 5'])
  })
})
