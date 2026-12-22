// The transport over the loopback relay, and the target store that chooses it (RLY-2-9).

import { readFileSync } from 'node:fs'

import { beforeEach, describe, expect, it } from 'vitest'

import { RelayClient } from '../relay/client'
import { DeviceDouble, RELAY_LOCAL_CAPABILITIES } from '../relay/deviceDouble'
import { CONTROL_CONVERSATION_ID } from '../relay/protocol'
import { clearPathScopes } from '../relay/transportShared'
import {
  AgentFeatureUnsupportedError,
  ATTACHMENT_CHUNK_BYTES,
  LocalRelayTransport,
  permissionRequestOf,
  RelayCommandRejectedError,
} from './LocalRelayTransport'
import type { AgentSession, SessionStreamEvent } from './AgentTransport'
import { FakeTarget } from '../stores/fakeTarget'
import { SessionStore, type ToolFinished } from '../stores/sessionStore'
import { fold, itemsOf, normalizeEvent, type SessionItem } from '../stores/timeline'

async function transportOver(device: DeviceDouble): Promise<LocalRelayTransport> {
  return new LocalRelayTransport(new RelayClient(device.pairing, device.clientDeps()))
}

const WORKSPACE_ID = 'wks_OLe8tU4HoS9xjMAJuz16yA'
const CONVERSATION_ID = 'conv_eBDSuDrJ2V6vMAmsykyHJg'

/**
 * A target computer that answers the 작업 group (RLY-3-4).
 *
 * `answer` decides per command: a result object, or a `{ reject }` that comes back as a real
 * `command.rejected` — the codes are the whole subject of these tests, so they have to travel the
 * way the app sends them rather than being thrown locally. Returns the inner commands received.
 */
function taskStub(
  device: DeviceDouble,
  answer: (inner: Record<string, unknown>) => unknown,
): Record<string, unknown>[] {
  const sent: Record<string, unknown>[] = []
  device.stub('POST /v1/conversations/-/commands', async (request) => {
    const inner = (await device.openCommand(request.body as never)) as unknown as Record<
      string,
      unknown
    >
    sent.push(inner)
    const outcome = answer(inner) as { reject?: { code: string; message: string } } | unknown
    const base = {
      conversationId: CONTROL_CONVERSATION_ID,
      generation: 0,
      seq: 0,
      emittedAtMs: 1789000130400,
      commandId: inner['commandId'],
      clientRequestId: inner['clientRequestId'],
    }
    const reject = (outcome as { reject?: { code: string; message: string } })?.reject
    return {
      body: await device.sealEvent(
        CONTROL_CONVERSATION_ID,
        reject
          ? { ...base, type: 'command.rejected', ...reject, currentRevision: null, retryable: false }
          : { ...base, type: 'command.completed', outcome: 'ok', revision: 0, result: outcome },
      ),
    }
  })
  return sent
}

// ── 첨부 helpers (RLY-3-5) ───────────────────────────────────────────────────

/**
 * A target computer that answers the `attachment.*` group, on both paths it uses.
 *
 * The recorded command carries the `route` it arrived on under that key — not `path`, which is a
 * field name the contract itself uses — because "which route" is half of what these tests are
 * about: the upload has its own, and it is the only one whose body cap is raised.
 */
function attachmentStub(
  device: DeviceDouble,
  answer: (inner: Record<string, unknown>) => unknown = () => ({}),
): Record<string, unknown>[] {
  const sent: Record<string, unknown>[] = []
  const serve = async (request: { path: string; body: unknown }) => {
    const inner = (await device.openCommand(request.body as never)) as unknown as Record<
      string,
      unknown
    >
    sent.push({ ...inner, route: request.path })
    const outcome = answer(inner)
    const conversationId = inner['conversationId'] as string
    const base = {
      conversationId,
      generation: (inner['generation'] as number) ?? 0,
      seq: 0,
      emittedAtMs: 1789000130400,
      commandId: inner['commandId'],
      clientRequestId: inner['clientRequestId'],
    }
    const reject = (outcome as { reject?: { code: string; message: string } })?.reject
    return {
      body: await device.sealEvent(
        conversationId,
        reject
          ? { ...base, type: 'command.rejected', ...reject, currentRevision: null, retryable: false }
          : { ...base, type: 'command.completed', outcome: 'ok', revision: 0, result: outcome },
      ),
    }
  }
  for (const path of [
    `POST /v1/conversations/${CONVERSATION_ID}/attachments`,
    `POST /v1/conversations/${CONTROL_CONVERSATION_ID}/attachments`,
    `POST /v1/conversations/${CONTROL_CONVERSATION_ID}/commands`,
    `POST /v1/conversations/${CONVERSATION_ID}/commands`,
  ]) {
    device.stub(path, serve)
  }
  return sent
}

/** Bytes as the palette's drop handler produces them: standard base64, via `btoa`. */
function toBase64(bytes: Uint8Array): string {
  let binary = ''
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000))
  }
  return btoa(binary)
}

/** The inverse of what the transport puts on the wire. */
function fromBase64Url(data: string): Uint8Array {
  const padded = data.replace(/-/g, '+').replace(/_/g, '/')
  const binary = atob(padded + '='.repeat((4 - (padded.length % 4)) % 4))
  const out = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i)
  return out
}

/** Computed here independently of the transport, so the assertion is not the code under test. */
async function sha256Base64Url(bytes: Uint8Array): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes as BufferSource))
  let binary = ''
  for (const b of digest) binary += String.fromCharCode(b)
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '')
}

describe('LocalRelayTransport', () => {
  // RLY-5-1. A conversation's revision, generation, pending permissions and event cursor now live in
  // a module-level scope keyed by `(deployment, device)` so that a path switch keeps them
  // (`transportShared.ts`). Every test here builds a transport for the same pair, so without this
  // each one would inherit the last one's conversation — which is the behaviour the switch needs and
  // exactly not the behaviour a test wants.
  beforeEach(() => {
    clearPathScopes()
  })

  it('maps GET /v1/capabilities onto the AgentFeature table', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)

    const capabilities = await transport.capabilities()

    expect(capabilities.protocolVersions).toEqual([2])
    expect(capabilities.features.session).toBe('direct')
    expect(capabilities.features.folderPick).toBe('native')
    expect(capabilities.features.workspaces).toBe('direct')
    expect(capabilities.features.sessionDelete).toBe('direct')
    // P4 applies `instructions` and adds the tool host and accounts rows (README §3.2, §8).
    expect(capabilities.features.instructions).toBe('direct')
    expect(capabilities.features.tools).toBe('direct')
    expect(capabilities.features.accounts).toBe('native')
  })

  it('takes a row the app did not answer for as unsupported, and ignores a row it does not know', async () => {
    const device = await DeviceDouble.create()
    device.features = { session: 'direct', git: 'direct' }
    const transport = await transportOver(device)

    const { features } = await transport.capabilities()

    // A feature the app did not answer for is not assumed to work.
    expect(features.workspaces).toBe('unsupported')
    // A module this build does not have (design §12.2) is not a key of the table.
    expect(Object.keys(features)).not.toContain('git')
    expect(Object.keys(features).sort()).toEqual(
      Object.keys(RELAY_LOCAL_CAPABILITIES).sort(),
    )
  })

  /**
   * The parity check that makes the tests above worth anything (RLY-3-11, D-2).
   *
   * RLY-3-10 found the device double answering a feature table that differed from the shipped app's
   * on six keys, so `expect(supports('projects')).toBe('unsupported')` passed while the real app
   * said `direct` and three transport methods threw. Both sides now read
   * `protocol/fixtures/capabilities/capabilities.json`, which `app/src-tauri/src/base/capabilities.rs` writes, so
   * a capability that is not true of the app cannot be asserted here.
   */
  it('answers the same feature table the app does, key for key', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)

    const fixture = JSON.parse(
      readFileSync(
        new URL('../../../../protocol/fixtures/capabilities/capabilities.json', import.meta.url),
        'utf8',
      ),
    ) as { features: Record<string, string> }

    // The double is the app's table, not a copy of it.
    expect(device.capabilitiesBody()['features']).toEqual(fixture.features)
    expect(RELAY_LOCAL_CAPABILITIES).toEqual(fixture.features)

    // And the transport reads every one of those keys through, rather than defaulting some of them
    // to `unsupported` because its own `AgentFeature` list has drifted from the app's.
    const { features } = await transport.capabilities()
    for (const [key, support] of Object.entries(fixture.features)) {
      expect(features[key as keyof typeof features]).toBe(support)
    }
  })

  it('throws a typed refusal for what it cannot do, never a silent no-op', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)

    const native: [() => Promise<unknown>, string][] = [
      [() => transport.pickFolder(), 'folderPick'],
      // `pickFiles` is `attachment.pick`, and its refusal is the app answering
      // `native_confirm_required`, which the attachment tests below assert. `authenticateSession`
      // is still one: a CLI login happens in that computer's own window and there is no command.
      [() => transport.authenticateSession('s', 'm'), 'runnerSecrets'],
    ]
    for (const [call, feature] of native) {
      const error = await call().catch((e: unknown) => e)
      expect(error).toBeInstanceOf(AgentFeatureUnsupportedError)
      expect(error).toMatchObject({
        feature,
        support: 'native',
        // The message is the i18n key: the thrower knows the reason, the screen knows the words.
        message: 'agent.target.needsTargetComputer',
      })
    }

    // Nothing else is refused this way: every other member is a command or a read route.
  })

  // P4 plan §4.3 — `agent.transcript`'s reads: the fixture snapshot's turns, then the history pages
  // from its `historyBefore`. A read only: no poll loop starts and the timeline's paging cursor
  // does not move.
  it('reads the routes as turns for a transcript, following nothing', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const { inner } = JSON.parse(
      readFileSync(new URL('../../../../protocol/fixtures/conversation.snapshot.json', import.meta.url), 'utf8'),
    ) as { inner: Record<string, unknown> }
    const conversationId = inner['conversationId'] as string
    device.stub(`GET /v1/conversations/${conversationId}`, async () => ({
      body: await device.sealSnapshot(conversationId, inner, inner['seq'] as number),
    }))
    device.stub(`GET /v1/conversations/${conversationId}/history`, async (request) => ({
      body: await device.seal(conversationId, {
        turns: [{ turnId: 'turn_older1', role: 'user', startedAtMs: 1, endedAtMs: 2, text: `before ${request.query.get('seq')}` }],
        before: null,
      }),
    }))

    const first = await transport.readTurns(conversationId)
    expect(first.turns).toEqual(inner['turns'])
    expect(first.before).toEqual(inner['historyBefore'])
    expect(first.cut).toBe(inner['truncatedBeforeSeq'] !== null)
    const older = await transport.readTurns(conversationId, first.before!)
    expect(older).toEqual({ turns: [expect.objectContaining({ text: `before ${(inner['historyBefore'] as { seq: number }).seq}` })], before: null })

    expect(device.eventPolls).toEqual([])
    // The timeline's own older-page cursor was never set by these reads.
    expect(await transport.readOlderTranscript(conversationId)).toEqual({ text: '', more: false })
  })

  it('opens a snapshot from the protocol fixture and maps it to the store shape', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    // Read rather than imported: the fixtures are the contract's, shared with the Rust side, and
    // they live outside this package's source tree.
    const { inner } = JSON.parse(
      readFileSync(
        new URL('../../../../protocol/fixtures/conversation.snapshot.json', import.meta.url),
        'utf8',
      ),
    ) as { inner: Record<string, unknown> }
    const conversationId = inner['conversationId'] as string

    // The fixtures are schema examples, not ciphertexts, so the device seals this one for real —
    // the point is that what the app would send opens here and lands in the store's shape.
    // README §8: one envelope per GET, and its plaintext is `{ events, cursor, generation }`.
    let served = false
    device.stub(`GET /v1/conversations/${conversationId}/events`, async () => {
      if (served) return { body: await device.sealEventPage(conversationId, [], -1, 0) }
      served = true
      const seq = inner['seq'] as number
      const generation = inner['generation'] as number
      return { body: await device.sealEventPage(conversationId, [inner], seq, generation) }
    })

    const updates: AgentSession[] = []
    const stop = await transport.subscribe('session/update', conversationId, (session) => {
      if (session) updates.push(session)
    })
    for (let tick = 0; tick < 200 && !updates.length; tick++) {
      await new Promise((resolve) => setTimeout(resolve, 1))
    }
    stop()
    await transport.dispose()

    expect(updates[0]).toMatchObject({
      id: conversationId,
      runnerId: 'rnr_8_YKxGubwT9Py97i4qTakQ',
      model: 'claude-opus-5',
      workspaceId: 'wks_Dv9-WBNZPiULBKiZyhDXkQ',
      status: 'running',
      title: '로그인 만료 처리',
      // The domain object comes back exactly as `conversation.start` carried it (design §5.2).
      context: inner['context'],
      lastActivityAt: 1789000130000,
      permissionMode: 'plan',
      server: device.deploymentId,
    })
    expect(Object.keys(updates[0]!)).not.toContain('issueCode')
    // The transcript the session store replays is built from the same snapshot.
    device.stub(`GET /v1/conversations/${conversationId}`, async () => ({
      body: await device.sealSnapshot(conversationId, inner, inner['seq'] as number),
    }))
    const transcript = await transport.readSessionTranscript(conversationId, 0)
    const lines = transcript.split('\n').map((line) => JSON.parse(line) as Record<string, unknown>)
    // IST-37 — the question, then the answer's `parts` as the live view drew them: text, a finished
    // call (its result, without the output), a call with no result yet, and text again.
    expect(lines.map((l) => l.channel)).toEqual(['user', 'assistant', 'tool-call', 'tool-result', 'tool-call', 'assistant'])
    expect(lines[1]).toMatchObject({ text: '먼저 authService 의 만료 판정을 확인합니다.' })
    expect(lines[2]).toMatchObject({ toolUseId: 'toolu_01AuthReadX', toolName: 'Read', truncated: false })
    expect(lines[3]).toEqual({ type: 'relay', channel: 'tool-result', toolUseId: 'toolu_01AuthReadX', ok: true, text: '' })
    expect(lines[4]).toMatchObject({ toolUseId: 'toolu_01BuildRunY', truncated: true })
    expect(lines[5]).toMatchObject({ text: '빌드해 보겠습니다.', streamId: 'turn_qfZyml9VRL9QpLdoQ0P5cQ:assistant' })
    // IST-26 — keyed like a live delta of the same turn, so a turn split by a history page (or
    // still streaming) joins one bubble.
    expect(JSON.parse(transcript.split('\n')[0]!)).toMatchObject({
      type: 'relay',
      channel: 'user',
      streamId: 'cmd_zGXqvyeSkOnjFVYyQRmpxw:user',
    })

    // The fixture's `historyBefore` is where the older pages start, and each answer's `before`
    // is where the next one does; `null` ends it without another request.
    const asked: (string | null)[][] = []
    device.stub(`GET /v1/conversations/${conversationId}/history`, async (request) => {
      asked.push([request.query.get('generation'), request.query.get('seq')])
      const first = asked.length === 1
      return {
        body: await device.seal(conversationId, {
          turns: [
            {
              turnId: first ? 'turn_older2' : 'turn_older1',
              role: 'assistant',
              startedAtMs: 1,
              endedAtMs: 2,
              text: first ? '두 번째' : '첫 번째',
            },
          ],
          before: first ? { generation: 0, seq: 7 } : null,
        }),
      }
    })
    const page1 = await transport.readOlderTranscript(conversationId)
    expect(page1.more).toBe(true)
    const lines1 = page1.text.split('\n').map((line) => JSON.parse(line) as Record<string, unknown>)
    expect(lines1[0]).toMatchObject({ text: '두 번째', streamId: 'turn_older2:assistant' })
    // The divider a live end draws. Untimed: older events exist, so this turn's start may lie there.
    expect(lines1[1]).toEqual({ type: 'result', is_error: false, subtype: 'completed', turnId: 'turn_older2' })
    const page2 = await transport.readOlderTranscript(conversationId)
    expect(page2.more).toBe(false)
    const lines2 = page2.text.split('\n').map((line) => JSON.parse(line) as Record<string, unknown>)
    expect(lines2[0]).toMatchObject({ text: '첫 번째' })
    // The start is on screen, so the answer is timed: from 1 to 2.
    expect(lines2[1]).toMatchObject({ type: 'result', turnId: 'turn_older1', durationMs: 1 })
    expect(await transport.readOlderTranscript(conversationId)).toEqual({ text: '', more: false })
    expect(asked).toEqual([
      ['0', '412'],
      ['0', '7'],
    ])
  })

  // RLY-2-10. The stores render CLI-shaped frames, so what matters about the live stream is not
  // that the events arrive but that they arrive in a shape `normalizeEvent` can read. Driven
  // through the real poll loop and the real AEAD, because a hand-built payload would prove only
  // that the mapper was called with what the test already believed.
  it('publishes live events in the shape the session store normalizes', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const conversationId = 'conv_live_stream_check'
    const base = { conversationId, generation: 1, emittedAtMs: 1789000130400 }
    const stream = [
      { ...base, seq: 0, type: 'conversation.delta', turnId: 'turn_1', channel: 'assistant', textDelta: '확인' },
      { ...base, seq: 1, type: 'conversation.delta', turnId: 'turn_1', channel: 'assistant', textDelta: '하겠습니다.' },
      {
        ...base,
        seq: 2,
        type: 'turn.ended',
        turnId: 'turn_1',
        commandId: 'cmd_1',
        outcome: 'completed',
        revision: 4,
      },
      {
        ...base,
        seq: 3,
        type: 'command.rejected',
        commandId: 'cmd_other_tab',
        clientRequestId: 'req_other_tab',
        code: 'lease_inactive',
        message: 'lease expired',
        currentRevision: 4,
        retryable: false,
      },
    ]
    let served = false
    device.stub(`GET /v1/conversations/${conversationId}/events`, async () => {
      if (served) return { body: await device.sealEventPage(conversationId, [], 3, 1) }
      served = true
      return { body: await device.sealEventPage(conversationId, stream, 3, 1) }
    })

    const events: SessionStreamEvent[] = []
    const updates: AgentSession[] = []
    const stopEvents = await transport.subscribe('session/event', conversationId, (e) => {
      if (e) events.push(e)
    })
    const stopUpdates = await transport.subscribe('session/update', conversationId, (s) => {
      if (s) updates.push(s)
    })
    for (let tick = 0; tick < 300 && events.length < 4; tick++) {
      await new Promise((resolve) => setTimeout(resolve, 1))
    }
    stopEvents()
    stopUpdates()
    await transport.dispose()

    // Two deltas of one turn share a stream id, which is what makes them one growing paragraph
    // in the timeline rather than a bubble per token.
    expect(events[0]!.event).toEqual({
      type: 'relay',
      channel: 'assistant',
      text: '확인',
      streamId: 'turn_1:assistant',
    })
    expect(events[1]!.event).toMatchObject({ text: '하겠습니다.', streamId: 'turn_1:assistant' })
    // The turn boundary the transcript draws its divider on.
    expect(events[2]!.event).toEqual({ type: 'result', is_error: false, subtype: 'completed', turnId: 'turn_1' })
    // A refusal of a command this tab never sent still has to be readable — with its code, which
    // is the only part that says what to do about it.
    expect(events[3]!.event).toMatchObject({
      type: 'relay',
      channel: 'rejected',
      code: 'lease_inactive',
    })
    // Every payload is stamped with the deployment, which is what the store filters on.
    expect(events.every((e) => e.server === device.deploymentId)).toBe(true)
    expect(updates.at(-1)).toMatchObject({ status: 'idle' })
  })

  // A turn that failed (the model timed out, its answer was cut) is a row of the timeline, not an
  // ended conversation: the chat must not say "이 세션은 끝났습니다" when the next message just works.
  it('leaves the conversation idle after a failed turn, and ends it only on a fatal error', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const conversationId = 'conv_failed_turn_check'
    const base = { conversationId, generation: 1, emittedAtMs: 1789000130400 }
    const stream = [
      { ...base, seq: 0, type: 'turn.started', turnId: 'turn_1', commandId: 'cmd_1', role: 'assistant', revision: 2 },
      { ...base, seq: 1, type: 'runtime.error', code: 'model_error', message: '모델이 제한 시간 안에 응답하지 않았습니다.', fatal: false, commandId: 'cmd_1' },
      { ...base, seq: 2, type: 'turn.ended', turnId: 'turn_1', commandId: 'cmd_1', outcome: 'failed', revision: 3 },
    ]
    let served = false
    device.stub(`GET /v1/conversations/${conversationId}/events`, async () => {
      if (served) return { body: await device.sealEventPage(conversationId, [], 2, 1) }
      served = true
      return { body: await device.sealEventPage(conversationId, stream, 2, 1) }
    })
    const events: SessionStreamEvent[] = []
    const updates: AgentSession[] = []
    const stopEvents = await transport.subscribe('session/event', conversationId, (e) => {
      if (e) events.push(e)
    })
    const stopUpdates = await transport.subscribe('session/update', conversationId, (s) => {
      if (s) updates.push(s)
    })
    for (let tick = 0; tick < 300 && events.length < 2; tick++) {
      await new Promise((resolve) => setTimeout(resolve, 1))
    }
    stopEvents()
    stopUpdates()
    await transport.dispose()

    expect(events.map((e) => e.event)).toMatchObject([
      { type: 'raw', text: expect.stringContaining('모델이 제한 시간 안에 응답하지 않았습니다.') },
      { type: 'result', is_error: true, subtype: 'failed', turnId: 'turn_1' },
    ])
    expect(updates.at(-1)).toMatchObject({ status: 'idle' })
  })

  // How long an answer took, by the app's clock: from the question being recorded (just before
  // the turn it starts) to the turn's end. A turn with no question seen is timed from its own start.
  it('times each answer from its question to the end of its turn', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const conversationId = 'conv_answer_time'
    const base = { conversationId, generation: 1 }
    const stream = [
      { ...base, seq: 0, emittedAtMs: 1_000, type: 'conversation.delta', turnId: 'cmd_q', channel: 'user', textDelta: '물어볼게요' },
      { ...base, seq: 1, emittedAtMs: 1_400, type: 'turn.started', turnId: 'turn_1', commandId: 'cmd_q', role: 'assistant', revision: 2 },
      { ...base, seq: 2, emittedAtMs: 2_000, type: 'conversation.delta', turnId: 'turn_1', channel: 'assistant', textDelta: '답' },
      { ...base, seq: 3, emittedAtMs: 13_600, type: 'turn.ended', turnId: 'turn_1', commandId: 'cmd_q', outcome: 'completed', revision: 3 },
      { ...base, seq: 4, emittedAtMs: 20_000, type: 'turn.started', turnId: 'turn_2', commandId: 'cmd_r', role: 'assistant', revision: 4 },
      { ...base, seq: 5, emittedAtMs: 20_500, type: 'turn.ended', turnId: 'turn_2', commandId: 'cmd_r', outcome: 'interrupted', revision: 5 },
      // An end whose start this tab never saw comes untimed.
      { ...base, seq: 6, emittedAtMs: 30_000, type: 'turn.ended', turnId: 'turn_0', commandId: 'cmd_s', outcome: 'completed', revision: 6 },
    ]
    let served = false
    device.stub(`GET /v1/conversations/${conversationId}/events`, async () => {
      if (served) return { body: await device.sealEventPage(conversationId, [], 6, 1) }
      served = true
      return { body: await device.sealEventPage(conversationId, stream, 6, 1) }
    })
    const ends: Record<string, unknown>[] = []
    const stop = await transport.subscribe('session/event', conversationId, (e) => {
      if (e?.event.type === 'result') ends.push(e.event)
    })
    for (let tick = 0; tick < 300 && ends.length < 3; tick++) {
      await new Promise((resolve) => setTimeout(resolve, 1))
    }
    stop()
    await transport.dispose()

    expect(ends).toEqual([
      { type: 'result', is_error: false, subtype: 'completed', turnId: 'turn_1', durationMs: 12_600 },
      { type: 'result', is_error: false, subtype: 'interrupted', turnId: 'turn_2', durationMs: 500 },
      { type: 'result', is_error: false, subtype: 'completed', turnId: 'turn_0' },
    ])
  })

  it('draws a timed divider after each ended answer of a restored transcript, once per turn', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const { inner: fixture } = JSON.parse(
      readFileSync(new URL('../../../../protocol/fixtures/conversation.snapshot.json', import.meta.url), 'utf8'),
    ) as { inner: Record<string, unknown> }
    const conversationId = fixture['conversationId'] as string
    // The newest page starts in the middle of `turn_cut`, whose start is on the older page.
    const inner = {
      ...fixture,
      historyBefore: { generation: 0, seq: 50 },
      turns: [
        { turnId: 'turn_cut', role: 'assistant', startedAtMs: 900, endedAtMs: 1_000, text: '끝', outcome: 'completed' },
        { turnId: 'cmd_q', role: 'user', startedAtMs: 2_000, endedAtMs: 2_000, text: '질문' },
        { turnId: 'turn_a', role: 'assistant', startedAtMs: 2_300, endedAtMs: 6_000, text: '답', outcome: 'failed' },
        { turnId: 'cmd_r', role: 'user', startedAtMs: 7_000, endedAtMs: 7_000, text: '또 질문' },
        { turnId: 'turn_b', role: 'assistant', startedAtMs: 7_100, endedAtMs: null, text: '쓰는 중' },
      ],
    }
    device.stub(`GET /v1/conversations/${conversationId}`, async () => ({
      body: await device.sealSnapshot(conversationId, inner, inner['seq'] as number),
    }))
    device.stub(`GET /v1/conversations/${conversationId}/history`, async () => ({
      body: await device.seal(conversationId, {
        turns: [
          { turnId: 'cmd_p', role: 'user', startedAtMs: 100, endedAtMs: 100, text: '처음' },
          { turnId: 'turn_cut', role: 'assistant', startedAtMs: 150, endedAtMs: 1_000, text: '시작', outcome: 'completed' },
        ],
        before: null,
      }),
    }))
    const parse = (text: string) => text.split('\n').map((line) => JSON.parse(line) as Record<string, unknown>)

    const newest = parse(await transport.readSessionTranscript(conversationId, 0)).filter((l) => l.type === 'result')
    expect(newest).toEqual([
      // Its start is before this page: a divider, untimed.
      { type: 'result', is_error: false, subtype: 'completed', turnId: 'turn_cut' },
      // From the question (2,000) to the end (6,000).
      { type: 'result', is_error: true, subtype: 'failed', turnId: 'turn_a', durationMs: 4_000 },
      // `turn_b` is still running: its end comes live.
    ])
    // The older page ends with the same turn cut in two; its divider is the newer page's, not drawn twice.
    const older = parse((await transport.readOlderTranscript(conversationId)).text)
    expect(older.filter((l) => l.type === 'result')).toEqual([])
    await transport.dispose()
  })

  // P4 — the variant fixtures `conversation.tool-call.host` and `turn.ended.usage`, after the
  // snapshot they follow: `source` reaches the session store, and the context readout is the
  // bridge's `contextTokens`, not this turn's input tokens.
  it('carries source: host on a tool call and reads the context size from turn.ended.usage', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const fixture = (name: string) =>
      (JSON.parse(readFileSync(new URL(`../../../../protocol/fixtures/${name}`, import.meta.url), 'utf8')) as { inner: Record<string, unknown> }).inner
    const snapshot = fixture('conversation.snapshot.json')
    const call = fixture('variants/conversation.tool-call.host.json')
    const ended = fixture('variants/turn.ended.usage.json')
    const conversationId = snapshot['conversationId'] as string
    let served = false
    device.stub(`GET /v1/conversations/${conversationId}/events`, async () => {
      if (served) return { body: await device.sealEventPage(conversationId, [], ended['seq'] as number, 1) }
      served = true
      return { body: await device.sealEventPage(conversationId, [snapshot, call, ended], ended['seq'] as number, 1) }
    })
    const events: SessionStreamEvent[] = []
    const updates: AgentSession[] = []
    const stopEvents = await transport.subscribe('session/event', conversationId, (e) => e && events.push(e))
    const stopUpdates = await transport.subscribe('session/update', conversationId, (u) => u && updates.push(u))
    for (let tick = 0; tick < 300 && !events.some((e) => e.event.type === 'result'); tick++) {
      await new Promise((resolve) => setTimeout(resolve, 1))
    }
    stopEvents()
    stopUpdates()
    await transport.dispose()

    expect(events.find((e) => e.event.channel === 'tool-call')!.event).toMatchObject({ toolName: call['name'], source: 'host' })
    const usage = ended['usage'] as Record<string, number>
    expect(updates.at(-1)).toMatchObject({ contextTokens: usage['contextTokens'], contextWindow: usage['contextWindow'] })
  })

  it('throws a rejection with its code, and does not also put it in the transcript', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const conversationId = 'conv_rejected_answer'
    device.stub(`POST /v1/conversations/${conversationId}/commands`, async (request) => {
      const frame = request.body as { envelope: unknown }
      const inner = await device.openCommand(frame as never)
      return {
        body: await device.sealEvent(conversationId, {
          type: 'command.rejected',
          conversationId,
          generation: 0,
          seq: 0,
          emittedAtMs: 1789000130400,
          commandId: inner.commandId,
          clientRequestId: inner.clientRequestId,
          code: 'revision_conflict',
          message: 'another tab moved first',
          currentRevision: 9,
          retryable: true,
        }),
      }
    })

    const events: SessionStreamEvent[] = []
    const stop = await transport.subscribe('session/event', conversationId, (e) => {
      if (e) events.push(e)
    })
    const error = await transport.sendPrompt(conversationId, '계속').catch((e: unknown) => e)
    stop()
    await transport.dispose()

    expect(error).toBeInstanceOf(RelayCommandRejectedError)
    expect(error).toMatchObject({ code: 'REFUSED', rejectionCode: 'revision_conflict' })
    // The caller is about to show it; saying it twice reads as two separate failures.
    expect(events).toHaveLength(0)
  })

  it('never polls the control conversation, even after a control command answered', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    taskStub(device, () => ({ runners: [] }))

    await transport.listRunners()
    await transport.subscribe('session/event', null, () => {})
    await new Promise((resolve) => setTimeout(resolve, 20))

    expect(device.eventPolls).not.toContain(CONTROL_CONVERSATION_ID)
    await transport.dispose()
  })

  it('maps a GET /v1/conversations summary row onto the store shape', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    // Exactly the row README §8 fixes — one timestamp (`updatedAt`), and no creation time.
    const context = { kind: 'issue', id: 'DEV-1284', title: '로그인 만료 처리', meta: { priority: 'high' } }
    device.conversations = [
      {
        conversationId: 'conv_summary_1',
        revision: 4,
        generation: 1,
        updatedAt: 1789000130400,
        lastSeq: 17,
        runnerId: 'rnr_1',
        model: 'claude-opus-5',
        mode: 'plan',
        title: '로그인 만료 처리',
        state: 'running',
        workspaceId: WORKSPACE_ID,
        effort: 'high',
        context,
      },
      // The app's default folder, no domain object, no effort picked: those three are simply
      // absent; a conversation started without a title has `title: null` (README §8, 51d9ecf).
      {
        conversationId: 'conv_summary_2',
        revision: 0,
        generation: 0,
        updatedAt: 1789000130500,
        lastSeq: -1,
        runnerId: 'rnr_1',
        model: 'claude-opus-5',
        mode: '',
        title: null,
        state: 'idle',
      },
    ]

    const sessions = await transport.listSessions()

    expect(sessions).toHaveLength(2)
    expect(sessions[0]).toMatchObject({
      id: 'conv_summary_1',
      runnerId: 'rnr_1',
      model: 'claude-opus-5',
      workspaceId: WORKSPACE_ID,
      title: '로그인 만료 처리',
      context,
      status: 'running',
      permissionMode: 'plan',
      // The row has no creation time, so the list must not invent one that reorders on refresh.
      createdAt: 1789000130400,
      lastActivityAt: 1789000130400,
      server: device.deploymentId,
    })
    expect(sessions[0]!.effort).toBe('high')
    expect(sessions[1]).toMatchObject({ id: 'conv_summary_2', status: 'idle' })
    expect(sessions[1]!.title).toBeUndefined()
    expect(sessions[1]!.effort).toBeUndefined()
    expect(sessions[1]).not.toHaveProperty('workspaceId')
    expect(sessions[1]).not.toHaveProperty('context')
  })

  // README §3.2: `conversation.start` carries `context?`, `instructions?` and an optional
  // `workspaceId`, and none of v1's issue fields. The two fixtures are the two ends of it.
  it('starts a conversation with the v2 fields, and leaves out what was not given', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const fixture = (name: string) =>
      (JSON.parse(readFileSync(new URL(`../../../../protocol/fixtures/${name}`, import.meta.url), 'utf8')) as {
        inner: Record<string, unknown>
      }).inner
    const full = fixture('conversation.start.json')
    const bundled = fixture('variants/conversation.start.bundled.json')
    const snapshot = fixture('variants/conversation.snapshot.no-context.json')
    device.stub('GET /v1/conversations/conv_', async (request) => {
      const id = decodeURIComponent(request.path.split('/')[3]!)
      return { body: await device.sealSnapshot(id, { ...snapshot, conversationId: id }, 0) }
    })

    await transport.startSession({
      runnerId: full['runnerId'] as string,
      model: full['model'] as string,
      permissionMode: full['mode'] as string,
      workspaceId: full['workspaceId'] as string,
      title: full['title'] as string,
      context: full['context'] as never,
      instructions: full['instructions'] as string,
    })
    // An empty workspace id is not sent: the app refuses `""` (README §3.2).
    const session = await transport.startSession({
      runnerId: bundled['runnerId'] as string,
      model: bundled['model'] as string,
      permissionMode: bundled['mode'] as string,
      workspaceId: '',
    })

    const [first, second] = device.received.map((r) => r.inner as unknown as Record<string, unknown>)
    expect(Object.keys(first!)).toEqual(Object.keys(full))
    for (const key of ['runnerId', 'model', 'mode', 'workspaceId', 'title', 'context', 'instructions']) {
      expect(first![key]).toEqual(full[key])
    }
    expect(Object.keys(second!)).toEqual(Object.keys(bundled))
    expect(second!['expectedRevision']).toBeNull()
    expect(session).toMatchObject({ title: snapshot['title'], runnerId: 'rnr_8_YKxGubwT9Py97i4qTakQ' })
    expect(session).not.toHaveProperty('context')
    expect(session).not.toHaveProperty('workspaceId')
  })

  it('sends a prompt as conversation.prompt carrying the revision it last saw', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const conversationId = 'conv_eBDSuDrJ2V6vMAmsykyHJg'

    await transport.sendPrompt(conversationId, '무엇부터 볼까?')

    expect(device.received[0]!.inner).toMatchObject({
      type: 'conversation.prompt',
      conversationId,
      text: '무엇부터 볼까?',
      // §3.3: a state-changing command never carries `null`.
      expectedRevision: 0,
    })
    expect(device.received[0]!.path).toBe(`/v1/conversations/${conversationId}/commands`)
  })

  // A runtime error shows the app's sentence, not its code: a held session the app ended said
  // "app_tools_only_unsupported: …" to a person who does not read codes.
  it('shows a runtime error as the sentence the app wrote', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const seen: unknown[] = []
    await transport.subscribe('session/event', CONVERSATION_ID, (event) => seen.push(event))
    for (const [seq, message] of [[1, '대화를 멈췄습니다. 다른 에이전트를 고르십시오.'], [2, '  ']] as const) {
      transport.apply(CONVERSATION_ID, {
        type: 'runtime.error',
        conversationId: CONVERSATION_ID,
        generation: 0,
        seq,
        emittedAtMs: seq,
        code: 'app_tools_only_unsupported',
        message,
        fatal: false,
      } as never)
    }
    const texts = seen.map((e) => (e as { event: { type: string; text: string } }).event).filter((e) => e.type === 'raw').map((e) => e.text)
    expect(texts).toEqual(['대화를 멈췄습니다. 다른 에이전트를 고르십시오.', 'app_tools_only_unsupported'])
    await transport.dispose()
  })

  // RLY-5-61. The question is recorded so a reload can show it, but it must not be *streamed* into
  // the tab that asked — that tab drew its own bubble when it sent, and `normalizeEvent` renders a
  // `user` channel as one too, so forwarding it would show the question twice.
  it('does not stream the question back to the tab that asked it', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const seen: unknown[] = []
    await transport.subscribe('session/event', CONVERSATION_ID, (event) => seen.push(event))

    transport.apply(CONVERSATION_ID, {
      type: 'conversation.delta',
      conversationId: CONVERSATION_ID,
      generation: 0,
      seq: 1,
      emittedAtMs: 1,
      turnId: 'cmd_1',
      channel: 'user',
      textDelta: '현재 폴더가 뭐야?',
    } as never)
    transport.apply(CONVERSATION_ID, {
      type: 'conversation.delta',
      conversationId: CONVERSATION_ID,
      generation: 0,
      seq: 2,
      emittedAtMs: 2,
      turnId: 'turn_1',
      channel: 'assistant',
      textDelta: '/Users/me 입니다.',
    } as never)

    // Only the answer goes out live.
    expect(seen).toHaveLength(1)
    expect((seen[0] as { event: { channel: string } }).event.channel).toBe('assistant')
  })

  // RLY-5-66. A tool call is a row of its own, carrying the arguments the runner used and the id
  // its result quotes. It used to travel as the display string `이름 · 인자`, which is why the
  // expanded row said 표시할 상세 내용이 없습니다 — the arguments were thrown away in the building.
  it('forwards a tool call with its arguments and its id', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const seen: { event: Record<string, unknown> }[] = []
    await transport.subscribe('session/event', CONVERSATION_ID, (event) =>
      seen.push(event as { event: Record<string, unknown> }),
    )

    transport.apply(CONVERSATION_ID, {
      type: 'conversation.tool-call',
      conversationId: CONVERSATION_ID,
      generation: 0,
      seq: 1,
      emittedAtMs: 1,
      turnId: 'turn_1',
      toolUseId: 'toolu_1',
      name: 'Bash',
      input: { command: 'git status --short' },
    } as never)
    transport.apply(CONVERSATION_ID, {
      type: 'conversation.tool-result',
      conversationId: CONVERSATION_ID,
      generation: 0,
      seq: 2,
      emittedAtMs: 2,
      turnId: 'turn_1',
      toolUseId: 'toolu_1',
      ok: true,
      text: ' M web/src/stores/agentSessionStore.ts',
    } as never)

    expect(seen).toHaveLength(2)
    expect(seen[0]!.event).toMatchObject({
      type: 'relay',
      channel: 'tool-call',
      toolUseId: 'toolu_1',
      toolName: 'Bash',
      input: { command: 'git status --short' },
      truncated: false,
    })
    // No `streamId`: a call is a whole row, and sharing a merge key glued every command of a turn
    // into one paragraph once already. No `source`: it is the runner's own tool.
    expect(seen[0]!.event.streamId).toBeUndefined()
    expect(seen[0]!.event).not.toHaveProperty('source')
    expect(seen[1]!.event).toMatchObject({
      channel: 'tool-result',
      toolUseId: 'toolu_1',
      ok: true,
      text: ' M web/src/stores/agentSessionStore.ts',
    })
  })

  // A sub-agent is one row holding what it did. Live, its calls and text carry the id of the call
  // that started it; after a reload the snapshot's parts carry the same ids. Both roads must fold
  // into the same rows.
  it('gives a sub-agent the same rows live and from a snapshot', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const seen: { event: Record<string, unknown> }[] = []
    await transport.subscribe('session/event', CONVERSATION_ID, (event) =>
      seen.push(event as { event: Record<string, unknown> }),
    )
    let seq = 0
    const base = () => ({ conversationId: CONVERSATION_ID, generation: 0, seq: ++seq, emittedAtMs: seq, turnId: 't1' })
    const launcher = { description: 'Read two files', prompt: 'Read a.txt and b.txt.' }
    transport.apply(CONVERSATION_ID, { ...base(), type: 'conversation.tool-call', toolUseId: 'A', name: 'Agent', input: launcher, subagent: true } as never)
    transport.apply(CONVERSATION_ID, { ...base(), type: 'conversation.tool-call', toolUseId: 'R1', name: 'Read', input: { file_path: 'a.txt' }, parentToolUseId: 'A' } as never)
    transport.apply(CONVERSATION_ID, { ...base(), type: 'conversation.tool-result', toolUseId: 'R1', ok: true, text: 'alpha' } as never)
    transport.apply(CONVERSATION_ID, { ...base(), type: 'conversation.delta', channel: 'assistant', textDelta: 'Working in the background.' } as never)
    transport.apply(CONVERSATION_ID, { ...base(), type: 'conversation.delta', channel: 'assistant', textDelta: 'Both ', parentToolUseId: 'A' } as never)
    transport.apply(CONVERSATION_ID, { ...base(), type: 'conversation.delta', channel: 'assistant', textDelta: 'read.', parentToolUseId: 'A' } as never)
    transport.apply(CONVERSATION_ID, { ...base(), type: 'conversation.tool-result', toolUseId: 'A', ok: true, text: 'Both read.' } as never)

    // The sub-agent's text is a stream of its own: it does not merge into the main agent's.
    const streams = seen.map((e) => e.event.streamId).filter(Boolean)
    expect(streams).toEqual(['t1:assistant', 't1:assistant:A', 't1:assistant:A'])
    expect(seen[0]!.event).toMatchObject({ subagent: true })
    expect(seen[1]!.event).toMatchObject({ parentToolUseId: 'A' })

    const key = (() => { let n = 0; return () => `k${++n}` })()
    const live = fold([], seen.flatMap((e) => normalizeEvent(e.event)), key)

    const { inner } = JSON.parse(
      readFileSync(new URL('../../../../protocol/fixtures/conversation.snapshot.json', import.meta.url), 'utf8'),
    ) as { inner: Record<string, unknown> }
    const conversationId = inner['conversationId'] as string
    const snapshot = {
      ...inner,
      turns: [
        {
          turnId: 't1',
          role: 'assistant',
          startedAtMs: 1,
          endedAtMs: 9,
          text: 'Working in the background.',
          parts: [
            { kind: 'toolCall', toolUseId: 'A', name: 'Agent', input: launcher, ok: true, subagent: true },
            { kind: 'toolCall', toolUseId: 'R1', name: 'Read', input: { file_path: 'a.txt' }, ok: true, parentToolUseId: 'A' },
            { kind: 'text', text: 'Working in the background.' },
            { kind: 'text', text: 'Both read.', parentToolUseId: 'A' },
          ],
        },
      ],
    }
    device.stub(`GET /v1/conversations/${conversationId}`, async () => ({
      body: await device.sealSnapshot(conversationId, snapshot, inner['seq'] as number),
    }))
    const text = await transport.readSessionTranscript(conversationId, 0)
    await transport.dispose()
    const reloaded = fold([], itemsOf(text), key)

    // What the snapshot does not keep (call output) aside, the two have one shape.
    const shape = (rows: readonly SessionItem[]): unknown[] =>
      rows
        .filter((r) => r.kind !== 'result')
        .map((r) => ({ kind: r.kind, toolUseId: r.toolUseId, subagent: r.subagent, text: r.text, children: r.children && shape(r.children) }))
    const strip = (rows: unknown[]): unknown[] => JSON.parse(JSON.stringify(rows))
    const wanted = (rows: unknown[]) => rows as { text: string }[]
    expect(strip(shape(reloaded))).toEqual(strip(shape(live)))
    expect(wanted(shape(live)).map((r) => r.text)).toEqual(['Read two files', 'Working in the background.'])
    expect(live[0]!.children!.map((c) => c.kind)).toEqual(['tool', 'assistant'])
    expect(live[0]!.children![1]!.text).toBe('Both read.')
  })

  // IST-69. After a reload the restored transcript already holds everything up to the snapshot's
  // cursor. A loop starting from the beginning replayed it all as live events — without the
  // questions, which the live path drops — so the dialog showed answers with nothing above them.
  it('follows a restored transcript from the snapshot cursor, not from the start', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const { inner } = JSON.parse(
      readFileSync(
        new URL('../../../../protocol/fixtures/conversation.snapshot.json', import.meta.url),
        'utf8',
      ),
    ) as { inner: Record<string, unknown> }
    const conversationId = inner['conversationId'] as string
    const cursor = inner['seq'] as number
    device.stub(`GET /v1/conversations/${conversationId}`, async () => ({
      body: await device.sealSnapshot(conversationId, inner, cursor),
    }))
    const asked: string[] = []
    device.stub(`GET /v1/conversations/${conversationId}/events`, async (request) => {
      asked.push(request.query.get('after') ?? '')
      return { body: await device.sealEventPage(conversationId, [], cursor, inner['generation'] as number) }
    })

    await transport.readSessionTranscript(conversationId, 0)
    await transport.subscribe('session/event', null, () => {})
    for (let tick = 0; tick < 200 && !asked.length; tick++) {
      await new Promise((resolve) => setTimeout(resolve, 1))
    }
    await transport.dispose()

    expect(asked[0]).toBe(String(cursor))
  })

  // RLY-5-76. The control conversation is not a conversation: it has no row, so the app answers
  // `404 unknown-conversation` — correctly — and a poller on it produced one 404 per long-poll
  // timeout, forever. A control command's outcome comes back in its own response over this road.
  it('does not poll the control conversation', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    // A subscription with no conversation is "everything this transport knows about".
    await transport.subscribe('session/event', null, () => {})
    await new Promise((resolve) => setTimeout(resolve, 20))

    expect(device.eventPolls).not.toContain(CONTROL_CONVERSATION_ID)
    await transport.dispose()
  })

  // RLY-5-120 — the user's screen. The list said the session had exited; opening it replayed the
  // conversation from the start, and the last old `turn.ended` said `idle`: 대기, and a 세션 종료
  // button for a process that no longer existed.
  describe('a replayed history', () => {
    const CONV = 'conv_replay'
    const turn = (type: 'turn.started' | 'turn.ended', seq: number) => ({
      type,
      conversationId: CONV,
      generation: 0,
      seq,
      emittedAtMs: 1789000130000 + seq,
      turnId: 'turn_1',
      revision: 1,
      ...(type === 'turn.ended' ? { outcome: 'completed' } : { role: 'assistant' }),
    })

    async function openAfterList(lastSeq: number | undefined, events: Record<string, unknown>[]) {
      const device = await DeviceDouble.create()
      const transport = await transportOver(device)
      device.conversations = [
        { conversationId: CONV, kind: 'issue', revision: 1, generation: 0, state: 'exited', updatedAt: 1789000140000, ...(lastSeq === undefined ? {} : { lastSeq }) },
      ]
      let served = false
      device.stub(`GET /v1/conversations/${CONV}/events`, async () => {
        if (served) return { body: await device.sealEventPage(CONV, [], events.length - 1, 0) }
        served = true
        return { body: await device.sealEventPage(CONV, events as never, events.length - 1, 0) }
      })
      const [listed] = await transport.listSessions()
      const updates: string[] = []
      await transport.subscribe('session/update', CONV, (s) => s && updates.push((s as AgentSession).status))
      for (let tick = 0; tick < 200 && !served; tick++) await new Promise((r) => setTimeout(r, 1))
      await new Promise((r) => setTimeout(r, 20))
      await transport.dispose()
      return { listed: listed!.status, updates }
    }

    it('does not bring an exited session back', async () => {
      const { listed, updates } = await openAfterList(1, [turn('turn.started', 0), turn('turn.ended', 1)])
      expect(listed).toBe('exited')
      expect(updates).not.toContain('idle')
      expect(updates).not.toContain('running')
    })

    it('still follows a turn that happens after what the list reflected', async () => {
      // The negative control for the guard: a prompt revives a dead session in the same generation
      // (`session_for_prompt`), and that new turn must show.
      const { updates } = await openAfterList(1, [turn('turn.started', 0), turn('turn.ended', 1), turn('turn.started', 2)])
      expect(updates.at(-1)).toBe('running')
    })

    it('behaves as before with an app that does not say where its answer stands', async () => {
      const { updates } = await openAfterList(undefined, [turn('turn.started', 0), turn('turn.ended', 1)])
      expect(updates.at(-1)).toBe('idle')
    })
  })

  // RLY-5-119. The app answers a stop and nothing on the event stream says so again — the child's
  // exit reaches the app's own session store, not this conversation's events. The dialog kept 대기
  // and its 세션 종료 button after a stop that had worked.
  it('ends the session on screen once the app confirms a stop', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const updates: { status?: string }[] = []
    await transport.subscribe('session/update', 'conv_stop', (u) => updates.push(u as { status?: string }))

    await transport.stopSession('conv_stop')

    expect(device.received.at(-1)?.inner.type).toBe('conversation.stop')
    expect(updates.at(-1)?.status).toBe('exited')
    await transport.dispose()
  })

  it('leaves the session as it was when the stop is refused', async () => {
    // The negative control: a refusal is not a stop, and the screen must not claim one.
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    device.stub('POST /v1/conversations/conv_stop/commands', async (request) => {
      const inner = (await device.openCommand(request.body as never)) as unknown as Record<string, unknown>
      return {
        body: await device.sealEvent('conv_stop', {
          type: 'command.rejected',
          conversationId: 'conv_stop',
          generation: 0,
          seq: 0,
          emittedAtMs: 1789000130400,
          commandId: inner['commandId'],
          clientRequestId: inner['clientRequestId'],
          code: 'runtime_error',
          message: 'session not found',
          retryable: false,
          currentRevision: 0,
        }),
      }
    })
    const updates: { status?: string }[] = []
    await transport.subscribe('session/update', 'conv_stop', (u) => updates.push(u as { status?: string }))

    await expect(transport.stopSession('conv_stop')).rejects.toThrow()
    expect(updates.some((u) => u.status === 'exited')).toBe(false)
    await transport.dispose()
  })

  // RLY-5-100. A conversation the app has no row for answers `404 unknown-conversation`, and the
  // loop asked again every long-poll timeout for as long as the tab was open — the log that led
  // here was hundreds of them. No answer can ever arrive on it: there is nothing on the other side
  // to produce one.
  it('stops polling a conversation the app does not have', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    device.unknownConversations.add('conv_gone')

    await transport.subscribe('session/event', 'conv_gone', () => {})
    await new Promise((resolve) => setTimeout(resolve, 50))
    const asked = device.eventPolls.filter((id) => id === 'conv_gone').length
    expect(asked).toBeGreaterThan(0)

    // Past the retry backoff (`BASE_BACKOFF_MS` 500 ms plus jitter), which is what the loop would
    // sleep before asking again.
    await new Promise((resolve) => setTimeout(resolve, 1_500))
    expect(device.eventPolls.filter((id) => id === 'conv_gone').length).toBe(asked)
    await transport.dispose()
  })

  // RLY-5-125. The loopback is plain HTTP/1.1, so the browser opens at most six connections to the
  // app, and it held one poll per conversation it knew — 17 restored sessions used every one of
  // them. Commands, the mapping list and the folder chooser then waited in the browser for a poll to
  // come back, up to 25 s. The double holds polls like the app does, so the count is real.
  describe('rationed polls', () => {
    const row = (conversationId: string, state: string) => ({
      conversationId,
      kind: 'issue',
      revision: 1,
      generation: 1,
      updatedAt: 1789000130400,
      title: conversationId,
      state,
    })

    it('never holds more than three polls, however many conversations are running', async () => {
      const device = await DeviceDouble.create()
      device.eventHoldMs = 150
      device.conversations = ['a', 'b', 'c', 'd', 'e', 'f'].map((id) => row(`conv_run_${id}`, 'running'))
      const transport = await transportOver(device)
      await transport.listSessions()

      await transport.subscribe('session/event', null, () => {})
      // Until every one of the six has been asked at least once — waiting on the count rather than
      // on a fixed time, which a loaded machine does not keep.
      const everyone = device.conversations.map((c) => c['conversationId'] as string)
      for (let i = 0; i < 100 && !everyone.every((id) => device.eventPolls.includes(id)); i++) {
        await new Promise((resolve) => setTimeout(resolve, 20))
      }
      expect(everyone.every((id) => device.eventPolls.includes(id))).toBe(true)
      expect(device.maxHeldAtOnce).toBeLessThanOrEqual(3)
      expect(device.maxHeldAtOnce).toBeGreaterThan(0)
      await transport.dispose()
    })

    it('asks about idle conversations without holding the connection', async () => {
      const device = await DeviceDouble.create()
      device.eventHoldMs = 150
      device.conversations = ['a', 'b', 'c', 'd', 'e', 'f', 'g'].map((id) => row(`conv_idle_${id}`, 'exited'))
      const transport = await transportOver(device)
      await transport.listSessions()

      await transport.subscribe('session/update', null, () => {})
      await new Promise((resolve) => setTimeout(resolve, 100))

      expect(device.eventWaits.length).toBeGreaterThan(0)
      expect(device.eventWaits.every((w) => w.wait === '0')).toBe(true)
      expect(device.maxHeldAtOnce).toBe(0)
      await transport.dispose()
    })

    it('holds a conversation once this browser has sent it something', async () => {
      const device = await DeviceDouble.create()
      device.conversations = [row('conv_quiet', 'idle')]
      const transport = await transportOver(device)
      await transport.listSessions()
      await transport.subscribe('session/event', null, () => {})
      await new Promise((resolve) => setTimeout(resolve, 50))
      expect(device.eventWaits.filter((w) => w.conversationId === 'conv_quiet').every((w) => w.wait === '0')).toBe(true)

      const before = device.eventWaits.length
      await transport.sendPrompt('conv_quiet', 'hello').catch(() => {})
      await new Promise((resolve) => setTimeout(resolve, 50))

      const after = device.eventWaits.slice(before).filter((w) => w.conversationId === 'conv_quiet')
      expect(after.length, 'woken rather than left to its backoff').toBeGreaterThan(0)
      expect(after.every((w) => w.wait === null)).toBe(true)
      await transport.dispose()
    })

    // IST-28. A trigger job's conversation is started by the app, after the stores subscribed; the
    // next list is the first this tab hears of it, and it has to be followed from then on.
    it('follows a conversation that first appears in a later list', async () => {
      const device = await DeviceDouble.create()
      device.conversations = [row('conv_old', 'idle')]
      const transport = await transportOver(device)
      await transport.listSessions()
      await transport.subscribe('session/update', null, () => {})

      device.conversations = [row('conv_old', 'idle'), row('conv_trigger', 'running')]
      const listed = await transport.listSessions()
      expect(listed.map((s) => s.id)).toContain('conv_trigger')
      for (let i = 0; i < 50 && !device.eventPolls.includes('conv_trigger'); i++) {
        await new Promise((resolve) => setTimeout(resolve, 20))
      }
      expect(device.eventPolls).toContain('conv_trigger')
      await transport.dispose()
    })

    it('holds a conversation a window is watching by name', async () => {
      const device = await DeviceDouble.create()
      device.conversations = [row('conv_watched', 'idle')]
      const transport = await transportOver(device)
      await transport.listSessions()

      await transport.subscribe('session/event', 'conv_watched', () => {})
      await new Promise((resolve) => setTimeout(resolve, 50))

      const asked = device.eventWaits.filter((w) => w.conversationId === 'conv_watched')
      expect(asked.length).toBeGreaterThan(0)
      expect(asked.every((w) => w.wait === null)).toBe(true)
      await transport.dispose()
    })
  })

  // RLY-5-75. The model editor saves through `runners.update`, and the spec used to carry `model`
  // — one string, built from `models[0]`. Ticking three models in the editor stored the first.
  it('sends every model of a runner, not the first one', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = taskStub(device, () => ({}))
    const runner = {
      id: 'rnr_1',
      name: '로컬 Ollama',
      kind: 'http',
      type: 'ollama',
      baseUrl: 'http://localhost:11434/v1',
      models: ['qwen3:8b', 'llama3.2:latest', 'mistral:7b'],
    }

    await transport.updateRunner(runner.id, runner as never)

    const write = sent.find((c) => c['type'] === 'runners.update')!
    expect((write['runner'] as Record<string, unknown>)['models']).toEqual([
      'qwen3:8b',
      'llama3.2:latest',
      'mistral:7b',
    ])
    // Unticking everything is a decision, and an absent field would read as "say nothing".
    await transport.updateRunner(runner.id, { ...runner, models: [] } as never)
    const cleared = sent.filter((c) => c['type'] === 'runners.update').at(-1)!
    expect((cleared['runner'] as Record<string, unknown>)['models']).toEqual([])
  })

  // ── Workspaces (README §3.2) ─────────────────────────────────────────────

  // The folder chooser a page *can* reach: it runs on this computer, the command carries no path in
  // either direction, and the page names the workspace by a key of its own (README §3.2).
  it('asks the app to open its folder chooser for a key, and never names a path', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = taskStub(device, () => ({
      workspaceId: WORKSPACE_ID,
      key: 'docs',
      hasRoot: true,
      defaultRunnerId: null,
      defaultModel: null,
      registeredAt: '2026-11-18T00:00:00Z',
    }))

    const workspace = await transport.registerWorkspaceRoot('docs')

    const register = sent.find((c) => c['type'] === 'workspace.register-root')!
    // `{ key }` and the common fields, nothing else — the app decodes with `deny_unknown_fields`.
    expect(Object.keys(register).sort()).toEqual(
      ['clientRequestId', 'commandId', 'conversationId', 'expectedRevision', 'generation', 'issuedAtMs', 'key', 'type'].sort(),
    )
    expect(register['key']).toBe('docs')
    expect(register['conversationId']).toBe(CONTROL_CONVERSATION_ID)
    expect(workspace).toEqual({
      workspaceId: WORKSPACE_ID,
      key: 'docs',
      hasRoot: true,
      registeredAt: '2026-11-18T00:00:00Z',
    })
    // This double answered without a `root`, so none is invented.
    expect(workspace).not.toHaveProperty('root')
  })

  it('reports a cancelled folder dialog as the coded refusal it is', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    taskStub(device, () => ({
      reject: { code: 'native_confirm_required', message: '폴더를 선택하지 않았습니다' },
    }))

    const error = await transport.registerWorkspaceRoot('docs').catch((e: unknown) => e)

    expect(error).toBeInstanceOf(RelayCommandRejectedError)
    expect((error as RelayCommandRejectedError).rejectionCode).toBe('native_confirm_required')
  })

  // RLY-5-55. On this computer the app answers with the directory, and the screen shows it rather
  // than a stand-in sentence. `hasRoot` stays the question about existence for any other asker.
  it('reads the workspaces with the root only when the app names it', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    taskStub(device, () => ({
      workspaces: [
        {
          workspaceId: WORKSPACE_ID,
          key: 'docs',
          defaultRunnerId: 'rnr_1',
          defaultModel: null,
          defaultEffort: 'high',
          hasRoot: true,
          registeredAt: '2026-11-18T00:00:00Z',
          root: '/Users/me/work/docs',
          extraPrompt: '항상 테스트를 먼저 돌린다',
        },
        {
          workspaceId: 'wks_Dv9-WBNZPiULBKiZyhDXkQ',
          key: 'acme/DEV',
          defaultRunnerId: null,
          defaultModel: null,
          hasRoot: false,
          registeredAt: '2026-11-18T00:00:00Z',
        },
      ],
    }))

    const [named, unnamed] = await transport.listWorkspaces()

    expect(named).toEqual({
      workspaceId: WORKSPACE_ID,
      key: 'docs',
      hasRoot: true,
      root: '/Users/me/work/docs',
      defaultRunnerId: 'rnr_1',
      defaultEffort: 'high',
      extraPrompt: '항상 테스트를 먼저 돌린다',
      registeredAt: '2026-11-18T00:00:00Z',
    })
    expect(unnamed).toMatchObject({ key: 'acme/DEV', hasRoot: false })
    expect(unnamed).not.toHaveProperty('root')
    // Like `root`, the instructions come only to a screen on this computer; absent is "not told".
    expect(unnamed).not.toHaveProperty('extraPrompt')
  })

  // RLY-5-56, in v2's terms: an absent field is left as stored and `''` clears it (README §3.2), so
  // the transport sends exactly what it is given — a cleared default as `''`, an untouched one not at all.
  it('says a cleared default is empty and leaves out what it was not given', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = taskStub(device, () => ({ workspaceId: WORKSPACE_ID, key: 'docs', hasRoot: true }))

    await transport.setWorkspaceDefaults(WORKSPACE_ID, { defaultRunnerId: '', defaultModel: 'claude-opus-5' })
    await transport.removeWorkspace(WORKSPACE_ID)

    const write = sent.find((c) => c['type'] === 'workspace.set-defaults')!
    expect(write['workspaceId']).toBe(WORKSPACE_ID)
    expect(write['defaultRunnerId']).toBe('')
    expect(write['defaultModel']).toBe('claude-opus-5')
    expect(write).not.toHaveProperty('extraPrompt')
    expect(write).not.toHaveProperty('defaultEffort')
    expect(sent.find((c) => c['type'] === 'workspace.remove')).toMatchObject({ workspaceId: WORKSPACE_ID })
  })

  // ── 첨부 (RLY-3-5) ─────────────────────────────────────────────────────────

  it('sends an attachment in the conversation\'s own generation', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = attachmentStub(device)
    // A conversation that has been restarted once. The app checks the generation exactly, and a
    // hard-coded 0 came back `stale_generation`.
    device.conversations = [
      { conversationId: CONVERSATION_ID, kind: 'issue', revision: 1, generation: 2, state: 'idle', updatedAt: 1789000140000 },
    ]
    await transport.listSessions()

    await transport.stageDroppedFile('a.txt', toBase64(new Uint8Array([1, 2, 3])), {
      mime: 'text/plain',
      conversationId: CONVERSATION_ID,
    })

    expect(sent[0]?.['generation']).toBe(2)
    await transport.dispose()
  })

  it('uploads a dropped file in chunks, over its own route, with a digest of the bytes', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = attachmentStub(device)

    // Two and a bit chunks, so the split is exercised rather than assumed.
    const bytes = new Uint8Array(ATTACHMENT_CHUNK_BYTES * 2 + 7)
    for (let i = 0; i < bytes.length; i++) bytes[i] = i % 251
    const progress: number[] = []

    const handle = await transport.stageDroppedFile('shot.png', toBase64(bytes), {
      mime: 'image/png',
      conversationId: CONVERSATION_ID,
      onProgress: (done) => progress.push(done),
    })

    expect(handle).toMatch(/^att_/)
    expect(sent).toHaveLength(3)
    // Every chunk carries the same id, the same total and the same digest — the last one is
    // checked against a value fixed before any byte was sent.
    const digest = await sha256Base64Url(bytes)
    for (const [index, chunk] of sent.entries()) {
      expect(chunk['type']).toBe('attachment.put')
      expect(chunk['route']).toBe(`/v1/conversations/${CONVERSATION_ID}/attachments`)
      expect(chunk['attachmentId']).toBe(handle)
      expect(chunk['sha256']).toBe(digest)
      // The app's decode rule: canonical unpadded base64url of 32 bytes.
      expect(chunk['sha256']).toMatch(/^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$/)
      expect(chunk['byteLength']).toBe(bytes.length)
      expect(chunk['chunkIndex']).toBe(index)
      expect(chunk['chunkCount']).toBe(3)
      expect(chunk['mimeType']).toBe('image/png')
      // §3.2 fixes it at null — an attachment is not a turn and must not read as a conflict.
      expect(chunk['expectedRevision']).toBeNull()
    }
    // And the chunks reassemble into what was handed over.
    const rebuilt = sent.flatMap((c) => [...fromBase64Url(c['data'] as string)])
    expect(rebuilt).toEqual([...bytes])
    expect(progress).toEqual([ATTACHMENT_CHUNK_BYTES, ATTACHMENT_CHUNK_BYTES * 2, bytes.length])
  })

  it('guesses a media type from the name when the drop did not carry one', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = attachmentStub(device)

    await transport.stageDroppedFile('readme.md', toBase64(new Uint8Array([104, 105])))

    expect(sent[0]?.['mimeType']).toBe('text/markdown')
    // No conversation named: the composer's bucket is the control envelope (§2.3).
    expect(sent[0]?.['conversationId']).toBe(CONTROL_CONVERSATION_ID)
  })

  it('turns a preview into a data URL for an image and null for anything else', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    attachmentStub(device, (inner) => {
      if (inner['attachmentId'] === 'att_image') {
        return { mime: 'image/png', thumbnailPng: 'aGVsbG8=', truncated: false }
      }
      if (inner['attachmentId'] === 'att_text') {
        return { mime: 'text/plain', text: 'hello', truncated: false }
      }
      return { mime: 'application/zip', previewable: false, truncated: false }
    })

    expect(await transport.readAttachmentPreview('att_image')).toBe('data:image/png;base64,aGVsbG8=')
    // RLY-3-11 / D-7: the app answers a text excerpt as well, and it used to be dropped here — the
    // contract promised an excerpt that never reached a browser. It comes through as the string it
    // is; a chip renders a data URL as an image and anything else as text.
    expect(await transport.readAttachmentPreview('att_text')).toBe('hello')
    // Unpreviewable is still `null` rather than a throw: a chip without a preview is not a failed
    // attachment.
    expect(await transport.readAttachmentPreview('att_other')).toBeNull()
  })

  it('picks files on the target computer and returns their ids', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = attachmentStub(device, () => ({
      attachments: [
        { attachmentId: 'att_one', name: 'design.md', mime: 'text/markdown', size: 12, complete: true },
      ],
    }))

    expect(await transport.pickFiles('ignored title', CONVERSATION_ID)).toEqual(['att_one'])
    expect(sent[0]?.['type']).toBe('attachment.pick')
    // The picker is drawn by the other machine and takes no arguments from here — no path, and no
    // page-chosen wording (README §3.2).
    expect(Object.keys(sent[0] ?? {})).not.toContain('title')
    expect(Object.keys(sent[0] ?? {})).not.toContain('path')
  })

  it('reports a picker that could not be put up as "go to the target computer"', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    attachmentStub(device, () => ({
      reject: { code: 'native_confirm_required', message: '대상 컴퓨터에서 파일을 선택해야 합니다.' },
    }))

    const error = await transport.pickFiles().catch((e: unknown) => e)
    expect(error).toBeInstanceOf(AgentFeatureUnsupportedError)
    expect(error).toMatchObject({
      feature: 'filePick',
      support: 'native',
      message: 'agent.target.needsTargetComputer',
    })
  })

  it('keeps a quota refusal as a coded rejection, because the answer is not "go over there"', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    attachmentStub(device, () => ({
      reject: { code: 'attachment_limit', message: '한 대화에는 첨부를 10개까지 넣을 수 있습니다.' },
    }))

    const error = await transport
      .stageDroppedFile('a.txt', toBase64(new Uint8Array([1])))
      .catch((e: unknown) => e)
    expect(error).toBeInstanceOf(RelayCommandRejectedError)
    expect(error).toMatchObject({ rejectionCode: 'attachment_limit' })
  })

  it('sends the ids with the prompt rather than folding them into the text', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent: Record<string, unknown>[] = []
    device.stub(`POST /v1/conversations/${CONVERSATION_ID}/commands`, async (request) => {
      const inner = (await device.openCommand(request.body as never)) as unknown as Record<
        string,
        unknown
      >
      sent.push(inner)
      return {
        body: await device.sealEvent(CONVERSATION_ID, {
          type: 'command.completed',
          conversationId: CONVERSATION_ID,
          generation: 1,
          seq: 1,
          emittedAtMs: 1789000130400,
          commandId: inner['commandId'],
          clientRequestId: inner['clientRequestId'],
          outcome: 'ok',
          revision: 1,
          result: {},
        }),
      }
    })

    await transport.sendPrompt(CONVERSATION_ID, 'what is wrong here?', ['att_one', 'att_two'])
    expect(sent[0]?.['text']).toBe('what is wrong here?')
    expect(sent[0]?.['attachmentIds']).toEqual(['att_one', 'att_two'])

    // Nothing attached means the field is absent, not an empty array: an empty array is a claim
    // the app would then have to resolve.
    await transport.sendPrompt(CONVERSATION_ID, 'and now?')
    expect(sent[1]).not.toHaveProperty('attachmentIds')
  })

  // ── RLY-3-11: the rows that had no command ────────────────────────────────

  /**
   * `session_runners`, and with it `supportsStreaming()` (D-5).
   *
   * The heaviest defect of the RLY-3-10 verification, because it failed *looking like success*:
   * `runners.list` carried neither `sessionRunners` nor a per-runner `protocol`, so the list was
   * always empty, `supportsStreaming()` was always false, and every issue-work request was quietly
   * demoted from a live session to a one-shot job.
   */
  it('answers which runners can hold a live session, and how', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    taskStub(device, () => ({
      runners: [
        { runnerId: 'rnr_claude', kind: 'cli', type: 'claude', name: 'Claude', models: [], protocol: 'stream-json', hasApiKey: false, envCount: 0 },
        { runnerId: 'rnr_gemini', kind: 'cli', type: 'gemini', name: 'Gemini', models: [], protocol: 'acp', hasApiKey: false, envCount: 0 },
        { runnerId: 'rnr_aider', kind: 'cli', type: 'aider', name: 'Aider', models: [], protocol: null, hasApiKey: false, envCount: 0 },
      ],
      sessionRunners: [
        { runnerId: 'rnr_claude', protocol: 'stream-json' },
        { runnerId: 'rnr_gemini', protocol: 'acp' },
      ],
    }))

    expect(await transport.listSessionRunners()).toEqual([
      { runnerId: 'rnr_claude', protocol: 'stream-json' },
      { runnerId: 'rnr_gemini', protocol: 'acp' },
    ])
  })

  /** The fallback for an app that puts the protocol on the rows but has no `sessionRunners`. */
  it('derives the session runners from the rows when the answer carries no subset', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    taskStub(device, () => ({
      runners: [
        { runnerId: 'rnr_claude', kind: 'cli', type: 'claude', name: 'Claude', models: [], protocol: 'stream-json', hasApiKey: false, envCount: 0 },
        { runnerId: 'rnr_ollama', kind: 'http', type: 'ollama', name: 'Ollama', models: [], protocol: null, hasApiKey: false, envCount: 0 },
      ],
    }))

    expect(await transport.listSessionRunners()).toEqual([
      { runnerId: 'rnr_claude', protocol: 'stream-json' },
    ])
  })

  /**
   * `workspace.cli-sessions` (D-3).
   *
   * The source app's desktop command took a `cwd` and checked nothing; this one takes a `wks_` id
   * and the app resolves it. A workspace with no folder is a coded refusal rather than an empty list —
   * an empty list reads as "there is nothing to continue".
   */
  it('asks for the CLI history by workspace, and refuses rather than answering an empty list', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = taskStub(device, (inner) => {
      if (inner['workspaceId'] !== WORKSPACE_ID) {
        return { reject: { code: 'native_confirm_required', message: '이 컴퓨터에서 폴더 선택 필요' } }
      }
      return { sessions: [{ sessionId: 'sess-1', title: '재로그인 흐름', modifiedAt: 1789000000000 }] }
    })

    const found = await transport.listCliSessions(WORKSPACE_ID, 10)
    expect(found).toEqual([{ sessionId: 'sess-1', title: '재로그인 흐름', modifiedAt: 1789000000000 }])
    const asked = sent.find((c) => c['type'] === 'workspace.cli-sessions')
    expect(asked?.['workspaceId']).toBe(WORKSPACE_ID)
    expect(asked?.['limit']).toBe(10)
    expect(asked).not.toHaveProperty('cwd')

    const refused = await transport.listCliSessions('wks_NoRootYet', 10).catch((e: unknown) => e)
    expect(refused).toBeInstanceOf(RelayCommandRejectedError)
    expect((refused as RelayCommandRejectedError).rejectionCode).toBe('native_confirm_required')
  })

  /** `conversation.remove` — the delete the 에이전트 관리 screen had locked out. */
  it('removes a conversation with no revision and stops tracking it', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent: Record<string, unknown>[] = []
    device.stub(`POST /v1/conversations/${CONVERSATION_ID}/commands`, async (request) => {
      const inner = (await device.openCommand(request.body as never)) as unknown as Record<
        string,
        unknown
      >
      sent.push(inner)
      return {
        body: await device.sealEvent(CONVERSATION_ID, {
          type: 'command.completed',
          conversationId: CONVERSATION_ID,
          generation: 0,
          seq: 0,
          emittedAtMs: 1789000130400,
          commandId: inner['commandId'],
          clientRequestId: inner['clientRequestId'],
          outcome: 'ok',
          revision: 0,
          result: { removed: true },
        }),
      }
    })

    await transport.removeSession(CONVERSATION_ID)

    expect(sent[0]?.['type']).toBe('conversation.remove')
    expect(sent[0]?.['conversationId']).toBe(CONVERSATION_ID)
    // `null` by contract: there is no later state a revision would protect, and refusing a delete
    // because another tab typed something is the wrong answer.
    expect(sent[0]?.['expectedRevision']).toBeNull()
    // No field names the target — the envelope's conversation is what gets removed, so the command
    // goes through the same ownership check as every other `conversation.*`.
    expect(sent[0]).not.toHaveProperty('workspaceId')
  })

  /**
   * `listPendingPermissions` answers from the snapshot, not from this tab's stream (D-8).
   *
   * The poll loop starts at the snapshot's cursor, so a `permission.requested` raised before the tab
   * opened is never replayed — and the old implementation intersected the snapshot's ids with what it
   * had received, so a waiting prompt read as `[]` and the agent looked stopped for no reason.
   */
  it('reads the waiting prompts out of a cold snapshot, whole enough to answer', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const pending = {
      permissionId: 'perm_Rb_W3ph7AOl5nbYwDWh1XA',
      turnId: 'turn_qfZyml9VRL9QpLdoQ0P5cQ',
      requestHash: 'qQlfSXfHPS3hIXn0aVms9bHQAbbdDPYpY13VEINSQbE',
      toolName: 'Bash',
      summary: 'yarn build 를 실행합니다',
      options: [
        // The labels are the agent's own, and ACP writes them in English — which is what
        // `isDenial` reads, exactly as it does on the `permission.requested` path.
        { optionId: 'allow-once', label: 'Allow once' },
        { optionId: 'deny', label: 'Reject' },
      ],
      expiresAtMs: 1789000203000,
    }
    device.stub(`GET /v1/conversations/${CONVERSATION_ID}`, async () => ({
      body: await device.sealSnapshot(
        CONVERSATION_ID,
        {
          type: 'conversation.snapshot',
          conversationId: CONVERSATION_ID,
          generation: 1,
          seq: 4,
          emittedAtMs: 1789000130000,
          revision: 3,
          state: 'running',
          kind: 'issue',
          orgId: 'org_9f3c21',
          projectId: null,
          issueCode: 'DEV-1284',
          workspaceId: WORKSPACE_ID,
          runnerId: 'rnr_claude',
          model: 'sonnet',
          mode: 'plan',
          title: 'DEV-1284',
          turns: [],
          pendingPermissionIds: [pending.permissionId],
          pendingPermissions: [pending],
          truncatedBeforeSeq: null,
        },
        4,
      ),
    }))

    // Nothing has been subscribed and no event has been delivered — the state of a fresh tab.
    const waiting = await transport.listPendingPermissions(CONVERSATION_ID)
    expect(waiting).toHaveLength(1)
    expect(waiting[0]?.requestId).toBe(pending.permissionId)
    expect(waiting[0]?.params.toolName).toBe('Bash')
    // The tool heads the box and what it would do is its body (IST-7).
    expect(waiting[0]?.params.toolCall?.title).toBe('Bash')
    expect(JSON.stringify(waiting[0]?.params.toolCall?.content)).toContain('yarn build 를 실행합니다')
    // The refusing choice is styled differently, so it has to be recognised as one.
    expect(waiting[0]?.params.options?.map((o) => [o.optionId, o.kind])).toEqual([
      ['allow-once', undefined],
      ['deny', 'reject_once'],
    ])

    // And the answer can now be sent, which is the other half of the defect: `permission.respond`
    // has to echo `turnId` and `requestHash`, and a tab that never saw the request had neither.
    const answered: Record<string, unknown>[] = []
    device.stub(
      `POST /v1/conversations/${CONVERSATION_ID}/permissions/${pending.permissionId}/respond`,
      async (request) => {
        const inner = (await device.openCommand(request.body as never)) as unknown as Record<
          string,
          unknown
        >
        answered.push(inner)
        return {
          body: await device.sealEvent(CONVERSATION_ID, {
            type: 'command.completed',
            conversationId: CONVERSATION_ID,
            generation: 1,
            seq: 5,
            emittedAtMs: 1789000130400,
            commandId: inner['commandId'],
            clientRequestId: inner['clientRequestId'],
            outcome: 'ok',
            revision: 3,
            result: { decision: 'allow' },
          }),
        }
      },
    )
    await transport.respondPermission({
      sessionId: CONVERSATION_ID,
      requestId: pending.permissionId,
      optionId: 'allow-once',
    })
    expect(answered[0]?.['turnId']).toBe(pending.turnId)
    expect(answered[0]?.['requestHash']).toBe(pending.requestHash)
    expect(answered[0]?.['decision']).toBe('allow')
  })

  /**
   * `AskUserQuestion` over the relay. The prompt used to arrive with no questions, so the dialog drew
   * 허용/거부 over a question whose whole point was its choices — and had no way to send the pick back.
   */
  describe('a question prompt', () => {
    const questions = [
      { question: '어떻게 할까요?', header: 'branch', options: [{ label: '버리고 삭제' }, { label: '커밋 후 삭제' }] },
    ]
    const pending = {
      permissionId: 'perm_Rb_W3ph7AOl5nbYwDWh1XA',
      turnId: 'turn_qfZyml9VRL9QpLdoQ0P5cQ',
      requestHash: 'qQlfSXfHPS3hIXn0aVms9bHQAbbdDPYpY13VEINSQbE',
      toolName: 'AskUserQuestion',
      summary: 'AskUserQuestion',
      options: [
        { optionId: 'allow', label: '허용' },
        { optionId: 'deny', label: '거부' },
      ],
      expiresAtMs: 1789000203000,
    }

    async function answerOver(record: Record<string, unknown>, answers: Record<string, string> | null) {
      const device = await DeviceDouble.create()
      const transport = await transportOver(device)
      device.stub(`GET /v1/conversations/${CONVERSATION_ID}`, async () => ({
        body: await device.sealSnapshot(
          CONVERSATION_ID,
          {
            type: 'conversation.snapshot',
            conversationId: CONVERSATION_ID,
            generation: 1,
            seq: 4,
            emittedAtMs: 1789000130000,
            revision: 3,
            state: 'running',
            kind: 'issue',
            orgId: 'org_9f3c21',
            projectId: null,
            issueCode: 'DEV-1284',
            workspaceId: WORKSPACE_ID,
            runnerId: 'rnr_claude',
            model: 'sonnet',
            mode: 'plan',
            title: 'DEV-1284',
            turns: [],
            pendingPermissionIds: [pending.permissionId],
            pendingPermissions: [record as never],
            truncatedBeforeSeq: null,
          },
          4,
        ),
      }))
      const waiting = await transport.listPendingPermissions(CONVERSATION_ID)
      const sent: Record<string, unknown>[] = []
      device.stub(
        `POST /v1/conversations/${CONVERSATION_ID}/permissions/${pending.permissionId}/respond`,
        async (request) => {
          const inner = (await device.openCommand(request.body as never)) as unknown as Record<string, unknown>
          sent.push(inner)
          return {
            body: await device.sealEvent(CONVERSATION_ID, {
              type: 'command.completed',
              conversationId: CONVERSATION_ID,
              generation: 1,
              seq: 5,
              emittedAtMs: 1789000130400,
              commandId: inner['commandId'],
              clientRequestId: inner['clientRequestId'],
              outcome: 'ok',
              revision: 3,
              result: { decision: 'allow' },
            }),
          }
        },
      )
      await transport.respondPermission({ sessionId: CONVERSATION_ID, requestId: pending.permissionId, optionId: 'allow', answers })
      await transport.dispose()
      return { request: waiting[0], sent: sent[0] }
    }

    it('carries its choices to the dialog and the pick back to the app', async () => {
      const { request, sent } = await answerOver({ ...pending, questions }, { '어떻게 할까요?': '커밋 후 삭제' })
      expect(request?.params.questions).toEqual(questions)
      expect(sent?.['decision']).toBe('allow')
      expect(sent?.['answers']).toEqual({ '어떻게 할까요?': '커밋 후 삭제' })
      // The prompt's own generation. The app checks it exactly, and a hard-coded 0 made every answer
      // in a restarted conversation come back `stale_generation`.
      expect(sent?.['generation']).toBe(1)
    })

    it('leaves an ordinary prompt as it was', async () => {
      // The negative control: no questions on the prompt, no `answers` on the wire.
      const { request, sent } = await answerOver(pending, null)
      expect(request?.params.questions).toBeUndefined()
      expect(sent).not.toHaveProperty('answers')
    })
  })

})

describe('LocalRelayTransport runners and settings', () => {
  // ── RLY-3-1: 러너·설정 ─────────────────────────────────────────────────────

  /**
   * One stub for the whole group. Every assertion below is about the command that went out and the
   * value that came back, so the answers are canned rather than computed.
   */
  function stubControl(
    device: DeviceDouble,
    answer: (inner: Record<string, unknown>) => unknown,
  ): Record<string, unknown>[] {
    const sent: Record<string, unknown>[] = []
    device.stub('POST /v1/conversations/-/commands', async (request) => {
      const inner = (await device.openCommand(request.body as never)) as unknown as Record<
        string,
        unknown
      >
      sent.push(inner)
      return {
        body: await device.sealEvent(CONTROL_CONVERSATION_ID, {
          type: 'command.completed',
          conversationId: CONTROL_CONVERSATION_ID,
          generation: 0,
          seq: 0,
          emittedAtMs: 1789000130400,
          commandId: inner['commandId'],
          clientRequestId: inner['clientRequestId'],
          outcome: 'ok',
          revision: 0,
          result: answer(inner),
        }),
      }
    })
    return sent
  }

  /** A rejection with a given code, for the three RLY-3-1 refusals. */
  function stubRejection(device: DeviceDouble, code: string): void {
    device.stub('POST /v1/conversations/-/commands', async (request) => {
      const inner = (await device.openCommand(request.body as never)) as unknown as Record<
        string,
        unknown
      >
      return {
        body: await device.sealEvent(CONTROL_CONVERSATION_ID, {
          type: 'command.rejected',
          conversationId: CONTROL_CONVERSATION_ID,
          generation: 0,
          seq: 0,
          emittedAtMs: 1789000130400,
          commandId: inner['commandId'],
          clientRequestId: inner['clientRequestId'],
          code,
          message: '대상 컴퓨터에서 처리해야 합니다',
          currentRevision: null,
          retryable: false,
        }),
      }
    })
  }

  // P4 plan §4.1 — the fixture `variants/runners.ask.default-runner.json`: no runnerId means the app
  // picks; the answer is `{ text, truncated?, usage? }` (`RelayAskAnswer`).
  it('asks without a runner of its own choosing and reads the whole answer', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = stubControl(device, () => ({
      text: '요약입니다.',
      truncated: true,
      usage: { inputTokens: 120, outputTokens: 30, costUsd: 0.001, bogus: 1, contextTokens: 'many' },
    }))

    const answer = await transport.ask({ prompt: '이 문서를 한 문장으로 요약하세요.', model: '', attachmentIds: [] })
    await transport.ask({ prompt: 'p', runnerId: 'rnr_kU3pQ1ZaH7bNmX0lTvE9Aw', model: 'sonnet', effort: 'low' })

    expect(answer).toEqual({ text: '요약입니다.', truncated: true, usage: { inputTokens: 120, outputTokens: 30, costUsd: 0.001 } })
    const fields = (inner: Record<string, unknown>) =>
      Object.keys(inner).filter((k) => !['type', 'commandId', 'clientRequestId', 'conversationId', 'generation', 'issuedAtMs', 'expectedRevision'].includes(k))
    expect(sent[0]!['type']).toBe('runners.ask')
    expect(fields(sent[0]!)).toEqual(['prompt'])
    expect(sent[1]).toMatchObject({ runnerId: 'rnr_kU3pQ1ZaH7bNmX0lTvE9Aw', model: 'sonnet', effort: 'low' })
  })

  it('reads an answer with only text, as a P3 app sends it', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    stubControl(device, () => ({ text: '답' }))
    expect(await transport.ask({ prompt: 'p' })).toEqual({ text: '답' })
  })

  // P4 — README §3.2 러너·설정: the projection's account fields, `roles`, and the spec's `tools` /
  // `maxOutputTokens`. The stub adds the values the contract does not name; the answers as the app
  // writes them are the fixtures of the next test.
  it('reads the account fields and roles, and sends the tools switch and output ceiling', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = stubControl(device, (inner) => {
      switch (inner['type']) {
        case 'runners.list':
          return {
            runners: [
              { runnerId: 'rnr_a', kind: 'cli', type: 'claude', name: 'C', models: [], hasApiKey: false, envCount: 0,
                billing: 'subscription', managed: true, signedIn: false, limited: true, tools: 'always', oneshot: 'restricted', ask: true,
                prices: { m1: { inPerMTok: 1, outPerMTok: 2.5 }, m2: { inPerMTok: 0, outPerMTok: 0 } }, modelLabels: { 'hf-x-1': 'Qwen4 35B', m2: 5 } },
              // A value the contract does not name is dropped rather than passed on. A price map with
              // one unreadable entry is dropped whole: a page writes the whole map back.
              { runnerId: 'rnr_b', kind: 'http', type: 'ollama', name: 'O', models: [], hasApiKey: false, envCount: 0,
                billing: 'free', tools: 'sometimes', ask: 'yes', prices: { m1: { inPerMTok: 1, outPerMTok: 2 }, m2: { inPerMTok: -1 } }, modelLabels: { m1: 7, m2: '' } },
              // A P3 app: none of them.
              { runnerId: 'rnr_c', kind: 'http', type: 'ollama', name: 'P3', models: [], hasApiKey: false, envCount: 0 },
            ],
          }
        case 'settings.get':
        case 'settings.put':
          return {
            session: {
              idleTimeoutMin: 30,
              connectMcp: false,
              roles: { chat: { runnerId: 'rnr_a', model: 'opus' }, work: { runnerId: 'rnr_b' }, screen: { model: 'x' } },
            },
          }
        default:
          return { runnerId: 'rnr_b', kind: 'http', type: 'openai-compat', name: 'O', models: [], hasApiKey: false, envCount: 0, tools: 'opt-in' }
      }
    })

    const [a, b, c] = await transport.listRunners()
    expect(a).toMatchObject({ billing: 'subscription', managed: true, signedIn: false, limited: true, tools: 'always', oneshot: 'restricted', ask: true })
    expect(a!.prices).toEqual({ m1: { inPerMTok: 1, outPerMTok: 2.5 }, m2: { inPerMTok: 0, outPerMTok: 0 } })
    expect(a!.modelLabels).toEqual({ 'hf-x-1': 'Qwen4 35B' })
    for (const key of ['billing', 'tools', 'ask', 'managed', 'signedIn', 'limited', 'oneshot', 'prices', 'modelLabels']) {
      expect(b).not.toHaveProperty(key)
      expect(c).not.toHaveProperty(key)
    }
    const settings = await transport.getSessionSettings()
    expect(settings.roles).toEqual({ chat: { runnerId: 'rnr_a', model: 'opus' }, work: { runnerId: 'rnr_b' } })
    await transport.setSessionSettings({ ...settings, roles: { work: { runnerId: 'rnr_a' } } })
    const updated = await transport.updateRunner('rnr_b', {
      kind: 'http', id: 'rnr_b', type: 'openai-compat', name: 'O', baseUrl: 'http://127.0.0.1:8080/v1', models: [], toolsSwitch: 'on', maxOutputTokens: 4096,
    })

    expect(sent[2]!['session']).toEqual({ idleTimeoutMin: 30, connectMcp: false, roles: { work: { runnerId: 'rnr_a' } } })
    expect(sent[3]!['runner']).toMatchObject({ tools: 'on', maxOutputTokens: 4096 })
    expect(updated.tools).toBe('opt-in')
  })

  // The answers as the app writes them: `variants/command.completed.runners-list.json` (the
  // projection `runners::masked` writes), `…settings-get.json` (roles set) and `…runners-ask.json`
  // (an answer with usage). Each test in Rust builds the same body with the app's own code.
  it('reads the runner projection, the settings with roles and an ask answer as the app writes them', async () => {
    const result = (name: string) =>
      (JSON.parse(readFileSync(new URL(`../../../../protocol/fixtures/variants/command.completed.${name}.json`, import.meta.url), 'utf8')) as { inner: { result: Record<string, unknown> } }).inner.result
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    stubControl(device, (inner) =>
      result({ 'runners.list': 'runners-list', 'settings.get': 'settings-get', 'runners.ask': 'runners-ask' }[inner['type'] as string]!),
    )

    const [keyed, account, oneshot, lan] = await transport.listRunners()
    const settings = await transport.getSessionSettings()
    const answer = await transport.ask({ prompt: '이 문서를 한 문장으로 요약하세요.' })

    expect(keyed).toMatchObject({
      kind: 'cli', id: 'rnr_8_YKxGubwT9Py97i4qTakQ', hasApiKey: true, envCount: 2,
      // A credential-shaped key's value comes back empty; any other value as stored.
      env: { ANTHROPIC_API_KEY: '', ANTHROPIC_BASE_URL: 'https://proxy.example.test' },
      defaultEffort: 'high', defaultMode: 'plan', protocol: 'stream-json',
      billing: 'metered', managed: false, tools: 'always', ask: true,
    })
    expect(account).toMatchObject({ billing: 'subscription', managed: true, signedIn: true, limited: true })
    expect(oneshot).toMatchObject({ protocol: null, oneshot: 'unrestricted', ask: false, tools: 'none', promptInArgv: true })
    expect(keyed).not.toHaveProperty('promptInArgv')
    // Keyless and off the loopback: `local` all the same.
    expect(lan).toMatchObject({ kind: 'http', billing: 'local', ask: true })
    expect(keyed).not.toHaveProperty('signedIn')
    expect(settings).toMatchObject({
      idleTimeoutMin: 30,
      connectMcp: true,
      defaultRunnerId: 'rnr_8_YKxGubwT9Py97i4qTakQ',
      mcpConfigured: true,
      roles: { chat: { runnerId: 'rnr_8_YKxGubwT9Py97i4qTakQ', model: 'claude-opus-5' }, work: { runnerId: 'rnr_Ln7kP2mQ5sV8xZ1cB4nM6q' } },
    })
    expect(answer).toEqual(result('runners-ask'))
  })

  // P4 — a host tool still running when the page reloads. Its row is rebuilt from the snapshot's
  // `parts` (`variants/conversation.snapshot.parts.json`), and its result arrives live afterwards:
  // the row has to remember `source` for the result to count as the host's (`onToolDone`).
  it('reports a host call rebuilt from the snapshot as the host’s when its result arrives after a reload', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const { inner: snapshot } = JSON.parse(
      readFileSync(new URL('../../../../protocol/fixtures/variants/conversation.snapshot.parts.json', import.meta.url), 'utf8'),
    ) as { inner: Record<string, unknown> }
    const conversationId = snapshot['conversationId'] as string
    const cursor = snapshot['seq'] as number
    const generation = snapshot['generation'] as number
    device.stub(`GET /v1/conversations/${conversationId}`, async () => ({
      body: await device.sealSnapshot(conversationId, snapshot, cursor),
    }))
    device.stub(`GET /v1/conversations/${conversationId}/events`, async () => ({
      body: await device.sealEventPage(conversationId, [], cursor, generation),
    }))
    const sessions = new SessionStore(new FakeTarget(transport))
    const finished: ToolFinished[] = []
    sessions.onToolFinished((event) => finished.push(event))

    await sessions.restoreTimeline(conversationId)
    await sessions.init()
    const result = (seq: number, toolUseId: string, text: string) => ({
      type: 'conversation.tool-result',
      conversationId,
      generation,
      seq,
      emittedAtMs: 1789000095000,
      turnId: 'turn_Aa3qW6eR9tY2uI5oP8aS1d',
      toolUseId,
      ok: true,
      text,
    })
    // The fixture's host call left open: its result arrives now.
    const open = (snapshot['turns'] as { parts?: { kind: string; toolUseId?: string; name?: string; ok?: boolean; source?: string }[] }[])
      .flatMap((t) => t.parts ?? [])
      .find((p) => p.kind === 'toolCall' && p.source === 'host' && p.ok === undefined)!
    transport.apply(conversationId, result(cursor + 1, open.toolUseId!, '{"id":4}') as never)
    transport.apply(conversationId, result(cursor + 2, 'toolu_01ReadmeC', 'readme') as never)
    sessions.dispose()
    await transport.dispose()

    expect(sessions.timelineOf(conversationId).filter((i) => i.kind === 'tool').map((i) => i.source)).toEqual(['host', 'host', undefined])
    expect(finished).toEqual([
      { sessionId: conversationId, name: open.name, source: 'host', ok: true, result: 'id: 4' },
      { sessionId: conversationId, name: 'Read', ok: true, result: 'readme' },
    ])
  })

  it('maps each runner and settings method onto its inner command', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = stubControl(device, (inner) => {
      switch (inner['type']) {
        case 'runners.probe':
          return {
            candidates: [
              {
                kind: 'cli',
                type: 'claude',
                name: 'Claude Code',
                available: true,
                version: '1.2.3',
              },
              {
                kind: 'http',
                type: 'ollama',
                name: 'Ollama',
                available: true,
                baseUrl: 'http://localhost:11434/v1',
                models: ['qwen3:8b'],
              },
              {
                kind: 'http',
                type: 'openai-compat',
                name: 'Local API proxy (127.0.0.1:8317)',
                available: true,
                baseUrl: 'http://127.0.0.1:8317/v1',
                models: [],
                needsKey: true,
              },
            ],
          }
        case 'runners.test':
          return { ok: true, message: '러너가 응답했습니다.' }
        case 'runners.remove':
          return { removed: true }
        case 'settings.get':
        case 'settings.put':
          return {
            session: { idleTimeoutMin: 30, connectMcp: false, defaultRunnerId: 'rnr_a' },
            hasDefaultCwd: true,
          }
        default:
          return {
            runnerId: 'rnr_a',
            kind: 'http',
            type: 'openai-compat',
            name: '사내 프록시',
            models: ['gpt-5'],
            hasApiKey: true,
            envCount: 0,
          }
      }
    })

    const candidates = await transport.probeRunners()
    await transport.addRunner({
      kind: 'http',
      id: '',
      type: 'openai-compat',
      name: '사내 프록시',
      baseUrl: 'https://proxy.example.test/v1',
      apiKey: 'sk-canary',
      models: ['gpt-5'],
    })
    await transport.updateRunner('rnr_a', {
      kind: 'http',
      id: 'rnr_a',
      type: 'openai-compat',
      name: '사내 프록시',
      baseUrl: 'https://proxy.example.test/v1',
      // The placeholder the app shows for a secret it will not repeat. Sending it back would
      // store the bullets; omitting the field is what says "keep the stored one".
      apiKey: '••••••••',
      models: ['gpt-5'],
    })
    await transport.removeRunner('rnr_a')
    const test = await transport.testRunner('rnr_a')
    await transport.getSessionSettings()
    const saved = await transport.setSessionSettings({
      idleTimeoutMin: 30,
      connectMcp: false,
      defaultCwd: '/Users/someone/work',
      defaultRunnerId: 'rnr_a',
    })

    expect(sent.map((inner) => inner['type'])).toEqual([
      'runners.probe',
      'runners.add',
      'runners.update',
      'runners.remove',
      'runners.test',
      'settings.get',
      'settings.put',
    ])
    // Every one is a control read/write: conversation `-`, generation 0, no revision.
    for (const inner of sent) {
      expect(inner['conversationId']).toBe(CONTROL_CONVERSATION_ID)
      expect(inner['generation']).toBe(0)
      expect(inner['expectedRevision']).toBeNull()
    }

    expect(sent[1]).toMatchObject({
      runner: {
        type: 'openai-compat',
        name: '사내 프록시',
        baseUrl: 'https://proxy.example.test/v1',
        apiKey: 'sk-canary',
      },
    })
    expect((sent[2]!['runner'] as Record<string, unknown>)['apiKey']).toBeUndefined()
    expect(sent[3]).toMatchObject({ runnerId: 'rnr_a' })
    expect(test).toEqual({ ok: true, detail: '러너가 응답했습니다.' })

    // `defaultCwd` is an absolute path and never travels (design §5) — neither out…
    expect(JSON.stringify(sent[6])).not.toContain('/Users/')
    expect(sent[6]!['session']).toEqual({
      idleTimeoutMin: 30,
      connectMcp: false,
      defaultRunnerId: 'rnr_a',
    })
    // …nor back. `mcpConfigured` is read-only (RLY-3-8): it comes off the answer's `mcp` block,
    // which this stub does not send, and it is never part of what a `put` carries.
    expect(saved).toEqual({
      idleTimeoutMin: 30,
      connectMcp: false,
      defaultCwd: '',
      defaultRunnerId: 'rnr_a',
      mcpConfigured: false,
    })
    expect(sent[6]).not.toHaveProperty('mcp')

    // A candidate names a type, never a path on that machine.
    expect(candidates).toEqual([
      {
        kind: 'cli',
        type: 'claude',
        displayName: 'Claude Code',
        binaryPath: '',
        versionOutput: '1.2.3',
      },
      {
        kind: 'http',
        type: 'ollama',
        displayName: 'Ollama',
        baseUrl: 'http://localhost:11434/v1',
        models: ['qwen3:8b'],
      },
      // Found, answering only that it wants a key.
      {
        kind: 'http',
        type: 'openai-compat',
        displayName: 'Local API proxy (127.0.0.1:8317)',
        baseUrl: 'http://127.0.0.1:8317/v1',
        models: [],
        needsKey: true,
      },
    ])
  })

  it('says a credential is set without ever holding one', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    stubControl(device, () => ({
      runners: [
        {
          runnerId: 'rnr_a',
          kind: 'http',
          type: 'openai-compat',
          name: '사내 프록시',
          models: ['gpt-5'],
          hasApiKey: true,
          envCount: 0,
        },
        {
          runnerId: 'rnr_b',
          kind: 'cli',
          type: 'claude',
          name: 'Claude Code',
          models: [],
          hasApiKey: false,
          envCount: 2,
          env: { CLAUDE_CONFIG_DIR: '/Users/me/.claude-one', FOO: 'bar' },
        },
      ],
    }))

    const runners = await transport.listRunners()

    expect(runners[0]).toMatchObject({ id: 'rnr_a', kind: 'http', hasApiKey: true })
    // The environment comes back whole: the env editor shows it and sends it back on save.
    expect(runners[1]).toMatchObject({
      id: 'rnr_b',
      kind: 'cli',
      hasApiKey: false,
      envCount: 2,
      env: { CLAUDE_CONFIG_DIR: '/Users/me/.claude-one', FOO: 'bar' },
    })
    // The value is not in the answer, so it is not in the object either — and neither is the
    // machine's own detail (base URL, binary path), which the protocol does not carry.
    expect((runners[0] as { apiKey?: string }).apiKey).toBeUndefined()
    expect(runners[0]).toMatchObject({ baseUrl: '' })
    expect(runners[1]).toMatchObject({ binary: '' })
  })

  // The transport half: the refusal reaches the caller with its own code. The other half — that each
  // code has its own sentence rather than the generic one — moved with the dictionaries to
  // @ari/agent-ui (`src/adapter/viewModels.test.ts`), which is where the words now live (P5).
  it.each([
    ['native_confirm_required'],
    ['native_denied'],
    ['secret_store_unavailable'],
    // RLY-5-4: the target computer paused this server's connection. Its own message, because the
    // thing to do about it ("resume it in the menu bar") is nothing like any other refusal's.
    ['paused'],
  ])('surfaces %s as its own message rather than one refusal for all', async (code) => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    stubRejection(device, code)

    const error = await transport
      .addRunner({
        kind: 'cli',
        id: '',
        type: 'custom',
        name: '사내 에이전트',
        binary: '/opt/acme/bin/agent',
        argsTemplate: ['{{prompt}}'],
        stdinMode: 'arg',
        models: [],
        cwdRequired: true,
      })
      .catch((e: unknown) => e)

    expect(error).toBeInstanceOf(RelayCommandRejectedError)
    expect((error as RelayCommandRejectedError).rejectionCode).toBe(code)
  })
})

// The `agentTargetStore` cases that waited here for P5: "answers supports() …" and "reports 연결 안 됨 …"
// are revived in `stores/targetStore.test.ts`; "offers the pairing of this page and never another
// deployment" went with browser pairing (Q9) — an app window's approval comes from the app, per document.

// A write or edit approval carries a bounded description of the change (`change`, additive). With
// it the box draws the change; without it, the request is what it was: the tool over its summary.
describe('a permission request’s change', () => {
  const record = {
    permissionId: 'perm_1', turnId: 'turn_1', requestHash: 'h', toolName: 'Edit', summary: '/w/a.ts',
    options: [{ optionId: 'allow', label: '허용' }], expiresAtMs: 0,
  }
  const blocks = (r: object) => permissionRequestOf('conv_1', r as never).params.toolCall?.content ?? []

  it('becomes a diff block beside the summary, with what was cut or left out', () => {
    const edit = blocks({ ...record, change: { tool: 'edit', path: '/w/a.ts', oldText: 'a\n', newText: 'b\n', truncated: true } })
    expect(edit).toContainEqual({ type: 'diff', path: '/w/a.ts', oldText: 'a\n', newText: 'b\n', truncated: true })
    expect(edit).toContainEqual({ type: 'content', content: { type: 'text', text: '/w/a.ts' } })
    const write = blocks({ ...record, toolName: 'Write', change: { tool: 'write', path: '/w/b.ts', newText: 'x' } })
    expect(write).toContainEqual({ type: 'diff', path: '/w/b.ts', newText: 'x', wholeFile: true })
    const binary = blocks({ ...record, change: { tool: 'edit', path: '/w/c.bin', omitted: 'binary' } })
    expect(binary).toContainEqual({ type: 'diff', path: '/w/c.bin', omitted: 'binary' })
  })

  it('reads the app’s own fixture of an edit approval into a diff block', () => {
    const { inner } = JSON.parse(
      readFileSync(new URL('../../../../protocol/fixtures/variants/permission.requested.change.json', import.meta.url), 'utf8'),
    ) as { inner: Record<string, unknown> & { change: { path: string; oldText: string; newText: string } } }
    expect(blocks(inner)).toContainEqual({ type: 'diff', path: inner.change.path, oldText: inner.change.oldText, newText: inner.change.newText })
  })

  // S-48: several edits, every occurrence, a notebook cell, codex's files — one unified diff.
  it('carries a patch as a unified diff, drawn as it is', () => {
    const { inner } = JSON.parse(
      readFileSync(new URL('../../../../protocol/fixtures/variants/permission.requested.change-patch.json', import.meta.url), 'utf8'),
    ) as { inner: Record<string, unknown> & { change: { path: string; newText: string } } }
    expect(blocks(inner)).toContainEqual({ type: 'diff', path: inner.change.path, unified: inner.change.newText })
    const cut = blocks({ ...record, change: { tool: 'patch', path: '/w/a.ts', newText: '@@ -1 +1 @@\n-a\n+b\n', truncated: true } })
    expect(cut).toContainEqual({ type: 'diff', path: '/w/a.ts', unified: '@@ -1 +1 @@\n-a\n+b\n', truncated: true })
  })

  it('is left out when absent or unreadable, and the request is as before', () => {
    const before = permissionRequestOf('conv_1', record as never)
    for (const change of [undefined, null, 'x', { tool: 'edit' }, { tool: 'move', path: '/w', newText: '' }, { tool: 'edit', path: '/w', newText: 1 }]) {
      expect(permissionRequestOf('conv_1', { ...record, change } as never)).toEqual(before)
    }
    expect(before.params.toolCall).toEqual({ title: 'Edit', content: [{ type: 'content', content: { type: 'text', text: '/w/a.ts' } }] })
  })
})
