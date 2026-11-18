// The event socket (`GET /v1/ws`): pages over one connection, and HTTP whenever it cannot answer.
//
// The app side is `DeviceDouble`, which seals pages with the real crypto; only the WebSocket is a
// stand-in, because node has no loopback app to dial. What is under test is the browser's half of
// the contract — the pull it sends, the page it opens, and every way the socket can fail without
// the feed stopping.

import { describe, expect, it } from 'vitest'

import { RelayClient, RelayError } from './client'
import { DeviceDouble } from './deviceDouble'
import { EventPoller } from './poll'
import type { InnerEvent } from './protocol'
import { MIN_HELD_MS, RETRY_BASE_MS, type SocketLike } from './socket'

const CONVERSATION = 'conv_eBDSuDrJ2V6vMAmsykyHJg'

function deltaEvent(seq: number): Record<string, unknown> {
  return {
    type: 'conversation.delta',
    conversationId: CONVERSATION,
    generation: 1,
    seq,
    emittedAtMs: 1789000130400 + seq,
    turnId: 'turn_1',
    channel: 'assistant',
    textDelta: `#${seq}`,
  }
}

function tick(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0))
}

async function settle(ticks = 5): Promise<void> {
  for (let i = 0; i < ticks; i++) await tick()
}

/** A WebSocket the test drives: it opens, answers and closes when told to. */
class FakeSocket implements SocketLike {
  readyState = 0
  protocol = ''
  readonly sent: Record<string, unknown>[] = []
  closed = false
  onopen: ((event: unknown) => void) | null = null
  onmessage: ((event: { data: unknown }) => void) | null = null
  onclose: ((event: { code: number; reason?: string }) => void) | null = null
  onerror: ((event: unknown) => void) | null = null

  constructor(
    readonly url: string,
    readonly protocols: string[],
  ) {}

  send(data: string): void {
    this.sent.push(JSON.parse(data) as Record<string, unknown>)
  }

  close(): void {
    this.closed = true
    this.readyState = 3
  }

  accept(protocol = 'relay.v1'): void {
    this.readyState = 1
    this.protocol = protocol
    this.onopen?.({})
  }

  /** The app refusing the upgrade, or nothing listening: closed before it ever opened. */
  refuse(): void {
    this.readyState = 3
    this.onclose?.({ code: 1006 })
  }

  /** The connection dropping under an open socket. */
  drop(code = 1006): void {
    this.readyState = 3
    this.onclose?.({ code })
  }

  deliver(message: unknown): void {
    this.onmessage?.({ data: JSON.stringify(message) })
  }
}

/** A client over `DeviceDouble` with a socket factory the test can reach into. */
async function setup(options: { autoAccept?: boolean } = {}) {
  const device = await DeviceDouble.create()
  const sockets: FakeSocket[] = []
  let now = device.nowMs
  const client = new RelayClient(device.pairing, {
    ...device.clientDeps(),
    now: () => now,
    webSocket: (url, protocols) => {
      const socket = new FakeSocket(url, protocols)
      sockets.push(socket)
      if (options.autoAccept !== false) queueMicrotask(() => socket.accept())
      return socket
    },
  })
  await client.ensureSession()
  return {
    device,
    client,
    sockets,
    advance: (ms: number) => {
      now += ms
      device.nowMs += ms
    },
  }
}

/** The last pull a socket was sent, once it has been sent. */
async function lastPull(socket: () => FakeSocket | undefined): Promise<Record<string, unknown>> {
  for (let i = 0; i < 50; i++) {
    const pull = socket()?.sent.at(-1)
    if (pull) return pull
    await tick()
  }
  throw new Error('no pull was sent')
}

describe('RelaySocket', () => {
  it('pulls over the socket, carrying the session in the subprotocol, and asks HTTP nothing', async () => {
    const { device, client, sockets } = await setup()

    const pending = client.getEvents(CONVERSATION, 2)
    const pull = await lastPull(() => sockets[0])
    expect(pull).toEqual({ type: 'pull', conversationId: CONVERSATION, after: 2 })
    expect(sockets[0].url).toBe(`ws://127.0.0.1:${device.pairing.loopbackPort}/v1/ws`)
    expect(sockets[0].protocols[0]).toBe('relay.v1')
    expect(sockets[0].protocols[1]).toMatch(/^relay-session\.ses_/)

    sockets[0].deliver({
      type: 'events',
      conversationId: CONVERSATION,
      envelope: await device.sealEventPage(CONVERSATION, [deltaEvent(3), deltaEvent(4)], 4, 1),
    })
    const page = await pending

    expect(page.events.map((e) => e.seq)).toEqual([3, 4])
    expect(page.cursor).toBe(4)
    expect(page.generation).toBe(1)
    expect(device.eventPolls).toEqual([])
  })

  it('keeps one socket for every conversation and every pull', async () => {
    const { device, client, sockets } = await setup()
    const other = 'conv_zzzzzzzzzzzzzzzzzzzzzz'
    device.unknownConversations.clear()

    const a = client.getEvents(CONVERSATION, -1)
    const b = client.getEvents(other, -1)
    await lastPull(() => sockets[0])
    await settle()
    expect(sockets).toHaveLength(1)
    expect(sockets[0].sent.map((m) => m['conversationId'])).toEqual([CONVERSATION, other])

    sockets[0].deliver({
      type: 'events',
      conversationId: other,
      envelope: await device.sealEventPage(other, [], -1, 0),
    })
    sockets[0].deliver({
      type: 'events',
      conversationId: CONVERSATION,
      envelope: await device.sealEventPage(CONVERSATION, [deltaEvent(0)], 0, 1),
    })
    expect((await a).events).toHaveLength(1)
    expect((await b).events).toHaveLength(0)
  })

  it('marks an empty page held only when the app actually held the pull', async () => {
    const { device, client, sockets, advance } = await setup()

    const quick = client.getEvents(CONVERSATION, 9)
    await lastPull(() => sockets[0])
    sockets[0].deliver({
      type: 'events',
      conversationId: CONVERSATION,
      envelope: await device.sealEventPage(CONVERSATION, [], 9, 2),
    })
    expect((await quick).held).toBeUndefined()

    const slow = client.getEvents(CONVERSATION, 9)
    await settle()
    advance(MIN_HELD_MS)
    sockets[0].deliver({
      type: 'events',
      conversationId: CONVERSATION,
      envelope: await device.sealEventPage(CONVERSATION, [], 9, 2),
    })
    expect(await slow).toEqual({ events: [], cursor: 9, generation: 2, held: true })
  })

  it("answers the app's refusal of a conversation as the HTTP route's status", async () => {
    const { client, sockets } = await setup()

    const pending = client.getEvents(CONVERSATION, 0)
    await lastPull(() => sockets[0])
    sockets[0].deliver({
      type: 'error',
      conversationId: CONVERSATION,
      status: 404,
      reason: 'unknown-conversation',
    })

    const error = await pending.catch((e: unknown) => e)
    expect(error).toBeInstanceOf(RelayError)
    expect((error as RelayError).status).toBe(404)
  })

  it('falls back to HTTP when the upgrade is refused, and waits before dialling again', async () => {
    const { device, client, sockets, advance } = await setup({ autoAccept: false })
    let httpAsks = 0
    device.stub(`GET /v1/conversations/${CONVERSATION}/events`, async () => {
      httpAsks += 1
      return { body: await device.sealEventPage(CONVERSATION, [deltaEvent(5)], 5, 1) }
    })

    const first = client.getEvents(CONVERSATION, 4)
    await settle()
    sockets[0].refuse()
    expect((await first).events.map((e) => e.seq)).toEqual([5])
    expect(httpAsks).toBe(1)

    // Inside the cool-down: straight to HTTP, no second dial.
    await client.getEvents(CONVERSATION, 4)
    expect(sockets).toHaveLength(1)
    expect(httpAsks).toBe(2)

    // After it: the socket is tried again.
    advance(RETRY_BASE_MS)
    const third = client.getEvents(CONVERSATION, 4)
    await settle()
    expect(sockets).toHaveLength(2)
    sockets[1].accept()
    const pull = await lastPull(() => sockets[1])
    expect(pull['after']).toBe(4)
    sockets[1].deliver({
      type: 'events',
      conversationId: CONVERSATION,
      envelope: await device.sealEventPage(CONVERSATION, [deltaEvent(5)], 5, 1),
    })
    await third
    expect(httpAsks).toBe(2)
  })

  it('asks HTTP when the socket drops under a pull, and reconnects on the next one', async () => {
    const { device, client, sockets } = await setup()
    let httpAsks = 0
    device.stub(`GET /v1/conversations/${CONVERSATION}/events`, async () => {
      httpAsks += 1
      return { body: await device.sealEventPage(CONVERSATION, [deltaEvent(7)], 7, 1) }
    })

    const pending = client.getEvents(CONVERSATION, 6)
    await lastPull(() => sockets[0])
    sockets[0].drop()
    expect((await pending).events.map((e) => e.seq)).toEqual([7])
    expect(httpAsks).toBe(1)

    const next = client.getEvents(CONVERSATION, 7)
    await lastPull(() => sockets[1])
    expect(sockets).toHaveLength(2)
    sockets[1].deliver({
      type: 'events',
      conversationId: CONVERSATION,
      envelope: await device.sealEventPage(CONVERSATION, [deltaEvent(8)], 8, 1),
    })
    expect((await next).events.map((e) => e.seq)).toEqual([8])
  })

  it('opens a new socket when the session changes, since the old one sealed under old keys', async () => {
    const { client, sockets } = await setup()

    const first = client.getEvents(CONVERSATION, 0)
    await lastPull(() => sockets[0])
    const firstSession = sockets[0].protocols[1]

    await client.reopen()
    void client.getEvents(CONVERSATION, 0)
    await lastPull(() => sockets[1])

    expect(sockets[0].closed).toBe(true)
    expect(sockets[1].protocols[1]).not.toBe(firstSession)
    // The pull cut off by the switch is handed to HTTP rather than left hanging.
    await expect(first).resolves.toBeDefined()
  })

  it('refuses a socket that did not agree to our protocol', async () => {
    const { device, client, sockets } = await setup({ autoAccept: false })
    let httpAsks = 0
    device.stub(`GET /v1/conversations/${CONVERSATION}/events`, async () => {
      httpAsks += 1
      return { body: await device.sealEventPage(CONVERSATION, [], 0, 1) }
    })

    const pending = client.getEvents(CONVERSATION, 0)
    await settle()
    sockets[0].accept('something-else')
    await pending

    expect(sockets[0].closed).toBe(true)
    expect(sockets[0].sent).toEqual([])
    expect(httpAsks).toBe(1)
  })

  it('closing on purpose ends the pull with nothing to read and nothing asked of HTTP', async () => {
    const { device, client, sockets } = await setup()
    const received: InnerEvent[] = []
    const poller = new EventPoller({
      client,
      conversationId: CONVERSATION,
      onEvent: (event) => received.push(event),
      sleep: tick,
      hidden: () => false,
    })

    poller.start({ generation: 1, seq: 2 })
    await lastPull(() => sockets[0])
    const stopped = poller.stop()
    client.closeSocket()
    await stopped

    expect(sockets[0].closed).toBe(true)
    expect(received).toEqual([])
    expect(device.eventPolls).toEqual([])
  })
})
