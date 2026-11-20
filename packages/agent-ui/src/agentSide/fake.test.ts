// The in-memory agent's `transcript` and `ask`: shaped as the store-backed ones answer.
import { describe, expect, it } from 'vitest'
import { createFakeAgent, type FakeTurn } from './fake'

const settle = async (check: () => boolean) => {
  for (let i = 0; i < 200 && !check(); i++) await new Promise((r) => setTimeout(r, 0))
}

// A host's script: asked to, the agent saves an item through the host's tool, behind the approval.
const saving = async (turn: FakeTurn) => {
  if (await turn.call('save_item', { title: '새 항목' })) await turn.say('저장했습니다.')
}

describe('createFakeAgent', () => {
  it('reads a conversation back as turns, with the tool call and no result text', async () => {
    const agent = createFakeAgent({ stepMs: 0, tools: { save_item: async () => ({ id: 1 }) }, reply: saving })
    const id = await agent.start({ prompt: '저장해 줘' })
    await settle(() => (agent.conversation(id).getSnapshot()?.permissions.length ?? 0) > 0)
    const request = agent.conversation(id).getSnapshot()!.permissions[0]!
    await agent.respond(id, request.id, 'allow_once')
    await settle(() => agent.conversation(id).getSnapshot()?.session.status === 'idle')

    const { turns, truncated } = await agent.transcript(id)

    expect(truncated).toBe(false)
    expect(turns.map((t) => t.role)).toEqual(['user', 'assistant'])
    expect(turns[0]!.text).toBe('저장해 줘')
    expect(turns[1]!.toolCalls).toEqual([{ name: 'save_item', input: { title: '새 항목' }, ok: true }])
    expect(JSON.stringify(turns)).not.toContain('"id":1')
    expect((await agent.transcript(id, { maxTurns: 1 })).turns.map((t) => t.role)).toEqual(['assistant'])
  })

  it('answers ask with text', async () => {
    const agent = createFakeAgent({ stepMs: 0, lang: 'en' })
    await expect(agent.ask({ prompt: 'Summarise\n---\nmilk, eggs' })).resolves.toEqual({ text: 'Pretend answer: milk, eggs' })
  })

  it('refuses a respond() for a request id that is not pending, and leaves the prompt pending', async () => {
    let called = 0
    const agent = createFakeAgent({ stepMs: 0, tools: { save_item: async () => ((called += 1), { id: 1 }) }, reply: saving })
    const id = await agent.start({ prompt: '저장해 줘' })
    await settle(() => (agent.conversation(id).getSnapshot()?.permissions.length ?? 0) > 0)
    const request = agent.conversation(id).getSnapshot()!.permissions[0]!
    await expect(agent.respond(id, 'perm-of-another-prompt', 'allow_once')).rejects.toMatchObject({ rejectionCode: 'permission_not_found' })
    expect(agent.conversation(id).getSnapshot()!.permissions).toHaveLength(1)
    expect(called).toBe(0)
    await agent.respond(id, request.id, 'allow_once')
    await settle(() => called === 1)
    expect(called).toBe(1)
  })
})
