// The sealed command path, end to end against a device that runs the real crypto (RLY-2-9).

import { describe, expect, it } from 'vitest'

import { RelayClient, RelayError } from './client'
import { DeviceDouble } from './deviceDouble'
import type { ConversationPromptCommand, InnerCommand, OuterEnvelope } from './protocol'
import { agreementClaimPayload } from './crypto/records'
import { importVerifyKey, unb64 } from './crypto/keys'
import { bs } from './crypto/wire'
import { open as openAead } from './crypto/envelope'
import { keyForDirection, type SessionKeys } from './crypto/session'

/** The nine AAD fields of README §2.1, in AAD byte order, plus the two that travel beside them. */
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

const CONVERSATION = 'conv_eBDSuDrJ2V6vMAmsykyHJg'

function prompt(device: DeviceDouble, text: string): ConversationPromptCommand {
  return {
    type: 'conversation.prompt',
    commandId: 'cmd_zGXqvyeSkOnjFVYyQRmpxw',
    clientRequestId: 'req_8Tdjvus_SJ8G80rLWleiEA',
    conversationId: CONVERSATION,
    generation: 1,
    issuedAtMs: device.nowMs,
    expectedRevision: 3,
    text,
  }
}

describe('RelayClient', () => {
  it('seals a conversation.prompt whose outer fields are the AAD set and whose signature verifies', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())
    const inner = prompt(device, '토큰 만료 시 재로그인 흐름을 정리해줘.')

    const answer = await client.sendCommand(inner, {
      commandId: inner.commandId,
      clientRequestId: inner.clientRequestId,
      targetDeviceId: device.deviceId,
      generation: inner.generation,
    })

    expect(answer.type).toBe('command.accepted')
    expect(device.received).toHaveLength(1)
    const sent = device.received[0]!

    // The envelope carries the AAD fields and nothing else that could be mistaken for one. The
    // device double already proved they *are* the AAD: it rebuilt the header from these values and
    // the AEAD opened, which it would not have done had one of them differed.
    expect(Object.keys(sent.frame.envelope).sort()).toEqual(
      [...AAD_FIELDS, 'ciphertext', 'signature'].sort(),
    )
    expect(sent.frame.envelope.deploymentId).toBe(device.deploymentId)
    expect(sent.frame.envelope.direction).toBe('browser-to-device')
    expect(sent.frame.envelope.conversationId).toBe(CONVERSATION)
    expect(sent.frame.envelope.seq).toBe(0)

    // §2.2: the four frame values also sit in the plaintext, and the app compares them.
    expect(sent.frame.binding).toEqual({
      commandId: inner.commandId,
      clientRequestId: inner.clientRequestId,
      targetDeviceId: device.deviceId,
      generation: 1,
    })
    expect(sent.inner).toMatchObject({
      type: 'conversation.prompt',
      commandId: inner.commandId,
      clientRequestId: inner.clientRequestId,
      conversationId: CONVERSATION,
      generation: 1,
      expectedRevision: 3,
      text: '토큰 만료 시 재로그인 흐름을 정리해줘.',
    })
  })

  it('never puts the prompt on the wire in the clear', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())
    const secret = 'RELAY-PLAINTEXT-CANARY'
    const inner = prompt(device, secret)

    await client.sendCommand(inner, {
      commandId: inner.commandId,
      clientRequestId: inner.clientRequestId,
      targetDeviceId: device.deviceId,
      generation: 1,
    })

    expect(JSON.stringify(device.received[0]!.frame)).not.toContain(secret)
  })

  it('shares one outbound counter across conversations, as §3.1 requires', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())

    for (const conversationId of [CONVERSATION, 'conv_Ftz1mYQ9SkyCe8T1hVbXfQ']) {
      const inner = { ...prompt(device, 'hi'), conversationId }
      await client.sendCommand(inner, {
        commandId: client.newId('cmd_'),
        clientRequestId: client.newId('req_'),
        targetDeviceId: device.deviceId,
        generation: 1,
      })
    }

    expect(device.received.map((r) => r.frame.envelope.seq)).toEqual([0, 1])
  })

  // S-19. The nonce is `direction ‖ seq`, so a `seq` repeated under one key is an AES-GCM nonce
  // reuse. A re-negotiation that lands while `sealCommand` waits for the identity must not hand the
  // new session's counter to a frame sealed under the old session's key.
  it('never repeats a seq under one key when a re-negotiation lands mid-seal', async () => {
    const device = await DeviceDouble.create()
    const deps = device.clientDeps()
    let hold: { reached: () => void; release: Promise<void> } | null = null
    const client = new RelayClient(device.pairing, {
      ...deps,
      identity: async (deploymentId) => {
        const gate = hold
        hold = null
        if (gate) {
          gate.reached()
          await gate.release
        }
        return deps.identity(deploymentId)
      },
    })
    const binding = () => ({
      commandId: client.newId('cmd_'),
      clientRequestId: client.newId('req_'),
      targetDeviceId: device.deviceId,
      generation: 1,
    })

    const first = await client.sealCommand(prompt(device, 'one'), binding())
    const oldKey = keyForDirection(
      (client as unknown as { session: { keys: SessionKeys } }).session.keys,
      'browser-to-device',
    )

    let release!: () => void
    const reached = new Promise<void>((reachedResolve) => {
      hold = { reached: reachedResolve, release: new Promise((r) => (release = r)) }
    })
    const pending = client.sealCommand(prompt(device, 'two'), binding())
    await reached // holding the old session, waiting for the identity
    await client.reopen()
    release()
    const second = await pending
    const third = await client.sealCommand(prompt(device, 'three'), binding())

    // Which key sealed a frame is read off the frame itself: does it open under the old one?
    const opensUnderOldKey = (f: { envelope: OuterEnvelope }) =>
      openAead(
        oldKey,
        { ...f.envelope, seq: BigInt(f.envelope.seq), expiresAtMs: BigInt(f.envelope.expiresAtMs) },
        unb64(f.envelope.ciphertext),
      ).then(
        () => true,
        () => false,
      )
    expect(await opensUnderOldKey(first)).toBe(true)
    expect(await opensUnderOldKey(second)).toBe(true)
    expect(await opensUnderOldKey(third)).toBe(false)
    // Two frames under the old key, so two different nonces.
    expect([first.envelope.seq, second.envelope.seq]).toEqual([0, 1])
    // The new session still starts its own counter at 0 (README §3.1).
    expect(third.envelope.seq).toBe(0)
  })

  it('re-opens the session once on 401 and then surfaces NEEDS_REAUTH', async () => {
    const device = await DeviceDouble.create()
    device.refuseSession = true
    const client = new RelayClient(device.pairing, device.clientDeps())

    const failure = await client.capabilities().catch((e: unknown) => e)

    expect(failure).toBeInstanceOf(RelayError)
    expect((failure as RelayError).code).toBe('NEEDS_REAUTH')
    // Exactly one re-open: the first handshake plus the retry, and no loop.
    expect(device.openCount).toBe(2)
    expect(client.needsReauth).toBe(true)
  })

  it('reports a blocked origin apart from a dead app', async () => {
    const device = await DeviceDouble.create()
    device.stub('GET /v1/capabilities', async () => ({ status: 403 }))
    const client = new RelayClient(device.pairing, device.clientDeps())

    const blocked = await client.capabilities().catch((e: unknown) => e)
    expect((blocked as RelayError).code).toBe('BLOCKED_ORIGIN')

    const dead = new RelayClient(device.pairing, {
      ...device.clientDeps(),
      fetch: () => Promise.reject(new TypeError('Failed to fetch')),
    })
    const failure = await dead.capabilities().catch((e: unknown) => e)
    expect((failure as RelayError).code).toBe('DISCONNECTED')
  })

  // RLY-4-1 결함 4. The keys derive from a transcript both sides build, so a wrong peer used to show
  // up as "AEAD opening failed" one call later — after this browser had already signed the
  // transcript and posted `/open`. The device's signature is checked first, so nothing is handed to
  // a peer that cannot prove it is the paired machine.
  it.each([
    ['signed by another key', 'wrong' as const],
    ['not signed at all', 'none' as const],
  ])('aborts the handshake when the challenge is %s', async (_label, mode) => {
    const device = await DeviceDouble.create()
    device.signChallengeAs = mode
    const client = new RelayClient(device.pairing, device.clientDeps())

    const failure = await client.ensureSession().catch((e: unknown) => e)

    expect(failure).toBeInstanceOf(RelayError)
    expect((failure as RelayError).code).toBe('PROTOCOL')
    expect(client.connected).toBe(false)
    // `/open` was never reached: `openCount` is bumped by the challenge, and the double only issues
    // a session id inside `/open`.
    expect(device.openCount).toBe(1)
    expect(device.received).toEqual([])
  })

  // 결함 6. The agreement key is what a later profile compromise would otherwise turn into every
  // past session key, because the device's half travels in the clear. One per handshake, and the
  // identity store no longer has a field for it.
  it('uses a fresh agreement key for every handshake', async () => {
    const device = await DeviceDouble.create()
    const offered: string[] = []
    const deps = device.clientDeps()
    const client = new RelayClient(device.pairing, {
      ...deps,
      fetch: async (input: RequestInfo | URL, init?: RequestInit) => {
        if (String(input).endsWith('/v1/connections/challenge')) {
          offered.push(
            (JSON.parse(String(init?.body)) as { browserAgreePublicJwk: { x: string } })
              .browserAgreePublicJwk.x,
          )
        }
        return deps.fetch(input, init)
      },
    })

    await client.ensureSession()
    await client.reopen()

    expect(offered).toHaveLength(2)
    expect(offered[0]).not.toBe(offered[1])
    // And it never became long-term state: the identity carries no agreement key to reuse.
    expect(Object.keys(device.identity)).not.toContain('agreeKeys')
  })

  // RLY-4-4. The app will not wrap a record key to a public key it has not verified, so the key has
  // to reach it — and it reaches it here, on the loopback, rather than through the relay (design
  // §7.2: 서버가 보내 준 공개 키만으로 새 상대를 자동 신뢰하지 않는다).
  it('publishes this browser record agreement key once the session is open', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())

    await client.ensureSession()

    const sent = device.received.filter((r) => r.inner.type === 'browser.register-agreement')
    expect(sent).toHaveLength(1)
    const inner = sent[0]!.inner as InnerCommand & { agreePublicJwk: { x: string }; claim: string }
    // The control conversation: this is about the browser, not about one conversation (§2.3).
    expect(inner.conversationId).toBe('-')
    expect(inner.agreePublicJwk).toEqual(device.identity.publicRecordAgreeJwk)
    // Not the session agreement key, which is fresh per handshake and never leaves as a claim.
    expect(inner.agreePublicJwk.x).not.toBe(device.identity.publicSignJwk.x)
    expect(unb64(inner.claim)).toHaveLength(64)
    // `browserKeyId` is the transport's to know, not the payload's to assert — one approved browser
    // must not be able to register a record-key recipient for another.
    expect(Object.keys(inner)).not.toContain('browserKeyId')

    // The claim verifies against this browser's identity key over the RECAGREE payload.
    const verifyKey = await importVerifyKey(device.identity.publicSignJwk)
    const payload = agreementClaimPayload(
      device.pairing.deploymentId,
      device.identity.browserKeyId,
      inner.agreePublicJwk as never,
    )
    expect(
      await crypto.subtle.verify(
        { name: 'ECDSA', hash: 'SHA-256' },
        verifyKey,
        bs(unb64(inner.claim)),
        bs(payload),
      ),
    ).toBe(true)
  })

  it('publishes it once per session, not once per call', async () => {
    // Idempotent for the app either way, but a command per `ensureSession` would put a write on
    // every read path for no gain.
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())

    await client.ensureSession()
    await client.ensureSession()
    expect(device.received.filter((r) => r.inner.type === 'browser.register-agreement')).toHaveLength(1)

    // A re-negotiation is a new session — the approval may have been revoked and re-granted — so it
    // is published again.
    await client.reopen()
    await client.ensureSession()
    expect(device.received.filter((r) => r.inner.type === 'browser.register-agreement')).toHaveLength(2)
  })

  it('keeps the session usable when the app refuses the agreement key', async () => {
    // Without it this browser simply gets no key envelopes and remote history stays unreadable. That
    // is a degraded state the UI renders; failing the session would take the *direct* connection
    // away too, and that one works.
    const device = await DeviceDouble.create()
    const deps = device.clientDeps()
    const client = new RelayClient(device.pairing, {
      ...deps,
      fetch: async (input, init) => {
        const url = new URL(String(input))
        if (url.pathname.includes('/commands')) return new Response('{}', { status: 403 })
        return deps.fetch(input, init)
      },
    })

    await client.ensureSession()
    // The session opened, and the failure did not propagate.
    expect(await client.publishAgreementKey()).toBe(false)
  })

  it('refuses an envelope minted for another deployment', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())
    await client.ensureSession()

    const envelope = await device.sealEvent(CONVERSATION, {
      type: 'runtime.error',
      conversationId: CONVERSATION,
      generation: 0,
      seq: 0,
      emittedAtMs: device.nowMs,
      code: 'x',
      message: 'x',
      fatal: false,
    })

    // D8: the same ciphertext, relabelled for another server, must not open here.
    const foreign = { ...envelope, deploymentId: 'https://issue.example-b.test' }
    await expect(client.openEvent(foreign)).rejects.toThrow(/another deployment/)
  })
})

// One test per sealed GET route, each sealing a body of exactly the shape README §8 fixes and
// asserting what the client makes of it. These are the contract: the loopback server (RLY-2-7)
// answers one envelope per GET whose plaintext is a *result object*, never a bare event, and a
// client that went back to reading bare events would still decrypt — it would just find nothing.
describe('RelayClient read routes (README §8)', () => {
  it('GET /v1/capabilities → { protocolVersions, appVersion, features, deploymentId, deviceId }', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())
    await client.ensureSession()
    device.stub('GET /v1/capabilities', async () => ({
      body: await device.seal('-', {
        protocolVersions: [1],
        appVersion: '0.3.1',
        features: { session: 'direct', folderPick: 'native' },
        deploymentId: device.deploymentId,
        deviceId: device.deviceId,
      }),
    }))

    const capabilities = await client.capabilities()

    expect(capabilities).toEqual({
      protocolVersions: [1],
      appVersion: '0.3.1',
      features: { session: 'direct', folderPick: 'native' },
      deploymentId: device.deploymentId,
      deviceId: device.deviceId,
    })
  })

  it('GET /v1/conversations → { conversations: [summary…] }', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())
    await client.ensureSession()
    device.conversations = [
      {
        conversationId: CONVERSATION,
        kind: 'issue',
        projectId: 'prj_1',
        issueCode: 'DEV-1284',
        revision: 4,
        generation: 1,
        updatedAt: 1789000130400,
        orgId: 'org_1',
        workspaceId: 'wsp_1',
        runnerId: 'rnr_1',
        model: 'claude-opus-5',
        mode: 'plan',
        title: 'DEV-1284 로그인 만료 처리',
        state: 'running',
      },
      // Not a row: no conversation id, so there is nothing to address it by.
      { kind: 'issue' },
    ]

    const rows = await client.listConversations()

    expect(rows).toHaveLength(1)
    expect(rows[0]).toMatchObject({
      conversationId: CONVERSATION,
      issueCode: 'DEV-1284',
      state: 'running',
      generation: 1,
      revision: 4,
    })
  })

  it('GET /v1/conversations/:id → { snapshot, cursor }', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())
    await client.ensureSession()
    device.stub(`GET /v1/conversations/${CONVERSATION}`, async () => ({
      body: await device.sealSnapshot(CONVERSATION, snapshotEvent(), 17),
    }))

    const read = await client.readConversation(CONVERSATION)

    expect(read.cursor).toBe(17)
    expect(read.snapshot.type).toBe('conversation.snapshot')
    expect(read.snapshot.revision).toBe(4)
  })

  it('GET /v1/conversations/:id answering a bare event is a protocol failure', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())
    await client.ensureSession()
    // The pre-RLY-2-7 shape. It decrypts, so nothing but the result-object check catches it.
    device.stub(`GET /v1/conversations/${CONVERSATION}`, async () => ({
      body: await device.sealEvent(CONVERSATION, snapshotEvent()),
    }))

    await expect(client.readConversation(CONVERSATION)).rejects.toThrow(/inner message is not/)
  })

  it('GET /v1/conversations/:id/events → { events, cursor, generation }', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())
    await client.ensureSession()
    let asked = ''
    device.stub(`GET /v1/conversations/${CONVERSATION}/events`, async (request) => {
      asked = request.query.get('after') ?? ''
      return { body: await device.sealEventPage(CONVERSATION, [deltaEvent(3), deltaEvent(4)], 4, 1) }
    })

    const page = await client.getEvents(CONVERSATION, 2)

    expect(asked).toBe('2')
    expect(page.cursor).toBe(4)
    expect(page.generation).toBe(1)
    expect(page.events.map((e) => e.seq)).toEqual([3, 4])
  })

  it('an empty events page is the long poll timing out, and still carries its cursor', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())
    await client.ensureSession()
    device.stub(`GET /v1/conversations/${CONVERSATION}/events`, async () => ({
      body: await device.sealEventPage(CONVERSATION, [], 9, 2),
    }))

    const page = await client.getEvents(CONVERSATION, 9)

    expect(page).toEqual({ events: [], cursor: 9, generation: 2 })
  })

  it("refuses an event page carrying another conversation's events", async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())
    await client.ensureSession()
    device.stub(`GET /v1/conversations/${CONVERSATION}/events`, async () => ({
      body: await device.sealEventPage(
        CONVERSATION,
        [{ ...deltaEvent(0), conversationId: 'conv_somebody_else' }],
        0,
        1,
      ),
    }))

    // The envelope no longer binds an event to a conversation, so the per-event check is the only
    // thing left standing between a mislabelled page and a timeline it does not belong to.
    await expect(client.getEvents(CONVERSATION, -1)).rejects.toThrow(/does not match/)
  })
})

function snapshotEvent(): Record<string, unknown> {
  return {
    type: 'conversation.snapshot',
    conversationId: CONVERSATION,
    generation: 1,
    seq: 17,
    emittedAtMs: 1789000130400,
    revision: 4,
    state: 'running',
    kind: 'issue',
    orgId: 'org_1',
    projectId: 'prj_1',
    issueCode: 'DEV-1284',
    workspaceId: 'wsp_1',
    runnerId: 'rnr_1',
    model: 'claude-opus-5',
    mode: 'plan',
    title: 'DEV-1284 로그인 만료 처리',
    turns: [],
    pendingPermissionIds: [],
    truncatedBeforeSeq: null,
  }
}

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
