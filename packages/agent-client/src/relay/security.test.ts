// Security verification B — the browser's half (RLY-4-8).
//
// Design §9's last paragraph is a list of things the **remote** path must refuse, and three of them
// can only be shown from inside a browser: that the relay cannot substitute the key the app wrapped
// a conversation's records to, that a rewritten outer envelope is refused rather than opened, and
// that a server which reorders, drops or replays the event stream is detected rather than believed.
//
// The rules of the file are `security_local.rs`'s, unchanged:
//
//  1. **The shipped path.** Every assertion goes through `RemoteRelayClient` or `EventPoller` with
//     the real record crypto, against the Rust-generated fixtures in
//     `desktop/protocol/fixtures/records/`. The server is `RemoteDouble` with one field edited, which
//     is exactly the power a compromised relay has.
//  2. **Refusal *and* no change.** A refusal that still rendered an event, or still sent a request,
//     is not a refusal — so each test asserts both.
//
// `remoteClient.test.ts` owns the happy path and `crypto/records.test.ts` owns the envelope format
// at the byte level; neither is repeated here. What is here is the attacker.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { RelayError } from './client'
import type { EventPage, RelayClient } from './client'
import { EventPoller } from './poll'
import { b64, unb64 } from './crypto/keys'
import {
  FIXTURE_CONVERSATION,
  FIXTURE_DEPLOYMENT,
  FIXTURE_DEVICE_ID,
  FIXTURE_GENERATION,
  FIXTURE_RECORD_KEY,
  RemoteDouble,
} from './remoteDouble'
import { COMMAND_SEQ_STORAGE_PREFIX, RemoteRelayClient } from './remoteClient'
import type { InnerCommand, InnerEvent } from './protocol'

/** The strings that must never appear in anything that leaves the tab. */
const PROMPT_CANARY = 'CANARY-PROMPT-9d41e7a2-토큰-만료-재로그인'
const TOKEN_CANARY = 'itk_CANARY0TOKEN_c2VjcmV0LXZhbHVl'

/**
 * A `localStorage` that lives in the test. The outbound command counter is deliberately persisted
 * (`takeCommandSeq`), so a reload is "same storage, new client" — which is how the nonce test below
 * simulates one.
 */
function installStorage(): Storage {
  const map = new Map<string, string>()
  const storage = {
    get length() {
      return map.size
    },
    key: (i: number) => [...map.keys()][i] ?? null,
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => void map.set(k, String(v)),
    removeItem: (k: string) => void map.delete(k),
    clear: () => map.clear(),
  } as unknown as Storage
  vi.stubGlobal('localStorage', storage)
  return storage
}

function prompt(text: string, conversationId = FIXTURE_CONVERSATION): InnerCommand {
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

function bindingFor(inner: InnerCommand) {
  return {
    commandId: inner.commandId,
    clientRequestId: inner.clientRequestId,
    targetDeviceId: FIXTURE_DEVICE_ID,
    generation: inner.generation,
  }
}

function turnEnded(turnId: string): InnerEvent {
  return {
    type: 'turn.ended',
    conversationId: FIXTURE_CONVERSATION,
    generation: 1,
    seq: 0,
    emittedAtMs: 1789000000000,
    turnId,
    reason: 'completed',
  } as unknown as InnerEvent
}

/**
 * The double's dependency set with one answer edited on the way out — a relay that changes what it
 * carries. `edit` gets the parsed JSON and may return a replacement.
 */
function tamperedDeps(double: RemoteDouble, match: (path: string) => boolean, edit: (body: any) => any) {
  const deps = double.clientDeps()
  return {
    ...deps,
    getJson: async <T,>(path: string): Promise<T> => {
      const answer = (await deps.getJson(path)) as any
      return (match(path) ? edit(answer) : answer) as T
    },
  }
}

/** Flips one byte of a base64url value, leaving its length alone. */
function flipByte(value: string): string {
  const raw = unb64(value)
  raw[0] = raw[0]! ^ 0x01
  return b64(raw)
}

beforeEach(() => {
  installStorage()
})

afterEach(() => {
  vi.unstubAllGlobals()
  vi.resetModules()
})

// ── 3 · 키 바꿔치기 (C5-iii) ────────────────────────────────────────────────────────────────────

describe('키 바꿔치기 — the key envelope the relay delivers', () => {
  // Every field of the envelope is either signed by the app's identity key or bound into the AAD,
  // so each of these is one byte the relay could change and one refusal it has to hit. The
  // assertion is always the same pair: the read fails, and no event is rendered.
  const edits: Array<[string, (envelope: any) => void]> = [
    ['the signature', (e) => { e.signature = flipByte(e.signature) }],
    ['the wrapped key', (e) => { e.ciphertext = flipByte(e.ciphertext) }],
    ['the nonce', (e) => { e.nonce = flipByte(e.nonce) }],
    ["the app's agreement key", (e) => { e.appAgreementPublicKey = { ...e.appAgreementPublicKey, x: flipByte(e.appAgreementPublicKey.x) } }],
    ['the recipient browser key id', (e) => { e.browserKeyId = 'brw_somebody_else_____' }],
    ['the key generation', (e) => { e.keyGeneration = e.keyGeneration + 1 }],
    ['the conversation it is for', (e) => { e.conversationId = 'conv_another_________w' }],
    ['the protocol version', (e) => { e.protocolVersion = 2 }],
  ]

  for (const [what, edit] of edits) {
    it(`refuses an envelope whose ${what} the relay changed, and renders nothing`, async () => {
      const double = await RemoteDouble.create()
      const client = new RemoteRelayClient(
        double.target,
        tamperedDeps(double, (path) => path.includes('/key-envelopes'), (body) => {
          for (const envelope of body.keyEnvelopes) edit(envelope)
          return body
        }),
      )
      await double.emit(turnEnded('turn_1'))

      await expect(client.getEvents(FIXTURE_CONVERSATION, -1)).rejects.toBeInstanceOf(RelayError)
      // And the untampered double does open it, so the refusal is about the edit.
      const honest = new RemoteRelayClient(double.target, double.clientDeps())
      await expect(honest.getEvents(FIXTURE_CONVERSATION, -1)).resolves.toMatchObject({
        events: [expect.objectContaining({ type: 'turn.ended' })],
      })
    })
  }

  it('refuses an envelope signed by a key that is not the app it paired with', async () => {
    // The substitution that matters most: a relay that produced its **own** envelope, correctly
    // formed, wrapped to this browser's real agreement key. The signature is by the app's identity
    // key — the one the SAS approved — and a relay does not have it.
    const double = await RemoteDouble.create()
    const foreign = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, true, ['sign', 'verify'])
    const foreignJwk = await crypto.subtle.exportKey('jwk', foreign.publicKey)

    const client = new RemoteRelayClient(
      { ...double.target, devicePublicJwk: foreignJwk as never },
      double.clientDeps(),
    )
    await double.emit(turnEnded('turn_1'))

    await expect(client.getEvents(FIXTURE_CONVERSATION, -1)).rejects.toBeInstanceOf(RelayError)
  })
})

// ── 4 · 13 · 서버가 바깥 JSON 을 고쳤을 때 ───────────────────────────────────────────────────────

describe('암호문·메타데이터 변조 — the outer fields the relay routes on', () => {
  const recordEdits: Array<[string, (record: any) => void]> = [
    ['deploymentId', (r) => { r.deploymentId = 'https://issue.example-b.test' }],
    ['conversationId', (r) => { r.conversationId = 'conv_another_________w' }],
    ['keyGeneration', (r) => { r.keyGeneration = r.keyGeneration + 1 }],
    ['seq', (r) => { r.seq = r.seq + 1 }],
    ['kind', (r) => { r.kind = 'snapshot' }],
    ['ciphertext', (r) => { r.ciphertext = flipByte(r.ciphertext) }],
    ['protocolVersion', (r) => { r.protocolVersion = 2 }],
  ]

  for (const [field, edit] of recordEdits) {
    it(`refuses a record whose ${field} was changed in transit, and returns no event`, async () => {
      const double = await RemoteDouble.create()
      const client = new RemoteRelayClient(
        double.target,
        tamperedDeps(double, (path) => path.includes('/events'), (body) => {
          body.events = body.events.map((row: any) => {
            const record = JSON.parse(row.envelope)
            edit(record)
            return { ...row, envelope: JSON.stringify(record) }
          })
          return body
        }),
      )
      await double.emit(turnEnded('turn_1'))

      await expect(client.getEvents(FIXTURE_CONVERSATION, -1)).rejects.toBeInstanceOf(RelayError)
    })
  }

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
      // The control conversation, because that is the one whose answer comes back through the
      // command row rather than through the event stream (§2.3) — and it is the first thing a
      // relayed session sends, so it is the first thing a relay could rewrite.
      const double = await RemoteDouble.create({ commandTimeoutMs: 50 })
      const client = new RemoteRelayClient(
        double.target,
        tamperedDeps(double, (path) => path.includes('/commands/'), (body) => {
          if (!body.resultEnvelope) return body
          const outer = JSON.parse(body.resultEnvelope)
          edit(outer)
          return { ...body, resultEnvelope: JSON.stringify(outer) }
        }),
      )
      const inner = prompt('무엇을 할 수 있지?', '-')
      await expect(client.sendCommand(inner, bindingFor(inner))).rejects.toBeInstanceOf(RelayError)
    })
  }
})

// ── 13 · 서버가 공격자일 때: 재정렬 · 누락 · 재생 ───────────────────────────────────────────────

describe('서버가 공격자일 때 — the event stream', () => {
  const CONVERSATION = FIXTURE_CONVERSATION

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

// ── 5 · nonce 재사용 방지 (브라우저 쪽) ─────────────────────────────────────────────────────────

describe('nonce 재사용 방지', () => {
  it('gives no two relayed commands the same (key generation, seq), across a reload', async () => {
    // The command key is derived from the record key, which a reload re-fetches unchanged. An
    // in-memory counter would therefore hand out `seq = 0` again under a live key: one key, one
    // nonce, two plaintexts. The reservation is in `localStorage` for exactly this reason.
    const double = await RemoteDouble.create()

    const first = new RemoteRelayClient(double.target, double.clientDeps())
    const a = prompt('첫 번째')
    await first.sendCommand(a, bindingFor(a))

    // A new client over the same storage — the reload. Nothing else is shared.
    const second = new RemoteRelayClient(double.target, double.clientDeps())
    const b = prompt('두 번째')
    await second.sendCommand(b, bindingFor(b))

    const third = new RemoteRelayClient(double.target, double.clientDeps())
    const c = prompt('세 번째')
    await third.sendCommand(c, bindingFor(c))

    const nonces = double.opened.map((command) => `${command.envelope.keyGeneration}|${command.envelope.seq}`)
    expect(nonces).toHaveLength(3)
    expect(new Set(nonces).size).toBe(3)

    // And the reservation really is what did it — the counter on disk moved with every send.
    const key = `${COMMAND_SEQ_STORAGE_PREFIX}${FIXTURE_DEPLOYMENT}|${FIXTURE_CONVERSATION}|${FIXTURE_GENERATION}`
    expect(Number(localStorage.getItem(key))).toBe(3)
  })
})

// ── 1 · 평문·원본 키 부재 (브라우저 쪽) ─────────────────────────────────────────────────────────

describe('평문·원본 키 부재', () => {
  it('puts no prompt, no record key and no account token in any request the relay sees', async () => {
    const double = await RemoteDouble.create()
    const client = new RemoteRelayClient(double.target, double.clientDeps())
    const inner = prompt(PROMPT_CANARY)

    await client.sendCommand(inner, bindingFor(inner))
    await double.emit(turnEnded(PROMPT_CANARY))
    await client.getEvents(FIXTURE_CONVERSATION, -1)
    await client.deleteConversation(FIXTURE_CONVERSATION)

    const wire = JSON.stringify(double.seen)
    for (const [what, needle] of [
      ['the prompt text', PROMPT_CANARY],
      ['the account token', TOKEN_CANARY],
      ['the record key (base64url)', b64(FIXTURE_RECORD_KEY)],
      ['the inner type field', '"type"'],
      ['the inner text field', '"text"'],
    ] as Array<[string, string]>) {
      expect(wire, `${what} reached the relay`).not.toContain(needle)
    }

    // And the app really did receive it — the canary travelled, just never in the clear.
    expect((double.opened[0]!.inner as unknown as { text: string }).text).toBe(PROMPT_CANARY)
  })
})

// ── 10 · 지원 불가 환경의 평문 대체 차단 ────────────────────────────────────────────────────────

describe('지원 불가 환경', () => {
  it('sends nothing when WebCrypto is missing — and says so with a typed code', async () => {
    // A browser with no `crypto.subtle`: an insecure context, or an engine without the API.
    //
    // The **security** property is what the first two assertions are about: the failure happens
    // before anything is built, so nothing is sent and no plaintext body exists. There is still no
    // capability check with a fallback behind it anywhere in `agent/relay` — the modules bind
    // `globalThis.crypto?.subtle` at module scope and read it through `crypto/keys.ts::subtle()`,
    // which throws rather than returning a substitute.
    //
    // The **diagnosability** property is the last two assertions and is what RLY-5-7 fixed
    // (결함 B-1 of `docs/relay-security-verification.md`): the refusal is a `RelayError` whose code
    // is `UNSUPPORTED_ENVIRONMENT` and whose message is the i18n key the screen shows, so
    // `relay-browser-support.md`'s "차단되면 이유를 표시한다" can actually be satisfied. Before the
    // fix this was a bare `TypeError`.
    vi.resetModules()
    const fetchSpy = vi.fn()
    vi.stubGlobal('fetch', fetchSpy)
    vi.stubGlobal('crypto', { getRandomValues: (a: Uint8Array) => a })

    const records = await import('./crypto/records')
    // From the reset graph, not from this file's top-level import: `vi.resetModules()` re-evaluates
    // `./errors`, so the class the throw carries is that graph's class object and not the one this
    // module closed over. Comparing against the wrong one would fail for a reason that has nothing
    // to do with the behaviour under test.
    const { RelayError: FreshRelayError } = await import('./client')
    let failure: unknown = null
    try {
      await records.sealRecord(FIXTURE_RECORD_KEY, {
        protocolVersion: 1,
        deploymentId: FIXTURE_DEPLOYMENT,
        conversationId: FIXTURE_CONVERSATION,
        keyGeneration: FIXTURE_GENERATION,
        seq: 0n,
        kind: 'event',
      }, new TextEncoder().encode('업무 데이터'))
    } catch (e) {
      failure = e
    }

    expect(failure, 'a record was sealed without WebCrypto').not.toBeNull()
    expect(fetchSpy, 'something was sent from a browser that cannot encrypt').not.toHaveBeenCalled()
    // 결함 B-1, fixed in RLY-5-7: a code a screen can switch on, and a message it can translate.
    expect(failure).toBeInstanceOf(FreshRelayError)
    expect(failure).toMatchObject({
      code: 'UNSUPPORTED_ENVIRONMENT',
      message: 'agent.relay.unsupportedEnvironment',
    })
  })

  it('refuses to seal a command when the record key is not available, rather than sending one in the clear', async () => {
    // The other half of the same rule, and the one that can actually be observed at runtime: a
    // browser the app has not granted records to has no key to seal under, and the answer is a
    // typed refusal with nothing sent — not a plaintext body.
    const double = await RemoteDouble.create({ withholdKeys: true })
    const client = new RemoteRelayClient(double.target, double.clientDeps())
    const inner = prompt(PROMPT_CANARY)

    await expect(client.sendCommand(inner, bindingFor(inner))).rejects.toMatchObject({
      code: 'NEEDS_REAUTH',
    })
    expect(double.seen.filter((r) => r.method === 'POST')).toHaveLength(0)
    expect(JSON.stringify(double.seen)).not.toContain(PROMPT_CANARY)
  })
})
