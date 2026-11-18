// The event cursor: two pages without a gap, an empty long poll, and what a real gap does.

import { describe, expect, it } from 'vitest'

import type { EventPage, RelayClient } from './client'
import { EventPoller } from './poll'
import type { InnerEvent } from './protocol'

const CONVERSATION = 'conv_eBDSuDrJ2V6vMAmsykyHJg'

/**
 * The backoff, with the wait taken out but the turn of the event loop left in. Resolving the sleep
 * synchronously would starve every timer in the test: the loop would spin on microtasks and the
 * assertions, which are timer-driven, would never get a turn.
 */
function tick(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0))
}

function delta(seq: number, generation = 1): InnerEvent {
  return {
    type: 'conversation.delta',
    conversationId: CONVERSATION,
    generation,
    seq,
    emittedAtMs: 1_789_000_000_000 + seq,
    turnId: 'turn_mdsi2P_sA4ZrpT79sGWunw',
    channel: 'stdout',
    textDelta: `#${seq}`,
  }
}

/**
 * One `{ events, cursor, generation }` page (README §8), with the cursor and generation taken from
 * the last event when the caller does not care to say. A page whose body cursor disagrees with its
 * events is its own case and is written out longhand where it is tested.
 */
function page(events: InnerEvent[], overrides: Partial<EventPage> = {}): EventPage {
  const last = events[events.length - 1]
  return {
    events,
    cursor: last?.seq ?? -1,
    generation: last?.generation ?? 1,
    ...overrides,
  }
}

/** A client stub that replays a script of pages and records the `after` it was asked for. */
function scriptedClient(pages: EventPage[]) {
  const asked: number[] = []
  let index = 0
  const client = {
    getEvents: async (_conversationId: string, afterSeq: number) => {
      asked.push(afterSeq)
      const next = pages[index++]
      // Past the end of the script the app has nothing new and says so, cursor unchanged — which
      // is what the loop must be able to ask forever without moving.
      return next ?? page([], { cursor: -1, generation: 0 })
    },
  }
  return { client: client as unknown as RelayClient, asked }
}

/** Lets the loop run for `ticks` turns of the event loop. */
async function settle(ticks: number): Promise<void> {
  for (let i = 0; i < ticks; i++) await tick()
}

/** Runs the loop until `count` events have been delivered, then stops it. */
async function collect(poller: EventPoller, received: InnerEvent[], count: number): Promise<void> {
  for (let tick = 0; tick < 200 && received.length < count; tick++) {
    await new Promise((resolve) => setTimeout(resolve, 0))
  }
  await poller.stop()
}

describe('EventPoller', () => {
  it('advances the cursor across two pages without a gap, retrying through an empty answer', async () => {
    const { client, asked } = scriptedClient([
      page([delta(0), delta(1), delta(2)]),
      // The long poll timing out: no events, and a cursor that agrees with where we already are.
      page([], { cursor: 2, generation: 1 }),
      page([delta(3), delta(4)]),
    ])
    const received: InnerEvent[] = []
    const poller = new EventPoller({
      client,
      conversationId: CONVERSATION,
      onEvent: (event) => received.push(event),
      sleep: () => tick(),
      hidden: () => false,
      random: () => 0,
    })

    poller.start({ generation: 1, seq: -1 })
    await collect(poller, received, 5)

    expect(received.map((e) => e.seq)).toEqual([0, 1, 2, 3, 4])
    // `[]` is the long poll timing out, so the second ask repeats the cursor rather than skipping.
    expect(asked.slice(0, 3)).toEqual([-1, 2, 2])
    expect(poller.position).toEqual({ generation: 1, seq: 4 })
  })

  it('reports a hole rather than swallowing it', async () => {
    const { client } = scriptedClient([page([delta(0), delta(5)])])
    const gaps: [number, number][] = []
    const received: InnerEvent[] = []
    const poller = new EventPoller({
      client,
      conversationId: CONVERSATION,
      onEvent: (event) => received.push(event),
      onGap: (expected, got) => gaps.push([expected, got]),
      sleep: () => tick(),
      hidden: () => false,
      random: () => 0,
    })

    poller.start({ generation: 1, seq: -1 })
    await collect(poller, received, 2)

    // §4.3: the counter is gapless, so 1..4 were lost and the caller re-reads the snapshot.
    expect(gaps).toEqual([[1, 5]])
  })

  it('restarts the cursor when the execution generation changes', async () => {
    const { client } = scriptedClient([
      page([delta(7), delta(0, 2), delta(1, 2)], { cursor: 1, generation: 2 }),
    ])
    const received: InnerEvent[] = []
    const poller = new EventPoller({
      client,
      conversationId: CONVERSATION,
      onEvent: (event) => received.push(event),
      sleep: () => tick(),
      hidden: () => false,
      random: () => 0,
    })

    poller.start({ generation: 1, seq: 6 })
    await collect(poller, received, 3)

    // `seq: 0` of the new generation is a new event, not one already seen (§4.3).
    expect(received.map((e) => [e.generation, e.seq])).toEqual([
      [1, 7],
      [2, 0],
      [2, 1],
    ])
    expect(poller.position).toEqual({ generation: 2, seq: 1 })
  })

  it('takes the cursor from the body, so an empty page that moved past us is loss', async () => {
    // §8: the page says where the next `after` goes. A cursor ahead of ours with no events in
    // between means they were dropped — §4.3 calls that loss, so the caller re-reads the snapshot.
    const { client } = scriptedClient([page([], { cursor: 6, generation: 1 })])
    const gaps: [number, number][] = []
    const poller = new EventPoller({
      client,
      conversationId: CONVERSATION,
      onEvent: () => {},
      onGap: (expected, got) => gaps.push([expected, got]),
      sleep: () => tick(),
      hidden: () => false,
      random: () => 0,
    })

    poller.start({ generation: 1, seq: 2 })
    await settle(10)
    await poller.stop()

    expect(gaps).toEqual([[3, 6]])
    expect(poller.position).toEqual({ generation: 1, seq: 6 })
  })

  it('rebases on a new generation the body announces, with no event to announce it', async () => {
    // The child was relaunched and has already recorded events under the new generation. Nothing
    // in an empty page names them, which is exactly why the generation is on the body.
    const { client } = scriptedClient([page([], { cursor: 2, generation: 3 })])
    const gaps: [number, number][] = []
    const poller = new EventPoller({
      client,
      conversationId: CONVERSATION,
      onEvent: () => {},
      onGap: (expected, got) => gaps.push([expected, got]),
      sleep: () => tick(),
      hidden: () => false,
      random: () => 0,
    })

    poller.start({ generation: 1, seq: 9 })
    await settle(10)
    await poller.stop()

    expect(gaps).toEqual([[0, 2]])
    expect(poller.position).toEqual({ generation: 3, seq: 2 })
  })

  it('parks a tab that has been hidden too long and resumes from the same cursor', async () => {
    const { client, asked } = scriptedClient([page([delta(0)])])
    const received: InnerEvent[] = []
    let clock = 0
    let hidden = false
    const poller = new EventPoller({
      client,
      conversationId: CONVERSATION,
      onEvent: (event) => received.push(event),
      now: () => clock,
      sleep: () => tick(),
      hidden: () => hidden,
      random: () => 0,
    })

    poller.start({ generation: 1, seq: -1 })
    await settle(10)
    expect(received.map((e) => e.seq)).toEqual([0])

    hidden = true
    await settle(5)
    // Hidden, but not for long enough yet: a tab behind another window for a second is still a
    // tab someone is using.
    clock = 10 * 60_000
    await settle(20)
    const parkedAfter = asked.length

    await settle(20)
    expect(asked.length).toBe(parkedAfter)

    hidden = false
    await settle(20)
    expect(asked.length).toBeGreaterThan(parkedAfter)
    // Resumed from the cursor it stopped at, so the backlog is read rather than skipped.
    expect(asked[asked.length - 1]).toBe(0)
    await poller.stop()
  })
})

// RLY-5-125. Over the loopback the browser opens six connections to the app, and one held poll per
// conversation used all of them — commands and list requests then waited in the browser for a poll
// to come back. A loop given `hold` asks it before every request.
describe('rationed holds', () => {
  function recordingClient() {
    const waits: (number | undefined)[] = []
    const client = {
      getEvents: async (_id: string, _after: number, options?: { wait?: number }) => {
        waits.push(options?.wait)
        return page([], { cursor: -1, generation: 0 })
      },
    }
    return { client: client as unknown as RelayClient, waits }
  }

  it('asks without waiting when it is given no slot', async () => {
    const { client, waits } = recordingClient()
    const poller = new EventPoller({
      client,
      conversationId: CONVERSATION,
      onEvent: () => {},
      sleep: tick,
      hidden: () => false,
      hold: () => null,
    })
    poller.start({ generation: 0, seq: -1 })
    await settle(4)
    await poller.stop()

    expect(waits.length).toBeGreaterThan(0)
    expect(waits.every((w) => w === 0)).toBe(true)
  })

  it('holds with a slot and gives it back once the answer is in, failure or not', async () => {
    let held = 0
    let released = 0
    let fail = true
    const client = {
      getEvents: async (_id: string, _after: number, options?: { wait?: number }) => {
        expect(options?.wait, 'a held poll takes the app’s own hold').toBeUndefined()
        expect(held - released, 'one slot out at a time').toBe(1)
        if (fail) {
          fail = false
          throw new Error('app went away')
        }
        return page([], { cursor: -1, generation: 0 })
      },
    } as unknown as RelayClient
    const poller = new EventPoller({
      client,
      conversationId: CONVERSATION,
      onEvent: () => {},
      sleep: tick,
      hidden: () => false,
      hold: () => {
        held++
        return () => released++
      },
    })
    poller.start({ generation: 0, seq: -1 })
    await settle(6)
    await poller.stop()

    expect(held).toBeGreaterThanOrEqual(2)
    expect(released).toBe(held)
  })

  it('without `hold` every request holds, as before', async () => {
    const { client, waits } = recordingClient()
    const poller = new EventPoller({ client, conversationId: CONVERSATION, onEvent: () => {}, sleep: tick, hidden: () => false })
    poller.start({ generation: 0, seq: -1 })
    await settle(4)
    await poller.stop()

    expect(waits.length).toBeGreaterThan(0)
    expect(waits.every((w) => w === undefined)).toBe(true)
  })

  it('wakes from its backoff when told to', async () => {
    const { client, waits } = recordingClient()
    // A backoff that never ends on its own: only `wake` can move the loop on.
    const poller = new EventPoller({
      client,
      conversationId: CONVERSATION,
      onEvent: () => {},
      sleep: () => new Promise<void>(() => {}),
      hidden: () => false,
      hold: () => null,
    })
    poller.start({ generation: 0, seq: -1 })
    await settle(3)
    const before = waits.length
    expect(before).toBe(1)

    poller.wake()
    await settle(3)
    expect(waits.length).toBe(before + 1)
    await poller.stop()
  })

  it('asks again at once after an empty page the source held, and backs off after one it did not', async () => {
    let asks = 0
    const client = {
      getEvents: async () => {
        asks += 1
        return page([], { cursor: -1, generation: 0, held: asks === 1 })
      },
    }
    const sleeps: number[] = []
    // A backoff that never ends: only a held page may skip it.
    const poller = new EventPoller({
      client,
      conversationId: CONVERSATION,
      onEvent: () => {},
      sleep: (ms) => {
        sleeps.push(ms)
        return new Promise<void>(() => {})
      },
      hidden: () => false,
    })
    poller.start({ generation: 0, seq: -1 })
    await settle(4)

    expect(asks).toBe(2)
    expect(sleeps).toHaveLength(1)
    poller.wake()
    await poller.stop()
  })
})
