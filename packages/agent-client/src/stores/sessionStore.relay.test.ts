// The session store over the real `LocalRelayTransport` (a plain `RelayChannel` stub, no crypto):
// what the fake transport cannot show — the poll loops, the list rows' positions, the transport's
// own session objects, and a transport rebuilt by a reattach.
import { afterEach, describe, expect, it } from 'vitest'

import { capabilitiesWith } from '../transport/fakeTransport'
import { LocalRelayTransport } from '../transport/LocalRelayTransport'
import { FakeTarget } from './fakeTarget'
import { SessionStore, type ToolFinished } from './sessionStore'

const tick = (ms = 1) => new Promise((r) => setTimeout(r, ms))

let transport: LocalRelayTransport | null = null
const others: LocalRelayTransport[] = []
afterEach(async () => {
  await Promise.all([transport, ...others.splice(0)].map((t) => t?.dispose()))
  transport = null
})

describe('a conversation restored at load', () => {
function snapshot(id: string) {
    return {
      type: 'conversation.snapshot',
      conversationId: id,
      generation: 0,
      seq: 0,
      emittedAtMs: 1,
      title: id,
      runnerId: 'rnr_1',
      model: '',
      state: 'idle',
      revision: 1,
      mode: 'default',
      effort: '',
      turns: [],
      historyBefore: null,
      truncatedBeforeSeq: null,
      pendingPermissions: [],
    }
  }

  async function boot(eventsAfterAttach: boolean, beforeEvents?: (store: SessionStore) => void) {
    let releaseB!: () => void
    let gate!: () => void
    const opened = new Promise<void>((r) => (gate = r))
    const bRead = new Promise<void>((r) => (releaseB = r))
    let delivered = false
    const channel = {
      deploymentId: `dep_store_${Math.random()}`,
      deviceId: 'dev_store',
      needsReauth: false,
      newId: (p: string) => `${p}${'A'.repeat(22)}`,
      sendCommand: async () => {
        throw new Error('not used')
      },
      sendAttachment: async () => {
        throw new Error('not used')
      },
      respondPermission: async () => {
        throw new Error('not used')
      },
      commandStatus: async () => null,
      capabilities: async () => ({}) as never,
      listConversations: async () => [
        { conversationId: 'conv_A', state: 'idle', updatedAt: 2, revision: 1, generation: 0, lastSeq: 0 },
        { conversationId: 'conv_B', state: 'idle', updatedAt: 1, revision: 1, generation: 0, lastSeq: 0 },
      ],
      readConversation: async (id: string) => {
        if (id === 'conv_B') await bRead
        return { snapshot: snapshot(id), cursor: 0 }
      },
      getEvents: async (id: string, after: number) => {
        if (id === 'conv_A' && after === 0) {
          // An IPC round trip: never answered within the microtasks of one subscription.
          await tick()
          if (eventsAfterAttach) await opened
          delivered = true
          const base = { conversationId: 'conv_A', generation: 0, emittedAtMs: 3, turnId: 'turn_1', revision: 2 }
          return {
            events: [
              { ...base, type: 'turn.started', seq: 1, commandId: 'cmd_1', role: 'assistant' },
              { ...base, type: 'conversation.delta', seq: 2, channel: 'assistant', textDelta: 'hello' },
            ],
            cursor: 2,
            generation: 0,
          }
        }
        await tick(50)
        return { events: [], cursor: id === 'conv_A' ? 2 : 0, generation: 0 }
      },
    }
    transport = new LocalRelayTransport(channel as never)
    // `runners` off so `load` does not send control commands this stub does not answer.
    const target = new FakeTarget(transport, capabilitiesWith({ runners: 'unsupported' }))
    const store = new SessionStore(target)

    const booted = store.init()
    if (!eventsAfterAttach) {
      // conv_A has been restored and its loop has delivered while conv_B's read is still out.
      for (let i = 0; i < 200 && !delivered; i++) await tick()
      await tick(5)
    }
    releaseB()
    await booted
    beforeEvents?.(store)
    gate()
    for (let i = 0; i < 200 && !delivered; i++) await tick()
    await tick(5)
    return store
  }

  it('events delivered after attach reach the store', async () => {
    const store = await boot(true)
    expect(store.timelineOf('conv_A').map((i) => i.text)).toContain('hello')
    expect(store.getSnapshot().sessions.get('conv_A')?.status).toBe('running')
  })

  it('keeps the events a live conversation produced while the next one was being restored', async () => {
    const store = await boot(false)

    expect(store.timelineOf('conv_A').map((i) => i.text)).toContain('hello')
  })

  it('does not let the transport mutate a session object the store snapshot holds', async () => {
    let held: unknown = null
    let heldStatus = ''
    const store = await boot(true, (s) => {
      held = s.getSnapshot().sessions.get('conv_A')
      heldStatus = (held as { status: string }).status
    })
    expect(heldStatus).toBe('idle')
    // A snapshot is "replaced, never mutated" (store.ts), so the transport must not write into it.
    expect((held as { status: string }).status).toBe('idle')
  })

  it('stamps the start of the first turn of a listed session (turnStartOf)', async () => {
    const store = await boot(true)
    expect(store.getSnapshot().sessions.get('conv_A')?.status).toBe('running')
    // upsert stamps on the idle→running edge.
    expect(store.turnStartOf('conv_A')).not.toBeNull()
  })
})

describe('an ended conversation known at boot', () => {
const CONV = 'conv_old'
  const base = { conversationId: CONV, generation: 0, emittedAtMs: 3, turnId: 'turn_1', revision: 2 }
  const HISTORY = [
    { ...base, type: 'turn.started', seq: 0, commandId: 'cmd_1', role: 'assistant' },
    { ...base, type: 'conversation.tool-call', seq: 1, toolUseId: 'tu_1', name: 'save_item', input: {}, source: 'host' },
    { ...base, type: 'conversation.tool-result', seq: 2, toolUseId: 'tu_1', ok: true, text: 'done' },
    { ...base, type: 'conversation.delta', seq: 3, channel: 'assistant', textDelta: 'old answer' },
    { ...base, type: 'turn.ended', seq: 4, outcome: 'completed' },
  ]

  it('does not replay an ended conversation’s history as live events at boot', async () => {
    const asked: number[] = []
    const channel = {
      deploymentId: `dep_store_${Math.random()}`,
      deviceId: 'dev_store',
      needsReauth: false,
      newId: (p: string) => `${p}${'A'.repeat(22)}`,
      sendCommand: async () => {
        throw new Error('not used')
      },
      sendAttachment: async () => {
        throw new Error('not used')
      },
      respondPermission: async () => {
        throw new Error('not used')
      },
      commandStatus: async () => null,
      capabilities: async () => ({}) as never,
      listConversations: async () => [
        { conversationId: CONV, state: 'exited', updatedAt: 1, revision: 2, generation: 0, lastSeq: 4 },
      ],
      readConversation: async () => {
        throw new Error('not read at boot')
      },
      getEvents: async (_id: string, after: number) => {
        asked.push(after)
        // A few ms, as a real IPC round trip takes — long enough for `attach` to finish subscribing.
        if (after < 4) await tick(5)
        if (after < 4) return { events: HISTORY.filter((e) => e.seq > after), cursor: 4, generation: 0 }
        await tick(50)
        return { events: [], cursor: 4, generation: 0 }
      },
    }
    transport = new LocalRelayTransport(channel as never)
    const store = new SessionStore(new FakeTarget(transport, capabilitiesWith({ runners: 'unsupported' })))
    const finished: ToolFinished[] = []
    store.onToolFinished((e) => finished.push(e))

    await store.init()
    for (let i = 0; i < 100 && !asked.length; i++) await tick()
    await tick(10)

    // The list row says where the app's answer stands (lastSeq 4): the loop asks from there.
    expect.soft(asked[0]).toBe(4)
    // F5 "never for rows a transcript replay rebuilds": a historical host tool result is not a live finish.
    expect.soft(finished).toEqual([])
    // The ended conversation was meant to be replayed on open, not filled from the live path at boot.
    expect.soft(store.timelineOf(CONV).map((i) => i.text)).toEqual([])
  })
})

describe('a transport rebuilt by a reattach', () => {
  it('can still page older turns after a reattach rebuilt the transport', async () => {
    const historyReads: unknown[] = []
    const channel = {
      deploymentId: `dep_store_${Math.random()}`,
      deviceId: 'dev_store',
      needsReauth: false,
      newId: (p: string) => `${p}${'A'.repeat(22)}`,
      sendCommand: async () => {
        throw new Error('not used')
      },
      sendAttachment: async () => {
        throw new Error('not used')
      },
      respondPermission: async () => {
        throw new Error('not used')
      },
      commandStatus: async () => null,
      capabilities: async () => ({}) as never,
      listConversations: async () => [],
      readConversation: async (id: string) => ({
        snapshot: {
          type: 'conversation.snapshot',
          conversationId: id,
          generation: 0,
          seq: 9,
          emittedAtMs: 1,
          runnerId: 'rnr_1',
          model: '',
          state: 'idle',
          revision: 1,
          mode: 'default',
          effort: '',
          turns: [{ turnId: 'turn_new', role: 'assistant', startedAtMs: 1, text: 'newest' }],
          historyBefore: { generation: 0, seq: 5 },
          truncatedBeforeSeq: null,
          pendingPermissions: [],
        },
        cursor: 9,
      }),
      getEvents: async () => {
        await tick(50)
        return { events: [], cursor: 9, generation: 0 }
      },
      readHistory: async (_id: string, before: unknown) => {
        historyReads.push(before)
        return { turns: [{ turnId: 'turn_old', role: 'assistant', startedAtMs: 0, text: 'older' }], before: null }
      },
    }
    const first = new LocalRelayTransport(channel as never)
    others.push(first)
    const target = new FakeTarget(first, capabilitiesWith({ runners: 'unsupported' }))
    const store = new SessionStore(target)
    await store.restoreTimeline('conv_A')
    expect(store.olderOf('conv_A')).toBe(true)

    // What TargetStore.reattach does: drop the transport, build a new one for the same app.
    await first.dispose()
    const second = new LocalRelayTransport(channel as never)
    others.push(second)
    target.change({ transport: second })

    const read = await store.loadOlder('conv_A')

    expect.soft(read).toBe(true)
    // The paging cursor belongs to the conversation, like the poll cursor: the new transport asks.
    expect.soft(historyReads).toHaveLength(1)
    expect.soft(store.timelineOf('conv_A').map((i) => i.text)).toEqual(['older', 'newest'])
    expect.soft(store.olderOf('conv_A')).toBe(false)
  })
})
