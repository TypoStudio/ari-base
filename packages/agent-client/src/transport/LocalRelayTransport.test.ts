// The transport over the loopback relay, and the target store that chooses it (RLY-2-9).

import { readFileSync } from 'node:fs'

import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it } from 'vitest'

import { RelayClient } from '@/agent/relay/client'
import { DeviceDouble, RELAY_LOCAL_CAPABILITIES } from '@/agent/relay/deviceDouble'
import { CONTROL_CONVERSATION_ID } from '@/agent/relay/protocol'
import { PAIRING_STORAGE_PREFIX, type PairedDevice } from '@/agent/relay/pairing'
import { clearPathScopes } from '@/agent/relay/transportShared'
import {
  AgentFeatureUnsupportedError,
  ATTACHMENT_CHUNK_BYTES,
  LocalRelayTransport,
  RelayCommandRejectedError,
} from './LocalRelayTransport'
import type { AgentSession, SessionStreamEvent } from './AgentTransport'

/** A `localStorage` and a `location`, the two browser globals the target store reads. */
function stubBrowser(origin: string): void {
  const store = new Map<string, string>()
  ;(globalThis as Record<string, unknown>)['localStorage'] = {
    getItem: (key: string) => store.get(key) ?? null,
    setItem: (key: string, value: string) => void store.set(key, value),
    removeItem: (key: string) => void store.delete(key),
  }
  ;(globalThis as Record<string, unknown>)['window'] = { location: { origin } }
}

function savePairing(paired: PairedDevice): void {
  localStorage.setItem(PAIRING_STORAGE_PREFIX + paired.deploymentId, JSON.stringify(paired))
}

async function transportOver(device: DeviceDouble): Promise<LocalRelayTransport> {
  return new LocalRelayTransport(new RelayClient(device.pairing, device.clientDeps()))
}

/** The one workspace the git stub knows about, and the prefix it is registered under. */
const WORKSPACE_ID = 'wks_OLe8tU4HoS9xjMAJuz16yA'
const CONVERSATION_ID = 'conv_eBDSuDrJ2V6vMAmsykyHJg'

/**
 * A target computer that answers the six `workspace.git-*` reads (RLY-3-3).
 *
 * The answers are the masked shapes the app really produces — a repository is its handle (`api`),
 * a changed file is repository-relative — because the point of these tests is that nothing on
 * either side of the wire is an absolute path. Returns the list of inner commands it received.
 */
function gitStub(
  device: DeviceDouble,
  workspaces: { projectPrefix: string; workspaceId: string }[] = [
    { projectPrefix: 'DEV', workspaceId: WORKSPACE_ID },
  ],
): Record<string, unknown>[] {
  const sent: Record<string, unknown>[] = []
  const file = { path: 'src/a.js', status: 'M', additions: 1, deletions: 0, uncommitted: true }
  device.stub('POST /v1/conversations/-/commands', async (request) => {
    const inner = (await device.openCommand(request.body as never)) as unknown as Record<
      string,
      unknown
    >
    sent.push(inner)
    const result = ((): unknown => {
      switch (inner['type']) {
        case 'workspace.list':
          return { workspaces: workspaces.map((w) => ({ ...w, hasRoot: true })) }
        case 'workspace.git-status':
          return { repos: [{ name: 'api', branches: [], extraWorktrees: [] }] }
        case 'workspace.git-stages':
          return { stages: [{ code: 'DEV-412', stage: 'working', repos: [] }] }
        case 'workspace.git-changes':
          return {
            repos: [
              {
                name: 'api',
                path: 'api',
                branches: [
                  {
                    branch: 'feature/DEV-412',
                    base: 'develop',
                    worktree: 'api',
                    files: [file],
                    commits: [],
                    emptyReason: null,
                  },
                ],
              },
            ],
          }
        case 'workspace.git-file-diff':
          return { diff: '--- a/src/a.js\n+++ b/src/a.js\n', truncated: false }
        case 'workspace.git-commit-files':
          return { files: [{ ...file, uncommitted: false }] }
        default:
          return {}
      }
    })()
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
        result,
      }),
    }
  })
  return sent
}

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

/** The `workspace.list` answer every 작업 test starts from. */
const ONE_WORKSPACE = {
  workspaces: [{ projectPrefix: 'DEV', workspaceId: WORKSPACE_ID, hasRoot: true }],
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

    expect(capabilities.protocolVersions).toEqual([1])
    expect(capabilities.features.session).toBe('direct')
    expect(capabilities.features.folderPick).toBe('native')
    // P1 removed the app's git reads; the row stays until protocol v2.
    expect(capabilities.features.git).toBe('unsupported')
    // RLY-3-11: `direct`, and now truthfully so — `listProjectMappings` reads `workspace.list`.
    expect(capabilities.features.projects).toBe('direct')
    expect(capabilities.features.sessionDelete).toBe('direct')
    // A feature the app did not answer for is not assumed to work.
    expect(capabilities.features.widget).toBe('unsupported')
  })

  /**
   * The parity check that makes the tests above worth anything (RLY-3-11, D-2).
   *
   * RLY-3-10 found the device double answering a feature table that differed from the shipped app's
   * on six keys, so `expect(supports('projects')).toBe('unsupported')` passed while the real app
   * said `direct` and three transport methods threw. Both sides now read
   * `desktop/protocol/fixtures/capabilities/capabilities.json`, which `src/capabilities.rs` writes, so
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
      // RLY-3-1 moved `probeRunners` and the four runner writes onto real commands, and RLY-3-5
      // moved `pickFiles` — it is `attachment.pick` now, and its refusal is the app answering
      // `native_confirm_required`, which the attachment tests below assert. `authenticateSession`
      // is still one: a CLI login happens in that computer's own window and v1 has no command.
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

    // RLY-3-11 emptied the `unsupported` list for this transport: `listCliSessions` is
    // `workspace.cli-sessions`, `listProjectMappings` is `workspace.list`, and `removeSession` is
    // `conversation.remove`. What is left is the `native` pair above — the two the OS has to answer.
    //
    // The replacement for the old assertion is that a *mapping the target has not finished setting
    // up* is still a typed refusal and not an empty answer: a prefix with no workspace on the other
    // side cannot be created from here, because creating one means choosing a folder over there.
    const unmapped = await transport
      .setProjectMapping({ prefix: 'NOPE' })
      .catch((e: unknown) => e)
    expect(unmapped).toBeInstanceOf(AgentFeatureUnsupportedError)
    expect(unmapped).toMatchObject({
      feature: 'folderPick',
      support: 'native',
      message: 'agent.target.needsTargetComputer',
    })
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
      issueCode: 'DEV-1284',
      runnerId: 'rnr_8_YKxGubwT9Py97i4qTakQ',
      model: 'claude-opus-5',
      status: 'running',
      title: 'DEV-1284 로그인 만료 처리',
      permissionMode: 'plan',
      server: device.deploymentId,
    })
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
      streamId: 'turn_mdsi2P_sA4ZrpT79sGWunw:user',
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
    expect(JSON.parse(page1.text)).toMatchObject({ text: '두 번째', streamId: 'turn_older2:assistant' })
    const page2 = await transport.readOlderTranscript(conversationId)
    expect(page2.more).toBe(false)
    expect(JSON.parse(page2.text)).toMatchObject({ text: '첫 번째' })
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

  it('maps a GET /v1/conversations summary row onto the store shape', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    // Exactly the row README §8 fixes — one timestamp (`updatedAt`), and no creation time.
    device.conversations = [
      {
        conversationId: 'conv_summary_1',
        kind: 'issue',
        projectId: 'prj_1',
        issueCode: 'DEV-1284',
        revision: 4,
        generation: 1,
        updatedAt: 1789000130400,
        orgId: 'org_1',
        workspaceId: '/Users/me/src/tracker',
        runnerId: 'rnr_1',
        model: 'claude-opus-5',
        mode: 'plan',
        title: 'DEV-1284 로그인 만료 처리',
        state: 'running',
      },
    ]

    const sessions = await transport.listSessions()

    expect(sessions).toHaveLength(1)
    expect(sessions[0]).toMatchObject({
      id: 'conv_summary_1',
      issueCode: 'DEV-1284',
      runnerId: 'rnr_1',
      model: 'claude-opus-5',
      cwd: '/Users/me/src/tracker',
      status: 'running',
      permissionMode: 'plan',
      // The row has no creation time, so the list must not invent one that reorders on refresh.
      createdAt: 1789000130400,
      lastActivityAt: 1789000130400,
      server: device.deploymentId,
    })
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

  it('asks trigger.list for what the target computer skipped and why', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const skipped = { jobId: 'job_1', triggerId: 'trg_1', reason: 'no_mapping', prefix: 'FON' }
    const sent: Record<string, unknown>[] = []
    device.stub('POST /v1/conversations/-/commands', async (request) => {
      const inner = await device.openCommand(request.body as never)
      sent.push(inner as unknown as Record<string, unknown>)
      return {
        body: await device.sealEvent(CONTROL_CONVERSATION_ID, {
          type: 'command.completed',
          conversationId: CONTROL_CONVERSATION_ID,
          generation: 0,
          seq: 0,
          emittedAtMs: 1789000130400,
          commandId: inner.commandId,
          clientRequestId: inner.clientRequestId,
          outcome: 'ok',
          revision: 0,
          result: { running: [], skipped: [skipped] },
        }),
      }
    })

    const state = await transport.listTriggerState()

    // A control read: conversation `-`, generation 0, no revision, no arguments (README §3.2).
    expect(sent).toHaveLength(1)
    expect(sent[0]).toMatchObject({
      type: 'trigger.list',
      conversationId: CONTROL_CONVERSATION_ID,
      generation: 0,
      expectedRevision: null,
    })
    expect(state.skipped).toEqual([skipped])
    expect(state.running).toEqual([])
  })

  // IST-28. A poke is a control command with nothing in it but its type.
  it('sends trigger.poll-now as a bare control command', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent: Record<string, unknown>[] = []
    device.stub('POST /v1/conversations/-/commands', async (request) => {
      const inner = await device.openCommand(request.body as never)
      sent.push(inner as unknown as Record<string, unknown>)
      return {
        body: await device.sealEvent(CONTROL_CONVERSATION_ID, {
          type: 'command.completed',
          conversationId: CONTROL_CONVERSATION_ID,
          generation: 0,
          seq: 0,
          emittedAtMs: 1789000130400,
          commandId: inner.commandId,
          clientRequestId: inner.clientRequestId,
          outcome: 'ok',
          revision: 0,
          result: { accepted: true },
        }),
      }
    })

    await transport.pollTriggersNow()

    expect(sent).toHaveLength(1)
    expect(sent[0]).toMatchObject({
      type: 'trigger.poll-now',
      conversationId: CONTROL_CONVERSATION_ID,
      generation: 0,
      expectedRevision: null,
    })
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
    // into one paragraph once already.
    expect(seen[0]!.event.streamId).toBeUndefined()
    expect(seen[1]!.event).toMatchObject({
      channel: 'tool-result',
      toolUseId: 'toolu_1',
      ok: true,
      text: ' M web/src/stores/agentSessionStore.ts',
    })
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
    const sent = gitStub(device)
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

  // RLY-5-56. Clearing a default has to be said out loud. `JSON.stringify` drops an `undefined`
  // key, and the app reads an absent field as "leave what is stored" — so a mapping whose runner was
  // just set back to 기본 runner… would have arrived saying nothing about the runner at all.
  it('says a cleared default is empty rather than leaving it out', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = gitStub(device)

    await transport.setProjectMapping({ prefix: 'DEV' } as never)

    const write = sent.find((c) => c['type'] === 'workspace.set-defaults')!
    expect(write['defaultRunnerId']).toBe('')
    expect(write['defaultModel']).toBe('')
    expect(write['extraPrompt']).toBe('')
    // And a value still travels as itself.
    await transport.setProjectMapping({ prefix: 'DEV', defaultRunnerId: 'rnr_1' } as never)
    const second = sent.filter((c) => c['type'] === 'workspace.set-defaults').at(-1)!
    expect(second['defaultRunnerId']).toBe('rnr_1')
  })

  // RLY-5-53. The folder chooser a browser *can* reach: it runs on the target computer, the command
  // carries no path in either direction, and the answer is `hasRoot` rather than a directory.
  it('asks the target computer to open its folder chooser, and never names a path', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent: Record<string, unknown>[] = []
    device.stub('POST /v1/conversations/-/commands', async (request) => {
      const inner = (await device.openCommand(request.body as never)) as unknown as Record<
        string,
        unknown
      >
      sent.push(inner)
      const result =
        inner['type'] === 'workspace.list'
          ? { workspaces: [] }
          : { workspaceId: WORKSPACE_ID, projectPrefix: 'DEV', hasRoot: true }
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
          result,
        } as never),
      }
    })

    const mapping = await transport.registerProjectRoot({ prefix: 'DEV', orgId: 'org_1' })

    const register = sent.find((c) => c['type'] === 'workspace.register-root')!
    // Addressed by prefix, because this mapping has no workspace yet — that is the case a browser
    // could not do anything about before.
    expect(register['projectPrefix']).toBe('DEV')
    expect(register['orgId']).toBe('org_1')
    expect(register['workspaceId']).toBeUndefined()
    // Not one field of it is a path, in either direction.
    expect(JSON.stringify(register)).not.toContain('/')
    expect(mapping.hasRoot).toBe(true)
    // Nothing came back here because this double answered without a `root`; when the app does send
    // one (the loopback road, RLY-5-55) it lands on the mapping — see below.
    expect(mapping.sourcePath).toBeUndefined()
  })

  // RLY-5-55. On the loopback the app answers with the directory, and the screen shows it rather
  // than a stand-in sentence. `hasRoot` stays the question about existence for the other road.
  it('carries the root through when the app is willing to name it', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    device.stub('POST /v1/conversations/-/commands', async (request) => {
      const inner = (await device.openCommand(request.body as never)) as unknown as Record<
        string,
        unknown
      >
      const result =
        inner['type'] === 'workspace.list'
          ? {
              workspaces: [
                {
                  workspaceId: WORKSPACE_ID,
                  projectPrefix: 'DEV',
                  hasRoot: true,
                  root: '/Users/me/work/project',
                },
              ],
            }
          : {}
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
          result,
        } as never),
      }
    })

    const [mapping] = await transport.listProjectMappings()

    expect(mapping!.sourcePath).toBe('/Users/me/work/project')
    expect(mapping!.hasRoot).toBe(true)
  })

  // RLY-3-3. What matters about the git group is not that the calls succeed but that the browser
  // never names a directory: every command goes out with a `wks_` id it got from `workspace.list`,
  // and the repository it addresses afterwards is the handle the app itself minted.
  it('addresses git reads by workspace id, resolved from the issue code prefix', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = gitStub(device)

    const status = await transport.scanIssueGitStatus('DEV-412', true)
    const stages = await transport.scanIssueStages(['DEV-412', 'OPS-7', 'not-a-code-'])
    const changes = await transport.scanIssueChanges('DEV-412')
    const diff = await transport.readIssueFileDiff('DEV-412', {
      repoPath: 'api',
      branch: 'feature/DEV-412',
      base: 'develop',
      worktree: 'api',
      file: { path: 'src/a.js', status: 'M', additions: 1, deletions: 0, uncommitted: true },
    })
    const files = await transport.readCommitFiles('DEV-412', 'api', 'abc123')

    // The registry is asked once and reused: a screenful of rows must not cost a list per row.
    expect(sent.filter((c) => c['type'] === 'workspace.list')).toHaveLength(1)
    expect(sent.map((c) => c['type'])).toEqual([
      'workspace.list',
      'workspace.git-status',
      'workspace.git-stages',
      'workspace.git-changes',
      'workspace.git-file-diff',
      'workspace.git-commit-files',
    ])
    for (const command of sent.slice(1)) {
      expect(command['workspaceId']).toBe(WORKSPACE_ID)
      expect(command['conversationId']).toBe(CONTROL_CONVERSATION_ID)
      expect(command['expectedRevision']).toBeNull()
    }
    expect(sent[1]).toMatchObject({ issueCode: 'DEV-412', fetch: true })
    // A code whose prefix has no workspace is dropped, not sent and not failed over.
    expect(sent[2]!['issueCodes']).toEqual(['DEV-412'])
    expect(sent[3]).toMatchObject({ issueCode: 'DEV-412' })
    expect(sent[4]).toMatchObject({
      issueCode: 'DEV-412',
      path: 'src/a.js',
      // An uncommitted file is read from the checkout; `base` is the app's to resolve, not ours.
      side: 'worktree',
      repo: 'api',
      branch: 'feature/DEV-412',
    })
    expect(sent[4]!['base']).toBeUndefined()
    expect(sent[5]).toMatchObject({ sha: 'abc123', repo: 'api' })

    // Nothing in any command is a path on the target computer. A branch name and a
    // repository-relative file both contain a slash, so what is checked is that no string *starts*
    // with one — which is what an absolute path looks like and what design §5 forbids sending.
    expect(JSON.stringify(sent)).not.toMatch(/"\/[^"]*"/)

    // And the answers arrive in the shapes the viewer renders, with no `root` invented for them.
    expect(status.root).toBeUndefined()
    expect(status.repos[0]).toMatchObject({ name: 'api' })
    expect(stages).toEqual([{ code: 'DEV-412', stage: 'working', repos: [] }])
    expect(changes.root).toBeUndefined()
    expect(changes.repos[0]).toMatchObject({ name: 'api', path: 'api' })
    expect(diff).toBe('--- a/src/a.js\n+++ b/src/a.js\n')
    expect(files).toEqual([
      { path: 'src/a.js', status: 'M', additions: 1, deletions: 0, uncommitted: false },
    ])
  })

  // IST-115-4. An app older than `releaseBranches` refuses the whole command over an unknown field,
  // so the field goes out only when the user named deploy branches.
  it('sends release branches with a stage scan only when there are some', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = gitStub(device)

    await transport.scanIssueStages(['DEV-412'])
    await transport.scanIssueStages(['DEV-412'], [])
    await transport.scanIssueStages(['DEV-412'], ['main', 'release/*'])

    const scans = sent.filter((c) => c['type'] === 'workspace.git-stages')
    expect(scans).toHaveLength(3)
    expect('releaseBranches' in scans[0]!).toBe(false)
    expect('releaseBranches' in scans[1]!).toBe(false)
    expect(scans[2]!['releaseBranches']).toEqual(['main', 'release/*'])
  })

  // A commit picked under a branch is read from the repository, not from the checkout — the
  // object is in the shared store either way and the worktree may be on something else now.
  it('picks the diff side from the target the viewer chose', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = gitStub(device)
    const file = { path: 'src/a.js', status: 'M', additions: 1, deletions: 0, uncommitted: false }

    await transport.readIssueFileDiff('DEV-412', {
      repoPath: 'api',
      branch: 'feature/DEV-412',
      commit: 'abc123',
      worktree: 'api',
      file,
    })
    await transport.readIssueFileDiff('DEV-412', {
      repoPath: 'api',
      branch: 'feature/DEV-412',
      worktree: null,
      file,
    })

    const diffs = sent.filter((c) => c['type'] === 'workspace.git-file-diff')
    expect(diffs[0]).toMatchObject({ side: 'commit', commit: 'abc123' })
    expect(diffs[1]!['side']).toBe('committed')
    expect(diffs[1]!['commit']).toBeUndefined()
  })

  // RLY-3-4. The 작업 group: one of the project's own commands, a branch, and a proposal. What is
  // under test is the same property as the git group's — the browser addresses a `wks_` id and
  // never a directory — plus the one thing only this group has: a proposal is not a write.
  it('runs a task, creates a branch and proposes a change, all by workspace id', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = taskStub(device, (inner) => {
      switch (inner['type']) {
        case 'workspace.list':
          return ONE_WORKSPACE
        case 'workspace.run-task':
          return {
            exitCode: 0,
            stdout: 'all good\n',
            stderr: '',
            truncated: false,
            durationMs: 812,
            timedOut: false,
          }
        case 'workspace.create-branch':
          return { branch: 'feat/DEV-412-login', base: 'main', alreadyExisted: false }
        case 'workspace.propose-file-change':
          return {
            path: 'src/a.ts',
            diff: '--- a/src/a.ts\n+++ b/src/a.ts\n-old\n+new\n',
            applied: false,
            addedLines: 1,
            removedLines: 1,
            isNew: false,
          }
        default:
          return {}
      }
    })

    const task = await transport.runTask('npm run lint', WORKSPACE_ID)
    const branch = await transport.createBranch(WORKSPACE_ID, 'feat/DEV-412-login', 'main')
    const proposal = await transport.proposeFileChange(WORKSPACE_ID, 'src/a.ts', 'new\n')

    expect(sent.map((c) => c['type'])).toEqual([
      'workspace.run-task',
      'workspace.create-branch',
      'workspace.propose-file-change',
    ])
    for (const command of sent) {
      expect(command['workspaceId']).toBe(WORKSPACE_ID)
      expect(command['conversationId']).toBe(CONTROL_CONVERSATION_ID)
      expect(command['expectedRevision']).toBeNull()
    }
    expect(sent[0]).toMatchObject({ command: 'npm run lint' })
    expect(sent[1]).toMatchObject({ name: 'feat/DEV-412-login', base: 'main' })
    expect(sent[2]).toMatchObject({ path: 'src/a.ts', content: 'new\n' })
    // A `wks_` id resolves on its own, so the registry is not even consulted.
    expect(sent.some((c) => c['type'] === 'workspace.list')).toBe(false)

    expect(task).toMatchObject({
      command: 'npm run lint',
      cwd: WORKSPACE_ID,
      exitCode: 0,
      stdout: 'all good\n',
      durationMs: 812,
      truncated: false,
      timedOut: false,
    })
    expect(branch).toEqual({
      branch: 'feat/DEV-412-login',
      base: 'main',
      cwd: WORKSPACE_ID,
      alreadyExisted: false,
    })
    // `resolvedPath` is the absolute path of the target file, so there is none to report here —
    // the relative `path` is what a reviewer reads and the only one that crossed (design §5).
    expect(proposal).toEqual({
      path: 'src/a.ts',
      resolvedPath: '',
      exists: true,
      diff: '--- a/src/a.ts\n+++ b/src/a.ts\n-old\n+new\n',
      addedLines: 1,
      removedLines: 1,
      isNew: false,
    })
  })

  /**
   * The refusal the allow-list exists to produce reaches the caller as a code, not as an empty
   * result. `task_not_allowed` is what a screen turns into "그 명령은 실행할 수 없습니다".
   */
  it('surfaces task_not_allowed and branch_name_invalid as coded rejections', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    taskStub(device, (inner) =>
      inner['type'] === 'workspace.run-task'
        ? { reject: { code: 'task_not_allowed', message: '허용되지 않은 명령입니다' } }
        : { reject: { code: 'branch_name_invalid', message: '브랜치 이름을 쓸 수 없습니다' } },
    )

    const refusedTask = await transport
      .runTask('rm -rf /', WORKSPACE_ID)
      .catch((e: unknown) => e)
    expect(refusedTask).toBeInstanceOf(RelayCommandRejectedError)
    expect(refusedTask).toMatchObject({ code: 'REFUSED', rejectionCode: 'task_not_allowed' })

    const refusedBranch = await transport
      .createBranch(WORKSPACE_ID, '../x', null)
      .catch((e: unknown) => e)
    expect(refusedBranch).toMatchObject({ rejectionCode: 'branch_name_invalid' })
  })

  /** An absolute path is not a workspace id, and turning it into one would be sending a path. */
  it('refuses to turn a directory into a workspace id', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = taskStub(device, () => ONE_WORKSPACE)

    const error = await transport.runTask('npm run lint', '/Users/me/src/tracker').catch((e) => e)

    expect(error).toBeInstanceOf(AgentFeatureUnsupportedError)
    expect(error).toMatchObject({ feature: 'jobs', support: 'native' })
    expect(sent).toHaveLength(0)
  })

  // The job reads, which used to be answered out of the live event map alone — so a tab opened
  // after a job started saw nothing at all.
  it('reads jobs and logs over the contract and dispatches by workspace id', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const record = {
      id: 'job_wpyG8EIYwv3b30o3jXC0nA',
      issueCode: 'DEV-412',
      mode: 'execute',
      runnerId: 'rnr_1',
      model: 'claude-opus-5',
      status: 'running',
      createdAt: 1789000130400,
      server: device.deploymentId,
      workspaceId: WORKSPACE_ID,
    }
    const sent = taskStub(device, (inner) => {
      switch (inner['type']) {
        case 'workspace.list':
          return ONE_WORKSPACE
        case 'job.list':
          return { jobs: [record] }
        case 'job.get':
          return inner['jobId'] === record.id
            ? record
            : { reject: { code: 'job_not_found', message: '작업을 찾을 수 없습니다' } }
        case 'job.log':
          return { text: 'tail of the log\n', truncated: true }
        case 'job.dispatch':
          // The app mints the real id; the one the browser proposed is only the command handle.
          return { jobId: 'job_MintedByTheAppNotTheBrowser' }
        default:
          return {}
      }
    })

    expect(await transport.listJobs()).toEqual([record])
    expect(await transport.getJob(record.id)).toMatchObject({ id: record.id })
    // A job this target does not have is a "no", not a thrown failure: the caller asked whether
    // it exists.
    expect(await transport.getJob('job_00000000000000000000AA')).toBeNull()
    expect(await transport.readJobLog(record.id, 'stdout', 1024)).toBe('tail of the log\n')

    // No `cwd` anywhere, and the issue code's prefix is what named the workspace.
    const job = await transport.dispatchJob({
      issueCode: 'DEV-412',
      mode: 'execute',
      runnerId: 'rnr_1',
      model: 'claude-opus-5',
      prompt: '고쳐줘',
    })
    const dispatch = sent.find((c) => c['type'] === 'job.dispatch')!
    expect(dispatch['workspaceId']).toBe(WORKSPACE_ID)
    expect(dispatch['cwd']).toBeUndefined()
    // The accumulated transcript is not a field of the contract; continuity is `previousSessionId`.
    expect(dispatch['messages']).toBeUndefined()
    expect(job).toMatchObject({ issueCode: 'DEV-412', status: 'queued', workspaceId: WORKSPACE_ID })
    // D-10: the record is keyed by the id the app answered with, so later `job.*` events settle
    // it — a record under the proposed id would be a phantom row stuck at `queued` forever.
    expect(job.id).toBe('job_MintedByTheAppNotTheBrowser')
    expect(job.id).not.toBe(dispatch['jobId'])
    expect(sent.map((c) => c['type'])).toEqual([
      'job.list',
      'job.get',
      'job.get',
      'job.log',
      'workspace.list',
      'job.dispatch',
    ])
  })

  /** A workspace nobody has registered on the target computer is not a silent empty answer. */
  it('sends the user to the target computer when the project has no workspace', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    gitStub(device, [])

    const error = await transport.scanIssueChanges('DEV-412').catch((e: unknown) => e)
    expect(error).toBeInstanceOf(AgentFeatureUnsupportedError)
    expect(error).toMatchObject({
      feature: 'git',
      support: 'native',
      message: 'agent.target.needsTargetComputer',
    })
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

    await transport.stageDroppedFile('notes.md', toBase64(new Uint8Array([104, 105])))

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
   * A mapping is a workspace (D-1, D-6).
   *
   * `capabilities.projects` answered `direct` while all three methods threw `unsupported`, so the
   * browser drew the screen and broke on the first call. What they answer now is the registry —
   * `workspace.list` for the read, `workspace.set-defaults` for the write, `workspace.remove` for the
   * delete — and the row carries `workspaceId`/`hasRoot` **instead of** a path, because design §5 does
   * not send one.
   */
  it('reads project mappings out of the workspace registry, with no path in them', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = taskStub(device, (inner) => {
      switch (inner['type']) {
        case 'workspace.list':
          return {
            workspaces: [
              {
                workspaceId: WORKSPACE_ID,
                orgId: 'org_9f3c21',
                projectPrefix: 'DEV',
                defaultRunnerId: 'rnr_claude',
                defaultModel: 'sonnet',
                hasRoot: true,
                registeredAt: '2026-09-12T00:00:00.000Z',
              },
              {
                workspaceId: 'wks_00000000000000000000AA',
                orgId: null,
                projectPrefix: 'OPS',
                defaultRunnerId: null,
                defaultModel: null,
                hasRoot: false,
                registeredAt: '2026-09-12T00:00:00.000Z',
              },
            ],
          }
        case 'workspace.set-defaults':
          return {
            workspaceId: WORKSPACE_ID,
            orgId: 'org_9f3c21',
            projectPrefix: 'DEV',
            defaultRunnerId: 'rnr_gemini',
            defaultModel: 'flash',
            hasRoot: true,
            registeredAt: '2026-09-12T00:00:00.000Z',
          }
        default:
          return { removed: true }
      }
    })

    const mappings = await transport.listProjectMappings()
    expect(sent[0]?.['type']).toBe('workspace.list')
    expect(mappings).toEqual([
      {
        prefix: 'DEV',
        orgId: 'org_9f3c21',
        workspaceId: WORKSPACE_ID,
        hasRoot: true,
        defaultRunnerId: 'rnr_claude',
        defaultModel: 'sonnet',
      },
      {
        prefix: 'OPS',
        orgId: undefined,
        workspaceId: 'wks_00000000000000000000AA',
        hasRoot: false,
        defaultRunnerId: undefined,
        defaultModel: undefined,
      },
    ])
    // `sourcePath` is absent, not empty: "this target does not say where" is a different statement
    // from "no folder is registered", and `hasRoot` is the one that answers the second.
    expect(mappings[0]).not.toHaveProperty('sourcePath')

    // The write is `workspace.set-defaults`, addressed by the id the list handed back — the caller
    // passes a prefix and never a path.
    const saved = await transport.setProjectMapping({
      prefix: 'DEV',
      defaultRunnerId: 'rnr_gemini',
      defaultModel: 'flash',
    })
    const put = sent.find((c) => c['type'] === 'workspace.set-defaults')
    expect(put?.['workspaceId']).toBe(WORKSPACE_ID)
    expect(put).not.toHaveProperty('sourcePath')
    expect(saved.defaultRunnerId).toBe('rnr_gemini')
    expect(saved.workspaceId).toBe(WORKSPACE_ID)

    await transport.removeProjectMapping('DEV', 'org_9f3c21')
    expect(sent.find((c) => c['type'] === 'workspace.remove')?.['workspaceId']).toBe(WORKSPACE_ID)
  })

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
   * The desktop command took a `cwd` and checked nothing; this one takes a `wks_` id and the target
   * resolves it. The refusal for a workspace with no folder is a **typed** refusal rather than an
   * empty list — an empty list reads as "there is nothing to continue".
   */
  it('asks for the CLI history by workspace, and refuses rather than answering an empty list', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    const sent = taskStub(device, (inner) => {
      if (inner['type'] === 'workspace.list') {
        return { workspaces: [{ projectPrefix: 'DEV', workspaceId: WORKSPACE_ID, hasRoot: true }] }
      }
      if (inner['workspaceId'] !== WORKSPACE_ID) {
        return { reject: { code: 'native_confirm_required', message: '대상 컴퓨터에서 폴더 선택 필요' } }
      }
      return { sessions: [{ sessionId: 'sess-1', title: '재로그인 흐름', modifiedAt: 1789000000000 }] }
    })

    // A project prefix, an issue code or a `wks_` id — never a path.
    const found = await transport.listCliSessions('DEV-412', 10)
    expect(found).toEqual([{ sessionId: 'sess-1', title: '재로그인 흐름', modifiedAt: 1789000000000 }])
    const asked = sent.find((c) => c['type'] === 'workspace.cli-sessions')
    expect(asked?.['workspaceId']).toBe(WORKSPACE_ID)
    expect(asked?.['limit']).toBe(10)
    expect(asked).not.toHaveProperty('cwd')

    // A prefix the target has no workspace for cannot be resolved from here, and the refusal says
    // where to go rather than answering nothing.
    const refused = await transport.listCliSessions('OPS-1', 10).catch((e: unknown) => e)
    expect(refused).toBeInstanceOf(AgentFeatureUnsupportedError)
    expect(refused).toMatchObject({ support: 'native', message: 'agent.target.needsTargetComputer' })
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

  /** `trigger.list` answers `workerActive`, which is what separates an empty queue from no answer. */
  it('reports whether the target computer has a trigger worker at all', async () => {
    const device = await DeviceDouble.create()
    const transport = await transportOver(device)
    taskStub(device, () => ({
      running: [],
      skipped: [],
      workerActive: false,
    }))

    const state = await transport.listTriggerState()
    expect(state).toEqual({ running: [], skipped: [], workerActive: false })
  })
})

describe('sourceDiffStore over a relay target', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
  })

  // Skipped until P5 (design §6.1): needs agentTargetStore and sourceDiffStore, which move into this package then.
  it.skip('loads the tree and the first file through the transport, with no invoke anywhere', async () => {
    stubBrowser('https://issue.example-a.test')
    const device = await DeviceDouble.create({ deploymentId: 'https://issue.example-a.test' })
    savePairing(device.pairing)
    const sent = gitStub(device)

    const { useAgentTargetStore } = await import('@/stores/agentTargetStore')
    const target = useAgentTargetStore()
    target.clientFactory = (paired) => new RelayClient(paired, device.clientDeps())
    await target.refresh()
    await target.select(`relay-local:${device.deploymentId}`)
    expect(target.supports('git')).toBe('direct')

    const { useSourceDiffStore } = await import('@/stores/sourceDiffStore')
    const store = useSourceDiffStore()
    store.open('DEV-412')
    for (let tick = 0; tick < 200 && !store.diff; tick++) {
      await new Promise((resolve) => setTimeout(resolve, 1))
    }

    expect(store.scanError).toBe('')
    expect(store.changes?.repos[0]).toMatchObject({ name: 'api', path: 'api' })
    // It lands on the first file that has something in it, and reads that file's diff.
    expect(store.selected).toMatchObject({ repoPath: 'api', branch: 'feature/DEV-412' })
    expect(store.diff).toContain('+++ b/src/a.js')
    expect(sent.map((c) => c['type'])).toContain('workspace.git-changes')
    expect(sent.map((c) => c['type'])).toContain('workspace.git-file-diff')
  })

  // ── RLY-3-1: 러너·설정·템플릿 ────────────────────────────────────────────────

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

  // Skipped until P5 (design §6.1): needs the web app's locale dictionaries (@/i18n/locales/{ko,en}.json).
  it.skip.each([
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
    // `agentErrorMessage` looks the code up under this key; a missing one falls back to `generic`,
    // which is the one-sentence-for-everything this split exists to avoid.
    const { default: ko } = await import('@/i18n/locales/ko.json')
    const { default: en } = await import('@/i18n/locales/en.json')
    expect(ko.agent.relay.rejected).toHaveProperty(code)
    expect(en.agent.relay.rejected).toHaveProperty(code)
  })
})

// Skipped until P5 (design §6.1): every case needs agentTargetStore, which moves into this package then.
describe.skip('agentTargetStore', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
  })

  it('offers the pairing of this page and never another deployment', async () => {
    stubBrowser('https://issue.example-a.test')
    const mine = await DeviceDouble.create({ deploymentId: 'https://issue.example-a.test' })
    const theirs = await DeviceDouble.create({
      deploymentId: 'https://issue.example-b.test',
      deviceId: 'dev_OtherMachine22charsXX',
    })
    savePairing(mine.pairing)
    savePairing(theirs.pairing)

    const { useAgentTargetStore } = await import('@/stores/agentTargetStore')
    const store = useAgentTargetStore()
    store.clientFactory = (paired) => new RelayClient(paired, mine.clientDeps())
    await store.refresh()

    const relay = store.targets.filter((target) => target.kind === 'relay-local')
    expect(relay).toHaveLength(1)
    // D8: the other server's registration is a session this page could never hold.
    expect(relay[0]!.deploymentId).toBe('https://issue.example-a.test')
    expect(relay[0]!.deviceId).toBe(mine.deviceId)
    expect(store.targets.map((t) => t.id)).not.toContain('relay-local:https://issue.example-b.test')
  })

  it('answers supports() from the target capabilities and shows the status', async () => {
    stubBrowser('https://issue.example-a.test')
    const device = await DeviceDouble.create({ deploymentId: 'https://issue.example-a.test' })
    savePairing(device.pairing)

    const { useAgentTargetStore } = await import('@/stores/agentTargetStore')
    const store = useAgentTargetStore()
    store.clientFactory = (paired) => new RelayClient(paired, device.clientDeps())
    await store.refresh()
    await store.select(`relay-local:${device.deploymentId}`)

    expect(store.selected?.kind).toBe('relay-local')
    expect(store.supports('session')).toBe('direct')
    expect(store.supports('folderPick')).toBe('native')
    expect(store.supports('git')).toBe('direct')
    // RLY-3-11 — `direct`, and the double reads the app's own table now, so this assertion cannot
    // pass while the app disagrees (D-2).
    expect(store.supports('projects')).toBe('direct')
    expect(store.status).toBe('direct')
  })

  it('reports 연결 안 됨 when the app does not answer, and does not switch targets', async () => {
    stubBrowser('https://issue.example-a.test')
    const device = await DeviceDouble.create({ deploymentId: 'https://issue.example-a.test' })
    savePairing(device.pairing)

    const { useAgentTargetStore } = await import('@/stores/agentTargetStore')
    const store = useAgentTargetStore()
    store.clientFactory = (paired) => new RelayClient(paired, device.clientDeps())
    await store.refresh()
    await store.select(`relay-local:${device.deploymentId}`)
    // The app shuts down.
    device.refuseSession = true
    await store.refresh()

    expect(store.selected?.kind).toBe('relay-local')
    expect(store.status).toBe('needsReauth')
    expect(store.supports('session')).toBe('unsupported')
  })
})
