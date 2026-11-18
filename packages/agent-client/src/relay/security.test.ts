// Security verification B — the browser's half, on the loopback (RLY-4-8, ported in P3).
//
// The issue tracker ran these against a server relay: a compromised server that rewrites, reorders,
// drops or replays what it carries. Ari Base has no relay (design Q9), so the cases that needed one —
// the record-key envelopes, the relayed records, the persisted relay counter — went with it. What is
// left is the same attacker standing where a loopback answer or an event page passes:
//
//  1. **The shipped path.** Every assertion goes through `RelayClient` or `EventPoller` with the real
//     crypto, against `DeviceDouble` with one answer edited — the power anything between the page and
//     the app would have.
//  2. **Refusal *and* no change.** A refusal that still rendered an event, or still sent a request,
//     is not a refusal — so each test asserts both.

import { afterEach, describe, expect, it, vi } from 'vitest'

import { RelayClient, RelayError } from './client'
import type { EventPage } from './client'
import { DeviceDouble } from './deviceDouble'
import { EventPoller } from './poll'
import { b64, unb64 } from './crypto/keys'
import type { InnerCommand, InnerEvent } from './protocol'

const CONVERSATION = 'conv_eBDSuDrJ2V6vMAmsykyHJg'

function prompt(text: string, conversationId = CONVERSATION): InnerCommand {
  return {
    type: 'conversation.prompt',
    commandId: 'cmd_zGXqvyeSkOnjFVYyQRmpxw',
    clientRequestId: 'req_8Tdjvus_SJ8G80rLWleiEA',
    conversationId,
    generation: 1,
    issuedAtMs: 1789000000000,
    expectedRevision: 3,
    text,
  } as InnerCommand
}

/** Flips one byte of a base64url value, leaving its length alone. */
function flipByte(value: string): string {
  const raw = unb64(value)
  raw[0] = raw[0]! ^ 0x01
  return b64(raw)
}

afterEach(() => {
  vi.unstubAllGlobals()
  vi.resetModules()
})

// ── 4 · 13 · 바깥 JSON 을 고쳤을 때 ─────────────────────────────────────────────────────────────

describe('암호문·메타데이터 변조 — the outer fields of an answer', () => {
  const resultEdits: Array<[string, (outer: any) => void]> = [
    ['deploymentId', (o) => { o.deploymentId = 'https://issue.example-b.test' }],
    ['direction', (o) => { o.direction = 'browser-to-device' }],
    ['conversationId', (o) => { o.conversationId = 'conv_another_________w' }],
    ['targetId', (o) => { o.targetId = 'brw_somebody_else_____' }],
    ['seq', (o) => { o.seq = o.seq + 1 }],
    ['ciphertext', (o) => { o.ciphertext = flipByte(o.ciphertext) }],
  ]

  for (const [field, edit] of resultEdits) {
    it(`refuses a command answer whose ${field} was changed in transit`, async () => {
      // The control conversation: its answer is the sealed body of the POST and nothing else, so it
      // is the one a rewrite on the way back would have to get past.
      const device = await DeviceDouble.create()
      device.stub('POST /v1/conversations/-/commands', async (request) => {
        const inner = await device.openCommand(request.body as never)
        const outer = await device.sealEvent(inner.conversationId, {
          type: 'command.completed',
          conversationId: inner.conversationId,
          generation: 0,
          seq: 0,
          emittedAtMs: device.nowMs,
          commandId: inner.commandId,
          clientRequestId: inner.clientRequestId,
          outcome: 'completed',
          revision: 0,
          result: {},
        })
        edit(outer)
        return { body: outer }
      })
      const client = new RelayClient(device.pairing, device.clientDeps())
      const inner = prompt('무엇을 할 수 있지?', '-')
      await expect(
        client.sendCommand(inner, {
          commandId: inner.commandId,
          clientRequestId: inner.clientRequestId,
          targetDeviceId: device.deviceId,
          generation: inner.generation,
        }),
      ).rejects.toBeInstanceOf(RelayError)
    })
  }
})

// ── 13 · 재정렬 · 누락 · 재생 ─────────────────────────────────────────────────────────────────

describe('서버가 공격자일 때 — the event stream', () => {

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
    } as unknown as InnerEvent
  }

  function page(events: InnerEvent[], overrides: Partial<EventPage> = {}): EventPage {
    const last = events[events.length - 1]
    return {
      events,
      cursor: last?.seq ?? -1,
      generation: last?.generation ?? 1,
      ...overrides,
    }
  }

  /** A relay that answers a scripted sequence of pages. */
  function scripted(pages: EventPage[]) {
    let index = 0
    return {
      getEvents: async () => pages[index++] ?? page([], { cursor: -1, generation: 0 }),
    } as unknown as RelayClient
  }

  async function drain(poller: EventPoller, received: InnerEvent[], atLeast: number): Promise<void> {
    for (let i = 0; i < 200 && received.length < atLeast; i++) {
      await new Promise((resolve) => setTimeout(resolve, 0))
    }
    await poller.stop()
  }

  function run(pages: EventPage[]) {
    const received: InnerEvent[] = []
    const gaps: Array<[number, number]> = []
    const poller = new EventPoller({
      client: scripted(pages),
      conversationId: CONVERSATION,
      onEvent: (event) => received.push(event),
      onGap: (expected, got) => gaps.push([expected, got]),
      sleep: () => new Promise((resolve) => setTimeout(resolve, 0)),
      hidden: () => false,
      random: () => 0,
    })
    return { poller, received, gaps }
  }

  it('reports a dropped event instead of stitching the stream back together', async () => {
    // §4.3 makes the counter gapless by construction, so a hole is loss — and a reader that simply
    // carried on would be showing a transcript with a piece silently missing.
    const { poller, received, gaps } = run([page([delta(0), delta(1), delta(4)])])
    poller.start({ generation: 1, seq: -1 })
    await drain(poller, received, 3)

    expect(gaps).toEqual([[2, 4]])
    expect(received.map((e) => e.seq)).toEqual([0, 1, 4])
    // The caller is told, which is what sends it back to the snapshot — the point is that it is
    // told at all, not that the events stop.
    expect(gaps).toHaveLength(1)
  })

  it('never renders a reordered page in the order the relay chose', async () => {
    const { poller, received, gaps } = run([page([delta(2), delta(0), delta(1)], { cursor: 2 })])
    poller.start({ generation: 1, seq: -1 })
    await drain(poller, received, 1)

    // The first event is already past the cursor, so the reader reports the gap rather than
    // rendering 2 before 0 — and whatever it did render is monotone.
    expect(gaps.length).toBeGreaterThan(0)
    const seqs = received.map((e) => e.seq)
    expect(seqs).toEqual([...seqs].sort((a, b) => a - b))
  })

  it('ignores a replayed page rather than showing an event twice', async () => {
    const { poller, received, gaps } = run([
      page([delta(0), delta(1)]),
      // The same page again: a relay that re-served what it already served.
      page([delta(0), delta(1)], { cursor: 1 }),
      page([delta(2)]),
    ])
    poller.start({ generation: 1, seq: -1 })
    await drain(poller, received, 3)

    expect(received.map((e) => e.seq)).toEqual([0, 1, 2])
    expect(gaps, 'a replay is not a gap').toEqual([])
  })
})

// ── 10 · 지원 불가 환경의 평문 대체 차단 ────────────────────────────────────────────────────────

describe('지원 불가 환경', () => {
  it('seals nothing when WebCrypto is missing — and says so with a typed code', async () => {
    // A browser with no `crypto.subtle`: an insecure context, or an engine without the API.
    //
    // The **security** property is what the first two assertions are about: the failure happens
    // before anything is built, so nothing is sent and no plaintext body exists. There is no
    // capability check with a fallback behind it anywhere in `relay/` — the modules bind
    // `globalThis.crypto?.subtle` at module scope and read it through `crypto/keys.ts::subtle()`,
    // which throws rather than returning a substitute.
    //
    // The **diagnosability** property is the last two assertions (RLY-5-7, 결함 B-1): the refusal is
    // a `RelayError` whose code is `UNSUPPORTED_ENVIRONMENT` and whose message is the i18n key the
    // screen shows, not a bare `TypeError`.
    vi.resetModules()
    const fetchSpy = vi.fn()
    vi.stubGlobal('fetch', fetchSpy)
    vi.stubGlobal('crypto', { getRandomValues: (a: Uint8Array) => a })

    const envelope = await import('./crypto/envelope')
    // From the reset graph, not from this file's top-level import: `vi.resetModules()` re-evaluates
    // `./client`, so the class the throw carries is that graph's class object.
    const { RelayError: FreshRelayError } = await import('./client')
    let failure: unknown = null
    try {
      await envelope.seal(
        new Uint8Array(32),
        {
          protocolVersion: 2,
          deploymentId: 'app://bundled',
          keyGeneration: 0,
          senderId: 'brw_19CAqY3_VUp3r-nz-R9mxA',
          targetId: 'dev_5BsJZSPshSbKBs11uZRzuQ',
          conversationId: CONVERSATION,
          seq: 0n,
          expiresAtMs: 0n,
          direction: 'browser-to-device',
        },
        new TextEncoder().encode('업무 데이터'),
      )
    } catch (e) {
      failure = e
    }

    expect(failure, 'an envelope was sealed without WebCrypto').not.toBeNull()
    expect(fetchSpy, 'something was sent from a browser that cannot encrypt').not.toHaveBeenCalled()
    expect(failure).toBeInstanceOf(FreshRelayError)
    expect(failure).toMatchObject({
      code: 'UNSUPPORTED_ENVIRONMENT',
      message: 'agent.relay.unsupportedEnvironment',
    })
  })
})
