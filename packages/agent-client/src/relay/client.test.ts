// The sealed command path, end to end against a device that runs the real crypto (RLY-2-9).

import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'

import { acceptInboundSeq, INBOUND_SEQ_WINDOW, RelayClient, RelayError } from './client'
import { DeviceDouble } from './deviceDouble'
import { isFeatureEvent, type ConversationPromptCommand, type OuterEnvelope } from './protocol'
import { unb64 } from './crypto/keys'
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

function runtimeError(device: DeviceDouble) {
  return {
    type: 'runtime.error',
    conversationId: CONVERSATION,
    generation: 0,
    seq: 0,
    emittedAtMs: device.nowMs,
    code: 'x',
    message: 'x',
    fatal: false,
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

  // S-19's remainder (review §3.3, plan §4.3). `postCommand` sealed under one session and then read
  // the session again for the header, so a re-negotiation landing mid-seal sent a frame sealed under
  // the old keys with the new session's id — which the app cannot open. The header must name the
  // session whose key sealed the frame.
  it('names in the header the session whose key sealed the frame, when a re-negotiation lands mid-seal', async () => {
    const device = await DeviceDouble.create()
    const deps = device.clientDeps()
    let hold: { reached: () => void; release: Promise<void> } | null = null
    const posted: { session: string; keyGeneration: number }[] = []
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
      fetch: async (input, init) => {
        if (String(input).includes('/commands')) {
          const headers = init?.headers as Record<string, string>
          const frame = JSON.parse(String(init?.body)) as { envelope: OuterEnvelope }
          posted.push({ session: headers['X-Agent-Session']!, keyGeneration: frame.envelope.keyGeneration })
        }
        return deps.fetch(input, init)
      },
    })
    await client.ensureSession()
    const firstSession = (client as unknown as { session: { id: string } }).session.id

    let release!: () => void
    const reached = new Promise<void>((reachedResolve) => {
      hold = { reached: reachedResolve, release: new Promise((r) => (release = r)) }
    })
    const inner = prompt(device, 'mid-seal')
    const sending = client.sendCommand(inner, {
      commandId: inner.commandId,
      clientRequestId: inner.clientRequestId,
      targetDeviceId: device.deviceId,
      generation: inner.generation,
    })
    await reached // sealing under the first session, waiting for the identity
    await client.reopen()
    release()

    // The app opened the command: no BLOCKED_ORIGIN, no AEAD failure on its side.
    await expect(sending).resolves.toMatchObject({ type: 'command.accepted' })
    // The first POST named the session it was sealed under. That session is gone, so the app answered
    // 401 and the command was resealed under the new one — same `commandId` (§3.4).
    expect(posted[0]!.session).toBe(firstSession)
    expect(posted.at(-1)!.session).not.toBe(firstSession)
    expect(device.received.map((r) => r.inner.commandId)).toEqual([inner.commandId])
  })

  // Review §6: the version and direction checks of `openInner` had no test. Both are refused before
  // the AEAD, so the message says which check it was.
  it.each([1, 3])('refuses an envelope of protocolVersion %i', async (version) => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())
    await client.ensureSession()
    const envelope = await device.sealEvent(CONVERSATION, runtimeError(device))

    await expect(client.openEvent({ ...envelope, protocolVersion: version })).rejects.toThrow(
      /unsupported protocolVersion/,
    )
    // The untouched envelope opens, so the refusal is about the version.
    await expect(client.openEvent(envelope)).resolves.toMatchObject({ type: 'runtime.error' })
  })

  // S-32: the app checks the `seq` of every frame it receives; the page checks the `seq` of every
  // envelope it opens. An envelope opened once does not open again under the same session.
  it('refuses an envelope it has already opened', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())
    await client.ensureSession()
    const envelope = await device.sealEvent(CONVERSATION, runtimeError(device))

    await expect(client.openEvent(envelope)).resolves.toMatchObject({ type: 'runtime.error' })
    await expect(client.openEvent(envelope)).rejects.toThrow(/already opened/)
  })

  // Answers come back on separate requests, so two envelopes sealed one after the other may arrive
  // in the other order: both open.
  it('opens envelopes that arrive out of order', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())
    await client.ensureSession()
    const first = await device.sealEvent(CONVERSATION, runtimeError(device))
    const second = await device.sealEvent(CONVERSATION, runtimeError(device))

    await expect(client.openEvent(second)).resolves.toMatchObject({ type: 'runtime.error' })
    await expect(client.openEvent(first)).resolves.toMatchObject({ type: 'runtime.error' })
    await expect(client.openEvent(first)).rejects.toThrow(/already opened/)
  })

  // A forged `seq` fails the AEAD before it is recorded, so it cannot push the window forward and
  // turn every genuine envelope after it into a "replay".
  it('does not let an envelope that fails to open move the window', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())
    await client.ensureSession()
    const envelope = await device.sealEvent(CONVERSATION, runtimeError(device))

    await expect(client.openEvent({ ...envelope, seq: Number.MAX_SAFE_INTEGER })).rejects.toThrow(/AEAD/)
    await expect(client.openEvent(envelope)).resolves.toMatchObject({ type: 'runtime.error' })
  })

  // A new session has new keys, and its envelopes are numbered from 0 again.
  it('starts the window over with a new session', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())
    await client.ensureSession()
    await expect(client.openEvent(await device.sealEvent(CONVERSATION, runtimeError(device)))).resolves.toBeTruthy()
    await client.reopen()
    const again = await device.sealEvent(CONVERSATION, runtimeError(device))
    expect(again.seq).toBe(0)
    await expect(client.openEvent(again)).resolves.toMatchObject({ type: 'runtime.error' })
  })

  it('keeps a window of inbound seqs below the highest', () => {
    const inbound = { highest: -1n, seen: new Set<bigint>() }
    const window = BigInt(INBOUND_SEQ_WINDOW)
    acceptInboundSeq(inbound, 0n)
    acceptInboundSeq(inbound, window + 5n)
    expect(inbound.highest).toBe(window + 5n)
    // Inside the window and not seen: opens. At or past its lower edge: refused.
    acceptInboundSeq(inbound, 6n)
    expect(() => acceptInboundSeq(inbound, 5n)).toThrow(/already opened/)
    expect(() => acceptInboundSeq(inbound, 1n)).toThrow(/already opened/)
    expect(() => acceptInboundSeq(inbound, 6n)).toThrow(/already opened/)
    // What fell out of the window is not kept.
    expect(inbound.seen.has(0n)).toBe(false)
    expect(inbound.seen.size).toBe(2)
  })

  it('refuses an envelope that claims the browser-to-device direction', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())
    await client.ensureSession()
    const envelope = await device.sealEvent(CONVERSATION, runtimeError(device))

    await expect(
      client.openEvent({ ...envelope, direction: 'browser-to-device' }),
    ).rejects.toThrow(/not device-to-browser/)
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
        protocolVersions: [2],
        appVersion: '0.3.1',
        features: { session: 'direct', folderPick: 'native' },
        // README §3.8 — the names this app decodes; anything but a string is dropped.
        commands: ['capabilities.get', 7, 'board.card.list'],
        deploymentId: device.deploymentId,
        deviceId: device.deviceId,
      }),
    }))

    const capabilities = await client.capabilities()

    expect(capabilities).toEqual({
      protocolVersions: [2],
      appVersion: '0.3.1',
      features: { session: 'direct', folderPick: 'native' },
      commands: ['capabilities.get', 'board.card.list'],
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

  // README §4.5 — the app adds a feature's events to a page only for a client that names the feature,
  // and moves the cursor past them either way. The double answers as the app does, from the fixture the
  // app's own route test reads (`protocol/fixtures/feature/pages/events-after.json`).
  it("asks for a feature's events only with that feature's prefix, and an old client's cursor still moves", async () => {
    const fixture = JSON.parse(
      readFileSync(new URL('../../../../protocol/fixtures/feature/pages/events-after.json', import.meta.url), 'utf8'),
    ) as {
      label: string
      after: number
      plain: { events: unknown[]; cursor: number; generation: number }
      optedIn: { events: unknown[]; cursor: number; generation: number }
    }
    const read = async (options: { featurePrefix?: string }) => {
      const device = await DeviceDouble.create()
      const client = new RelayClient(device.pairing, device.clientDeps(), options)
      await client.ensureSession()
      const asked: (string | null)[] = []
      device.stub(`GET /v1/conversations/${CONVERSATION}/events`, async ({ query }) => {
        asked.push(query.get('feature'))
        const page = query.get('feature') === fixture.label ? fixture.optedIn : fixture.plain
        return { body: await device.sealEventPage(CONVERSATION, page.events, page.cursor, page.generation) }
      })
      return { client, page: await client.getEvents(CONVERSATION, fixture.after), asked }
    }

    // Built before the feature (or for another one): no feature event, and the cursor is past it.
    for (const options of [{}, { featurePrefix: 'cards' }]) {
      const { page, asked } = await read(options)
      expect(page.events.map((e) => e.type)).toEqual(['conversation.delta'])
      expect(page.cursor).toBe(fixture.plain.cursor)
      expect(asked).toEqual([options.featurePrefix ?? null])
    }

    // Built with the feature's prefix: it asks, and the feature's event is handed on and narrowed.
    const { client, page, asked } = await read({ featurePrefix: fixture.label })
    expect(asked).toEqual([fixture.label])
    expect(page.events.map((e) => e.type)).toEqual(['conversation.delta', 'board.card.moved'])
    expect(page.cursor).toBe(fixture.optedIn.cursor)
    const feature = page.events[1]!
    expect(isFeatureEvent(feature, client.featurePrefix)).toBe(true)
    expect(isFeatureEvent(page.events[0]!, client.featurePrefix)).toBe(false)
    if (isFeatureEvent(feature, client.featurePrefix)) expect(feature['cardId']).toBe('card-7')
  })

  // A page that does carry an unnamed type is still refused: the client never handles what it cannot name.
  it('still refuses a feature event it was not built to read', async () => {
    const moved = (
      JSON.parse(
        readFileSync(new URL('../../../../protocol/fixtures/feature/board.card.moved.json', import.meta.url), 'utf8'),
      ) as { inner: Record<string, unknown> }
    ).inner
    const device = await DeviceDouble.create()
    const plain = new RelayClient(device.pairing, device.clientDeps())
    await plain.ensureSession()
    device.stub(`GET /v1/conversations/${CONVERSATION}/events`, async () => ({
      body: await device.sealEventPage(CONVERSATION, [deltaEvent(3), moved], 121, 1),
    }))
    await expect(plain.getEvents(CONVERSATION, 2)).rejects.toThrow(/unknown inner event type/)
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
