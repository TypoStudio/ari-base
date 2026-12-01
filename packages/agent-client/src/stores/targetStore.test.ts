// The target store in a window of the app (design §5.1 T1/T2). Ported from the source app's
// `relay-app-window.test.ts` (IST-86-4, IST-86-8) and `relay-metrics.test.ts` (RLY-5-6), plus the two
// `agentTargetStore` cases P3 left skipped in `LocalRelayTransport.test.ts` until this store existed.
//
// Dropped with their features: the pairing ones (another deployment's pairing, a browser pairing in
// the shared storage, the old desktop shell's target), the enrollment question (H1 — the app stopped
// asking in P2), the remote target and the server model.
//
// Most cases build the client on `DeviceDouble.clientDeps()` as the originals did; the first one
// goes the whole IPC road — `agent_window_attach` with a key this document made, every frame
// through `agent_loopback_frame` — because that is the road the app actually uses.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { AppWindowError } from '../relay/appWindow'
import { RelayClient } from '../relay/client'
import { DeviceDouble } from '../relay/deviceDouble'
import { CONTROL_CONVERSATION_ID } from '../relay/protocol'
import type { PairedDevice } from '../relay/pairing'
import { clearPathScopes } from '../relay/transportShared'
import { TargetStore, type TargetStoreDeps } from './targetStore'

const stores: TargetStore[] = []

function store(deps: TargetStoreDeps): TargetStore {
  const s = new TargetStore({ watchFocus: false, ...deps })
  stores.push(s)
  return s
}

const doubleClient = (device: DeviceDouble) => (paired: PairedDevice) => new RelayClient(paired, device.clientDeps())
const noIpc = (async () => {
  throw new Error('no shell in this test')
}) as TargetStoreDeps['invoke'] & object

beforeEach(() => clearPathScopes())
afterEach(() => {
  for (const s of stores.splice(0)) s.dispose()
  vi.useRealTimers()
})

describe('the target store in an app window', () => {
  it('attaches over IPC with a key this document made, and reads the app’s feature table', async () => {
    // The default client keeps real time, so the double must too, or its envelopes read as expired.
    const device = await DeviceDouble.create({ nowMs: Date.now() })
    const { invoke, calls } = device.appInvoke()
    const s = store({ invoke })
    expect(s.getSnapshot().status).toBe('connecting')

    await s.refresh()

    expect(s.isAppWindow).toBe(true)
    expect(calls[0]).toBe('agent_window_status')
    expect(calls.indexOf('agent_window_attach')).toBeGreaterThan(0)
    expect(calls).toContain('agent_loopback_frame')
    // The key the app approved is the one this document made — not one stored anywhere.
    expect(s.getSnapshot().pairing?.browserKeyId).toMatch(/^brw_/)
    expect(s.getSnapshot().pairing?.browserKeyId).not.toBe('brw_19CAqY3_VUp3r-nz-R9mxA')
    expect(s.getSnapshot().status).toBe('direct')
    expect(s.getSnapshot().capabilities).not.toBeNull()
  })

  // Revived from the skipped `agentTargetStore` block: "answers supports() from the target
  // capabilities and shows the status". The table is the app's fixture, so this cannot pass while
  // the app disagrees (D-2).
  it('answers supports() from the app’s capabilities and shows the status', async () => {
    const device = await DeviceDouble.create()
    const s = store({ invoke: noIpc, prober: async () => ({ state: 'ready' }), connector: async () => device.pairing, clientFactory: doubleClient(device) })

    await s.refresh()

    expect(s.supports('session')).toBe('direct')
    expect(s.supports('folderPick')).toBe('native')
    expect(s.supports('workspaces')).toBe('direct')
    expect(s.getSnapshot().status).toBe('direct')
  })

  it('shows the reason and no transport when the app refuses', async () => {
    const s = store({
      invoke: noIpc,
      prober: async () => ({ state: 'unavailable', reason: 'not_trusted' }),
      connector: async () => {
        throw new AppWindowError('unavailable')
      },
    })

    await s.refresh()

    expect(s.isAppWindow).toBe(true)
    expect(s.getSnapshot().appWindowReason).toBe('unavailable')
    expect(s.transport()).toBeNull()
    expect(s.getSnapshot().status).toBe('disconnected')
    expect(s.supports('session')).toBe('unsupported')
  })

  // Revived from the skipped block: "reports 연결 안 됨 when the app does not answer". The original
  // switched no targets; here there is none to switch to, and the window attaches again instead.
  it('reports needs-reauth when the app stops honouring the session, and turns every feature off', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'Date'] })
    const device = await DeviceDouble.create()
    const connector = vi.fn(async () => device.pairing)
    const s = store({ invoke: noIpc, prober: async () => ({ state: 'ready' }), connector, clientFactory: doubleClient(device) })
    await s.refresh()
    expect(s.getSnapshot().status).toBe('direct')

    // The app restarts and drops every session.
    device.refuseSession = true
    await s.refresh()
    // It attaches again once — the approval is what to renew — and the app refuses that one too.
    await vi.waitFor(() => expect(s.getSnapshot().status).toBe('needsReauth'))
    expect(connector).toHaveBeenCalledTimes(2)
    expect(s.offline).toBe(true)
    expect(s.supports('session')).toBe('unsupported')
  })

  it('keeps a reattach that finished over the late failure of the attach it replaced (IST-86-8)', async () => {
    const device = await DeviceDouble.create()
    // The first transport's requests hang, then fail the way a session the app revoked does.
    let release!: () => void
    const gate = new Promise<void>((resolve) => (release = resolve))
    let built = 0
    const s = store({
      invoke: noIpc,
      prober: async () => ({ state: 'ready' }),
      connector: async () => ({ ...device.pairing }),
      clientFactory: (paired) => {
        const deps = device.clientDeps()
        if (++built > 1) return new RelayClient(paired, deps)
        return new RelayClient(paired, {
          ...deps,
          fetch: async () => {
            await gate
            throw new TypeError('loopback relay failed')
          },
        })
      },
    })

    const first = s.refresh()
    await vi.waitFor(() => expect(built).toBe(1))
    // A focus while the first check is still out changes nothing (it is not offline yet) …
    await s.recoverIfOffline()
    expect(built).toBe(1)
    // … but a reattach for another reason (the reconnect button, the transport's trouble) does.
    await s.reattach()
    expect(s.getSnapshot().reachable).toBe(true)

    release()
    await first

    expect(s.getSnapshot().reachable).toBe(true)
    expect(s.getSnapshot().status).toBe('direct')
    expect(s.getSnapshot().capabilities).not.toBeNull()
  })

  it('tries a failed attach again by itself, at most every 10 s, until it works (IST-86-8)', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'Date'] })
    const device = await DeviceDouble.create()
    let up = false
    const connector = vi.fn(async (): Promise<PairedDevice> => {
      if (!up) throw new AppWindowError('unavailable')
      return device.pairing
    })
    const s = store({ invoke: noIpc, prober: async () => ({ state: 'ready' }), connector, clientFactory: doubleClient(device) })

    await s.refresh()
    // The first failure retries at once; the second waits for the limit.
    await vi.waitFor(() => expect(connector).toHaveBeenCalledTimes(2))
    // A focus inside the limit is put off, not added.
    await s.recoverIfOffline()
    expect(connector).toHaveBeenCalledTimes(2)

    await vi.advanceTimersByTimeAsync(10_000)
    expect(connector).toHaveBeenCalledTimes(3)

    // The app is up by the next try, and nothing had to gain focus for it.
    up = true
    await vi.advanceTimersByTimeAsync(10_000)
    await vi.waitFor(() => expect(s.getSnapshot().status).toBe('direct'))
    expect(connector).toHaveBeenCalledTimes(4)
  })

  it('does not retry the app’s own refusal', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'Date'] })
    const connector = vi.fn(async (): Promise<PairedDevice> => {
      throw new AppWindowError('not_trusted')
    })
    const s = store({ invoke: noIpc, prober: async () => ({ state: 'unavailable', reason: 'not_trusted' }), connector })

    await s.refresh()
    await vi.advanceTimersByTimeAsync(30_000)

    expect(connector).toHaveBeenCalledTimes(1)
    expect(s.getSnapshot().appWindowReason).toBe('not_trusted')
  })

  it('says a T3 window needs its account connected first', async () => {
    const connector = vi.fn(async (): Promise<PairedDevice> => {
      throw new AppWindowError('needs_enrollment')
    })
    const s = store({ invoke: noIpc, prober: async () => ({ state: 'needs_enrollment', level: 'server' }), connector })

    await s.refresh()

    expect(s.getSnapshot().appWindow).toBe('yes')
    expect(s.getSnapshot().appWindowReason).toBe('needs_enrollment')
  })

  it('stops trying once disposed', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'Date'] })
    const connector = vi.fn(async (): Promise<PairedDevice> => {
      throw new AppWindowError('unavailable')
    })
    const s = store({ invoke: noIpc, prober: async () => ({ state: 'ready' }), connector })
    await s.refresh()
    await vi.waitFor(() => expect(connector).toHaveBeenCalledTimes(2))

    s.dispose()
    await vi.advanceTimersByTimeAsync(30_000)

    expect(connector).toHaveBeenCalledTimes(2)
  })

  it('attaches again when the transport reports the app gone, and only for the current transport', async () => {
    const device = await DeviceDouble.create()
    const connector = vi.fn(async () => device.pairing)
    const s = store({ invoke: noIpc, prober: async () => ({ state: 'ready' }), connector, clientFactory: doubleClient(device) })
    await s.refresh()
    const old = s.transport()!

    old.onConnectionTrouble?.(Object.assign(new Error('gone'), { code: 'DISCONNECTED' }) as never)
    await vi.waitFor(() => expect(connector).toHaveBeenCalledTimes(2))
    await vi.waitFor(() => expect(s.getSnapshot().status).toBe('direct'))
    expect(s.transport()).not.toBe(old)

    // The replaced one failing on its way out is not the new connection's trouble.
    old.onConnectionTrouble?.(Object.assign(new Error('gone'), { code: 'DISCONNECTED' }) as never)
    expect(s.getSnapshot().reachable).toBe(true)
  })
})

describe('the target store outside an app window', () => {
  it('never asks a browser', async () => {
    const prober = vi.fn(async () => ({ state: 'ready' as const }))
    const s = store({ invoke: null, prober })

    await s.refresh()

    expect(s.getSnapshot().appWindow).toBe('no')
    expect(prober).not.toHaveBeenCalled()
    expect(s.transport()).toBeNull()
    expect(s.getSnapshot().status).toBe('disconnected')
  })

  it('treats a shell without the command as no app window', async () => {
    // Was: the old desktop shell kept its own target. That shell is gone; an IPC that does not know
    // `agent_window_status` is simply not this app.
    const s = store({ invoke: noIpc, prober: async () => null })

    await s.refresh()

    expect(s.getSnapshot().appWindow).toBe('no')
    expect(s.supports('session')).toBe('unsupported')
  })
})

// ── relay-metrics (RLY-5-6) — the loopback half ─────────────────────────────────────────────

function metricsStub(device: DeviceDouble, snapshot: Record<string, unknown>): Record<string, unknown>[] {
  const sent: Record<string, unknown>[] = []
  device.stub('POST /v1/conversations/-/commands', async (request) => {
    const inner = (await device.openCommand(request.body as never)) as unknown as Record<string, unknown>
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
        result: inner['type'] === 'metrics.get' ? snapshot : {},
      }),
    }
  })
  return sent
}

const APP_SNAPSHOT = {
  commandToFirstEventP50Ms: 90,
  commandToFirstEventP95Ms: 210,
  commandToFirstEventSamples: 12,
  pollRequestsTotal: 40,
  pollRequestsPerMinute: 6,
  outboxPendingItems: 3,
  acksPending: 1,
}

describe('TargetStore.refreshMetrics', () => {
  it('asks the app itself over the loopback', async () => {
    const device = await DeviceDouble.create()
    const sent = metricsStub(device, APP_SNAPSHOT)
    const s = store({ invoke: noIpc, prober: async () => ({ state: 'ready' }), connector: async () => device.pairing, clientFactory: doubleClient(device) })
    await s.refresh()

    await s.refreshMetrics()

    expect(sent.map((c) => c['type'])).toContain('metrics.get')
    // A control command (§2.3), so it must not be bound to a conversation.
    expect(sent.find((c) => c['type'] === 'metrics.get')!['conversationId']).toBe(CONTROL_CONVERSATION_ID)
    // Outbox rows plus results waiting for an ack: both are work that has not reached the other end.
    expect(s.getSnapshot().metrics).toEqual({ firstEventP95Ms: 210, pollsPerMinute: 6, pending: 4 })
  })

  it('answers null rather than throwing when the app does not reply', async () => {
    const device = await DeviceDouble.create()
    metricsStub(device, APP_SNAPSHOT)
    const s = store({ invoke: noIpc, prober: async () => ({ state: 'ready' }), connector: async () => device.pairing, clientFactory: doubleClient(device) })
    await s.refresh()
    device.stub('POST /v1/conversations/-/commands', async () => {
      throw new Error('the app is not running')
    })

    await expect(s.refreshMetrics()).resolves.toBeUndefined()
    expect(s.getSnapshot().metrics).toBeNull()
  })

  it('never measures without an app', async () => {
    const s = store({ invoke: null })
    await s.refreshMetrics()
    expect(s.getSnapshot().metrics).toBeNull()
  })
})
