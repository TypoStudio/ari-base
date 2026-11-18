// The in-memory agent's `transcript` and `ask`: shaped as the store-backed ones answer.
import { describe, expect, it } from 'vitest'
import { createFakeAgent } from './fake'

const settle = async (check: () => boolean) => {
  for (let i = 0; i < 200 && !check(); i++) await new Promise((r) => setTimeout(r, 0))
}

describe('createFakeAgent', () => {
  it('reads a conversation back as turns, with the tool call and no result text', async () => {
    const agent = createFakeAgent({ stepMs: 0, tools: { add_note: async () => ({ id: 1 }) } })
    const id = await agent.start({ prompt: '메모 남겨 줘' })
    await settle(() => (agent.conversation(id).getSnapshot()?.permissions.length ?? 0) > 0)
    const request = agent.conversation(id).getSnapshot()!.permissions[0]!
    await agent.respond(id, request.id, 'allow_once')
    await settle(() => agent.conversation(id).getSnapshot()?.session.status === 'idle')

    const { turns, truncated } = await agent.transcript(id)

    expect(truncated).toBe(false)
    expect(turns.map((t) => t.role)).toEqual(['user', 'assistant'])
    expect(turns[0]!.text).toBe('메모 남겨 줘')
    expect(turns[1]!.toolCalls).toEqual([{ name: 'add_note', input: expect.objectContaining({ title: '새 메모' }), ok: true }])
    expect(JSON.stringify(turns)).not.toContain('"id":1')
    expect((await agent.transcript(id, { maxTurns: 1 })).turns.map((t) => t.role)).toEqual(['assistant'])
  })

  it('answers ask with text', async () => {
    const agent = createFakeAgent({ stepMs: 0, lang: 'en' })
    await expect(agent.ask({ prompt: 'Summarise\n---\nmilk, eggs' })).resolves.toEqual({ text: 'Pretend answer: milk, eggs' })
  })
})
