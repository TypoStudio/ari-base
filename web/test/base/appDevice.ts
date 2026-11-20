// The app played by `DeviceDouble` (@ari/agent-client/testing) for the real adapter (P5):
// createAppAgent → @ari/agent-client's stores → the v2 transport → this window's IPC
// (`agent_window_status` / `agent_window_attach` / `agent_loopback_frame`) → the double, with sealed
// frames, a real handshake with the key this document made, the conversation list, snapshots, event
// pages and control commands. `useAppDevice()` sets it up for one test file; its window logins are
// tokens for the standalone server (`signToken`).
import { afterAll, afterEach, beforeAll, vi } from 'vitest'
import { DeviceDouble } from '@ari/agent-client/testing'
import type { AgentSide } from '../../src/base/agent/agent'
import { createAppAgent as create } from '../../src/base/agent/app'
import { signToken } from './helpers'

export const LIVE = 'conv_LiveConversation00000A'
export const RUNNER = { runnerId: 'rnr_claude', kind: 'cli', type: 'claude', name: 'Claude Code', models: ['opus'], protocol: 'stream-json', hasApiKey: false, envCount: 0 }
export const SLOW = { timeout: 10_000 }

export function useAppDevice() {
  let device!: DeviceDouble
    const h = { askAnswer: '' }
  /** Per conversation, the events the app has recorded, in order (seq = index). */
  const logs = new Map<string, Record<string, unknown>[]>()
  /** Which conversations' snapshots the page has read, in order. */
  const snapshotReads: string[] = []

  /** Records one event on a conversation, as the app would, for the next events page. */
  function record(conversationId: string, event: Record<string, unknown>) {
    const log = logs.get(conversationId) ?? []
    log.push({ conversationId, generation: 0, seq: log.length, emittedAtMs: Date.now(), ...event })
    logs.set(conversationId, log)
  }

  function snapshotOf(conversationId: string) {
    const start = device.received.find((r) => r.inner.type === 'conversation.start' && r.inner.conversationId === conversationId)?.inner as Record<string, unknown> | undefined
    const context = start?.['context'] as { title?: string } | undefined
    const live = conversationId === LIVE
    return {
      type: 'conversation.snapshot',
      conversationId,
      generation: 0,
      seq: (logs.get(conversationId)?.length ?? 0) - 1,
      emittedAtMs: Date.now(),
      revision: 1,
      state: live ? 'running' : 'idle',
      runnerId: 'rnr_claude',
      model: 'opus',
      mode: '',
      title: live ? '진행 중인 대화' : (context?.title ?? ''),
      ...(context ? { context } : {}),
      turns: live
        ? [
            { turnId: 'turn_q', role: 'user', startedAtMs: 1, endedAtMs: 1, text: '할 일을 정리해 줘' },
            { turnId: 'turn_a', role: 'assistant', startedAtMs: 2, endedAtMs: null, text: '정리를 시작합니다.' },
          ]
        : [],
      pendingPermissionIds: [],
      truncatedBeforeSeq: null,
    }
  }

  beforeAll(async () => {
    // The double keeps real time: the real client refuses envelopes from a clock two months behind.
    device = await DeviceDouble.create({ nowMs: Date.now(), deploymentId: 'http://127.0.0.1' })
    device.conversations = [
      { conversationId: LIVE, revision: 1, generation: 0, updatedAt: Date.now(), lastSeq: -1, runnerId: 'rnr_claude', model: 'opus', mode: '', title: '진행 중인 대화', state: 'running' },
    ]
    // Control commands: what the app answers for the runner list, the settings and one-off asks.
    device.stub('POST /v1/conversations/-/commands', async (request) => {
      const inner = (await device.openCommand(request.body as never)) as unknown as Record<string, unknown>
      device.received.push({ path: request.path, frame: request.body as never, inner: inner as never })
      const result =
        inner['type'] === 'runners.list' ? { runners: [RUNNER] } : inner['type'] === 'runners.ask' ? { text: h.askAnswer } : inner['type'] === 'runners.probe' ? { candidates: [] } : {}
      return {
        body: await device.sealEvent('-', {
          type: 'command.completed',
          conversationId: '-',
          generation: 0,
          seq: 0,
          emittedAtMs: Date.now(),
          commandId: inner['commandId'],
          clientRequestId: inner['clientRequestId'],
          outcome: 'ok',
          revision: 0,
          result,
        }),
      }
    })
    // A conversation's snapshot and its events pages.
    device.stub('GET /v1/conversations/conv_', async (request) => {
      const id = decodeURIComponent(request.path.split('/')[3]!)
      if (!request.path.endsWith('/events')) snapshotReads.push(id)
      if (!request.path.endsWith('/events')) return { body: await device.sealSnapshot(id, snapshotOf(id), (logs.get(id)?.length ?? 0) - 1) }
      const after = Number(request.query.get('after') ?? -1)
      const events = (logs.get(id) ?? []).filter((e) => (e['seq'] as number) > after)
      const cursor = events.length ? (events.at(-1)!['seq'] as number) : after
      return { body: await device.sealEventPage(id, events, cursor, 0) }
    })
    const app = device.appInvoke()
    vi.stubGlobal('__TAURI__', {
      core: {
        invoke: async (cmd: string, args?: Record<string, unknown>) => {
          if (cmd === 'resolve_window_login' || cmd === 'standalone_renew_login') return signToken()
          return app.invoke(cmd, args)
        },
      },
    })
  })
  afterAll(() => vi.unstubAllGlobals())

  // One live agent at a time, as in a page: an earlier test's poll loops would take events meant for this one.
  const agents: AgentSide[] = []
  const createAppAgent: typeof create = (opts) => {
    const agent = create(opts)
    agents.push(agent)
    return agent
  }
  afterEach(() => {
    for (const agent of agents.splice(0)) agent.dispose()
  })

  return {
    /** The double, once the file's beforeAll has made it. */
    get device() {
      return device
    },
    /** What the double answers a `runners.ask` with. */
    set askAnswer(text: string) {
      h.askAnswer = text
    },
    record,
    snapshotReads,
    createAppAgent,
  }
}
