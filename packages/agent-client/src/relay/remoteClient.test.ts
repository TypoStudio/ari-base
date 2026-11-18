// The server-relayed command path, against the Rust-generated record fixtures (RLY-4-5).
//
// The double runs the real record crypto with the key material in
// `desktop/protocol/fixtures/records/`, so "the browser sealed something the app can open" is asserted
// against bytes the app actually produced rather than against a stub of this file's own helpers.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { RelayError } from './client'
import { deriveRecordCommandKey } from './crypto/records'
import { b64 } from './crypto/keys'
import {
  FIXTURE_COMMAND_KEYS,
  FIXTURE_CONVERSATION,
  FIXTURE_DEPLOYMENT,
  FIXTURE_DEVICE_ID,
  FIXTURE_GENERATION,
  FIXTURE_RECORD_KEY,
  RemoteDouble,
} from './remoteDouble'
import {
  COMMAND_SEQ_STORAGE_PREFIX,
  RemoteRelayClient,
  takeCommandSeq,
} from './remoteClient'
import type { InnerCommand, InnerEvent } from './protocol'

/** The nine AAD fields of README §2.1, in AAD byte order. */
const AAD_FIELDS = [
  'protocolVersion',
  'deploymentId',
  'keyGeneration',
  'senderId',
  'targetId',
  'conversationId',
  'seq',
  'expiresAtMs',
  'direction',
]

/**
 * A `localStorage` that lives in the test, because the outbound command counter is deliberately
 * persisted (see `takeCommandSeq`) and node has no storage. Reassigned per test, which is also how
 * "a reloaded tab" is simulated below — same storage, new client.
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

beforeEach(() => {
  installStorage()
})

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('RemoteRelayClient — commands', () => {
  it('derives the same command key the Rust side pins in the fixture', async () => {
    // If this drifts, everything below would still pass against the double while failing against the
    // real app — the two implementations would simply be agreeing with themselves.
    const key = await deriveRecordCommandKey(FIXTURE_RECORD_KEY, {
      deploymentId: FIXTURE_DEPLOYMENT,
      conversationId: FIXTURE_CONVERSATION,
      keyGeneration: FIXTURE_GENERATION,
    })
    expect(b64(key)).toBe(FIXTURE_COMMAND_KEYS.browserToDevice)
  })

  it('seals a command the app can open and posts it with matching outer fields', async () => {
    const double = await RemoteDouble.create()
    const client = new RemoteRelayClient(double.target, double.clientDeps())
    const inner = prompt('토큰 만료 시 재로그인 흐름을 정리해줘.')

    const answer = await client.sendCommand(inner, bindingFor(inner))
    expect(answer.type).toBe('command.completed')

    // The app opened it — the double's `openCommand` runs the real AEAD with the derived key, so
    // this only holds if the browser sealed under the same key with the same AAD.
    expect(double.opened).toHaveLength(1)
    expect(double.opened[0]!.inner).toMatchObject({
      type: 'conversation.prompt',
      text: '토큰 만료 시 재로그인 흐름을 정리해줘.',
      commandId: inner.commandId,
    })

    const post = double.seen.find((r) => r.method === 'POST')!
    expect(post.path).toBe(`/agent/relay/conversations/${FIXTURE_CONVERSATION}/commands`)
    const body = post.body as Record<string, unknown>
    // README §6.1.1: the posted `envelope` is the whole frame — the signed binding has to travel
    // beside the outer envelope or the app cannot rebuild the signing transcript.
    const frame = body['envelope'] as { binding: Record<string, unknown>; envelope: Record<string, unknown> }
    expect(frame.binding).toMatchObject({
      commandId: inner.commandId,
      clientRequestId: inner.clientRequestId,
      targetDeviceId: FIXTURE_DEVICE_ID,
    })
    const envelope = frame.envelope

    // README §6.1: the six fields the server cross-checks have to agree with the body, or the real
    // service answers RELAY_TARGET_MISMATCH / RELAY_CONVERSATION_MISMATCH / RELAY_EXPIRY_MISMATCH.
    expect(body['deviceId']).toBe(FIXTURE_DEVICE_ID)
    expect(envelope['targetId']).toBe(FIXTURE_DEVICE_ID)
    expect(envelope['conversationId']).toBe(FIXTURE_CONVERSATION)
    expect(envelope['deploymentId']).toBe(FIXTURE_DEPLOYMENT)
    expect(body['expiresAtMs']).toBe(envelope['expiresAtMs'])
    expect(envelope['direction']).toBe('browser-to-device')

    // Commands keep direction tag 2; only the *key* differs on the relayed path.
    expect(Object.keys(envelope).sort()).toEqual([...AAD_FIELDS, 'ciphertext', 'signature'].sort())
  })

  it('posts the whole §2.2 frame, so the three signed values outside the envelope travel', async () => {
    // The regression test for a real break: `sendCommand` once posted `frame.envelope` and dropped
    // `frame.binding`. Three of the eight values the signature covers — `clientRequestId`,
    // `targetDeviceId`, `generation` — exist *only* in the binding, and the signature is checked
    // before the AEAD (README §5), so an app handed the bare envelope cannot verify at all. Nothing
    // caught it because the double consumed whatever this client produced.
    const double = await RemoteDouble.create()
    const client = new RemoteRelayClient(double.target, double.clientDeps())
    const inner = prompt('서명이 검증될 수 있어야 한다')

    await client.sendCommand(inner, bindingFor(inner))

    const post = double.seen.find((r) => r.method === 'POST')!
    const frame = (post.body as Record<string, unknown>)['envelope'] as Record<string, unknown>
    // A frame, not a bare envelope: `{ binding, envelope }`.
    expect(Object.keys(frame).sort()).toEqual(['binding', 'envelope'])

    const binding = frame['binding'] as Record<string, unknown>
    expect(Object.keys(binding).sort()).toEqual(
      ['clientRequestId', 'commandId', 'generation', 'targetDeviceId'].sort(),
    )
    expect(binding['clientRequestId']).toBe(inner.clientRequestId)
    expect(binding['targetDeviceId']).toBe(FIXTURE_DEVICE_ID)
    expect(binding['generation']).toBe(inner.generation)

    // And the app actually used them: the double refuses a frame whose binding is missing or
    // disagrees with the plaintext, so reaching `opened` means the eight signed values line up.
    expect(double.opened[0]!.binding).toMatchObject({
      commandId: inner.commandId,
      clientRequestId: inner.clientRequestId,
      targetDeviceId: FIXTURE_DEVICE_ID,
      generation: inner.generation,
    })
  })

  it('resolves on the app answer from the event stream, not on the enqueue response', async () => {
    // Design §8: a delivery confirmation is not an outcome. The double deliberately answers only on
    // the stream, so a transport that resolved on the POST would hang here rather than pass.
    const double = await RemoteDouble.create({
      answer: (inner) =>
        ({
          type: 'command.rejected',
          conversationId: inner.conversationId,
          generation: inner.generation,
          seq: 0,
          emittedAtMs: 1789000000000,
          commandId: inner.commandId,
          code: 'revision_conflict',
          message: 'another tab moved first',
          retryable: true,
          currentRevision: 9,
        }) as unknown as InnerEvent,
    })
    const client = new RemoteRelayClient(double.target, double.clientDeps())
    const inner = prompt('hello')

    const answer = await client.sendCommand(inner, bindingFor(inner))
    expect(answer.type).toBe('command.rejected')
    expect((answer as unknown as { code: string }).code).toBe('revision_conflict')
  })

  it('reports an unanswered command as DISCONNECTED rather than resolving it', async () => {
    // Remote access switched off on the target computer: the app is not polling, so the envelope
    // sits in the queue. That is 응답 없음, not a refusal.
    const double = await RemoteDouble.create({ answer: () => null, commandTimeoutMs: 50 })
    const client = new RemoteRelayClient(double.target, double.clientDeps())
    const inner = prompt('nobody is listening')

    await expect(client.sendCommand(inner, bindingFor(inner))).rejects.toMatchObject({
      code: 'DISCONNECTED',
    })
    // It was delivered — the server took it. What is missing is the app, which is the distinction
    // design §8 asks for and the reason this is not reported as a refusal.
    expect(double.seen.some((r) => r.method === 'POST')).toBe(true)
    expect(double.opened).toHaveLength(1)
  })
})

describe('RemoteRelayClient — control commands', () => {
  it('resolves a control command from the command row, which has no event stream', async () => {
    // `conversationId: "-"` (§2.3) has no conversation, so nothing is ever shared and no outcome can
    // appear on a stream. `GET …/commands/:commandId` is the only path, and it is why
    // `capabilities.get` over the relay is one round trip instead of a 60 s timeout.
    const double = await RemoteDouble.create()
    const client = new RemoteRelayClient(double.target, double.clientDeps())

    const table = await client.capabilities()
    expect(table.features).toBeTruthy()

    const read = double.seen.find((r) => r.method === 'GET' && r.path.includes('/commands/'))
    expect(read).toBeTruthy()
    // Required: the row is keyed `(org, device, commandId)` and authorisation runs through the
    // device, which is what makes the reserved `"-"` addressable at all.
    expect(read!.path).toContain(`deviceId=${encodeURIComponent(FIXTURE_DEVICE_ID)}`)
  })

  it('reports a control command the app never acked as 응답 없음', async () => {
    const double = await RemoteDouble.create({ withholdCommandResult: true, commandTimeoutMs: 50 })
    const client = new RemoteRelayClient(double.target, double.clientDeps())
    await expect(client.capabilities()).rejects.toMatchObject({ code: 'DISCONNECTED' })
  })
})

describe('RemoteRelayClient — record kind', () => {
  it('refuses a record whose outer kind disagrees with the one inside it', async () => {
    // The outer `kind` is the server's routing copy; the authenticated one is in the AAD and picks
    // the nonce tag. A server relabelling a snapshot as an event would otherwise send this reader to
    // tag 3 and produce an opaque decrypt failure instead of a clear refusal.
    const double = await RemoteDouble.create({ mislabelKind: 'snapshot' })
    const client = new RemoteRelayClient(double.target, double.clientDeps())
    await double.emit(turnEnded('turn_1'))

    await expect(client.getEvents(FIXTURE_CONVERSATION, -1)).rejects.toMatchObject({
      message: expect.stringContaining('not the one inside it'),
    })
  })
})

describe('RemoteRelayClient — record keys', () => {
  it('fetches key envelopes once per conversation and reuses them across events', async () => {
    const double = await RemoteDouble.create()
    const client = new RemoteRelayClient(double.target, double.clientDeps())
    for (let i = 0; i < 3; i++) {
      await double.emit(turnEnded(`turn_${i}`))
    }

    const page = await client.getEvents(FIXTURE_CONVERSATION, -1)
    expect(page.events).toHaveLength(3)
    // Three events, one generation, one fetch — not one per event.
    expect(double.keyEnvelopeFetches).toBe(1)

    await client.getEvents(FIXTURE_CONVERSATION, page.cursor)
    expect(double.keyEnvelopeFetches).toBe(1)
  })

  it('reads the record wire form — six fields, and the record key generation not the execution one', async () => {
    // RLY-4-3b's shape. A record is not a session envelope: no `direction`, no `expiresAtMs`, no
    // sender/target. This client once checked all three, and the test agreed with it because the
    // double emitted them too — so the form itself is pinned here, from the double's own output.
    const double = await RemoteDouble.create()
    const client = new RemoteRelayClient(double.target, double.clientDeps())
    await double.emit(turnEnded('turn_1'))

    const page = await client.getEvents(FIXTURE_CONVERSATION, -1)
    expect(page.events).toHaveLength(1)

    const row = (double as unknown as { events: Array<{ envelope: string; generation: number }> })
      .events[0]!
    const record = JSON.parse(row.envelope) as Record<string, unknown>
    expect(Object.keys(record).sort()).toEqual(
      ['ciphertext', 'conversationId', 'deploymentId', 'keyGeneration', 'kind', 'protocolVersion', 'seq'].sort(),
    )
    expect(record['direction']).toBeUndefined()
    expect(record['expiresAtMs']).toBeUndefined()

    // The two generations are different numbers on purpose: `keyGeneration` picks the record key,
    // the row's `generation` is the execution generation of README §4.3. Reading one for the other
    // silently selects the wrong key, so they must not be allowed to coincide in the fixture.
    expect(record['keyGeneration']).toBe(FIXTURE_GENERATION)
    expect(row.generation).not.toBe(FIXTURE_GENERATION)
  })

  it('opens a snapshot record, whose nonce tag differs from an event at the same seq', async () => {
    // `kind` is in the nonce (event = 3, snapshot = 4), so it has to come off the wire rather than
    // be assumed — assuming `event` opens one of the two and fails the other with no stated reason.
    const double = await RemoteDouble.create()
    const client = new RemoteRelayClient(double.target, double.clientDeps())
    await double.emit(snapshotEvent(), FIXTURE_GENERATION, 'snapshot')

    const page = await client.getEvents(FIXTURE_CONVERSATION, -1)
    expect(page.events[0]!.type).toBe('conversation.snapshot')
  })

  it('refuses a record whose key generation the browser holds no key for', async () => {
    // §7.2 rotates the generation when a browser is revoked, so "no key for generation N" is exactly
    // what a revoked browser sees for everything written after its revocation.
    const double = await RemoteDouble.create()
    const client = new RemoteRelayClient(double.target, double.clientDeps())
    await double.emit(turnEnded('turn_future'), FIXTURE_GENERATION + 1)

    await expect(client.getEvents(FIXTURE_CONVERSATION, -1)).rejects.toBeInstanceOf(RelayError)
    await expect(client.getEvents(FIXTURE_CONVERSATION, -1)).rejects.toMatchObject({
      message: expect.stringContaining(`generation ${FIXTURE_GENERATION + 1}`),
    })
  })

  it('reports a browser with no published record keys as NEEDS_REAUTH', async () => {
    // RLY-4-4's `plan_for_browser` answers an empty list rather than wrapping to a server-supplied
    // key, so this is the honest "approved to drive, not yet approved to read" state.
    const double = await RemoteDouble.create({ withholdKeys: true })
    const client = new RemoteRelayClient(double.target, double.clientDeps())
    await expect(client.getEvents(FIXTURE_CONVERSATION, -1)).resolves.toMatchObject({ events: [] })

    await double.emit(turnEnded('turn_1'))
    await expect(client.getEvents(FIXTURE_CONVERSATION, -1)).rejects.toMatchObject({
      code: 'NEEDS_REAUTH',
    })
  })
})

describe('RemoteRelayClient — nonce safety', () => {
  it('never reuses a command seq under one key generation, even across a reload', async () => {
    // The command key is derived from the record key, which survives a reload — so an in-memory
    // counter restarting at 0 would repeat an AEAD nonce under a live key. The counter is persisted
    // for exactly this reason; a new client over the same storage must not rewind it.
    const first = takeCommandSeq(FIXTURE_DEPLOYMENT, FIXTURE_CONVERSATION, FIXTURE_GENERATION)
    const second = takeCommandSeq(FIXTURE_DEPLOYMENT, FIXTURE_CONVERSATION, FIXTURE_GENERATION)
    expect(first).toBe(0)
    expect(second).toBe(1)

    const double = await RemoteDouble.create()
    const clientA = new RemoteRelayClient(double.target, double.clientDeps())
    const a = prompt('first')
    await clientA.sendCommand(a, bindingFor(a))

    // A brand-new client, same storage — the reload.
    const clientB = new RemoteRelayClient(double.target, double.clientDeps())
    const b = prompt('second')
    await clientB.sendCommand(b, bindingFor(b))

    const seqs = double.opened.map((c) => Number(c.envelope.seq))
    expect(new Set(seqs).size).toBe(seqs.length)
    expect(Math.min(...seqs)).toBeGreaterThan(second)
  })

  it('keys the counter by generation, so a rollover starts its own sequence', async () => {
    takeCommandSeq(FIXTURE_DEPLOYMENT, FIXTURE_CONVERSATION, 3)
    takeCommandSeq(FIXTURE_DEPLOYMENT, FIXTURE_CONVERSATION, 3)
    expect(takeCommandSeq(FIXTURE_DEPLOYMENT, FIXTURE_CONVERSATION, 4)).toBe(0)
    expect(localStorage.getItem(`${COMMAND_SEQ_STORAGE_PREFIX}${FIXTURE_DEPLOYMENT}|${FIXTURE_CONVERSATION}|3`)).toBe('2')
  })
})

describe('RemoteRelayClient — the canary', () => {
  it('puts no plaintext business field in any request body or path', async () => {
    const CANARY = 'CANARY-a7f3d92e-business-content'
    const double = await RemoteDouble.create()
    const client = new RemoteRelayClient(double.target, double.clientDeps())
    const inner = prompt(CANARY)

    await client.sendCommand(inner, bindingFor(inner))
    await double.emit(turnEnded(CANARY))
    await client.getEvents(FIXTURE_CONVERSATION, -1)
    await client.deleteConversation(FIXTURE_CONVERSATION)

    // Everything that went out, serialised the way a network log would see it.
    const wire = JSON.stringify(double.seen)
    expect(wire).not.toContain(CANARY)
    // And the app really did receive it — so the canary was carried, just never in the clear.
    expect((double.opened[0]!.inner as unknown as { text: string }).text).toBe(CANARY)
  })
})

describe('RemoteRelayClient — sharing', () => {
  it('returns the backup retention window from the delete route', async () => {
    const double = await RemoteDouble.create()
    const client = new RemoteRelayClient(double.target, double.clientDeps())
    const answer = await client.deleteConversation(FIXTURE_CONVERSATION)
    expect(answer.backupRetentionDays).toBe(30)
    expect(double.seen.some((r) => r.method === 'DELETE')).toBe(true)
  })
})

function snapshotEvent(): InnerEvent {
  return {
    type: 'conversation.snapshot',
    conversationId: FIXTURE_CONVERSATION,
    generation: 1,
    seq: 0,
    emittedAtMs: 1789000000000,
    revision: 4,
    state: 'idle',
    kind: 'issue',
    orgId: 'org_1',
    projectId: null,
    issueCode: null,
    workspaceId: 'wks_1',
    runnerId: 'run_1',
    model: 'm',
    mode: 'default',
    title: '제목',
    turns: [],
  } as unknown as InnerEvent
}

function turnEnded(turnId: string): InnerEvent {
  return {
    type: 'turn.ended',
    conversationId: FIXTURE_CONVERSATION,
    generation: 1,
    seq: 0,
    emittedAtMs: 1789000000000,
    turnId,
    outcome: 'completed',
    revision: 2,
  } as unknown as InnerEvent
}
