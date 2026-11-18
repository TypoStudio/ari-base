// IST-86-4. The app window's road to this computer's agent: the probe, the registration order, and
// the IPC relay carrying the same sealed frames a browser sends to the port.

import { describe, expect, it, vi } from 'vitest'

import {
  AppWindowError,
  appWindowFetch,
  connectAppWindow,
  probeAppWindow,
  type Invoke,
} from './appWindow'
import { RelayClient } from './client'
import { createEphemeralIdentity } from './crypto/identityStore'
import { DeviceDouble } from './deviceDouble'
import type { PairedDevice } from './pairing'

const PAIRED: PairedDevice = {
  deploymentId: 'https://issue.example.com',
  deviceId: 'dev_1',
  loopbackPort: 27411,
  devicePublicJwk: { kty: 'EC', crv: 'P-256', x: 'x', y: 'y' },
  browserKeyId: 'brw_1',
  pairingId: 'win_1',
}

/** An invoke double answering by command name, recording every call in order. */
function shell(answers: Record<string, (args?: Record<string, unknown>) => unknown>) {
  const calls: Array<{ cmd: string; args?: Record<string, unknown> }> = []
  const invoke = (async (cmd: string, args?: Record<string, unknown>) => {
    calls.push({ cmd, args })
    const answer = answers[cmd]
    if (!answer) throw new Error(`Command ${cmd} not found`)
    return answer(args)
  }) as Invoke
  return { invoke, calls }
}

describe('probeAppWindow', () => {
  it('is null in the old desktop shell, which has no such command', async () => {
    expect(await probeAppWindow(shell({}).invoke)).toBeNull()
  })

  it('reports whatever the new app answers, a refusal included', async () => {
    const { invoke } = shell({
      agent_window_status: () => ({ state: 'unavailable', reason: 'relay_disabled' }),
    })
    expect(await probeAppWindow(invoke)).toEqual({ state: 'unavailable', reason: 'relay_disabled' })
  })
})

describe('connectAppWindow', () => {
  it('attaches straight away when this computer is already registered for the account', async () => {
    const identity = await createEphemeralIdentity()
    const enroll = vi.fn()
    const finalize = vi.fn()
    const { invoke, calls } = shell({
      agent_window_status: () => ({ state: 'ready' }),
      agent_window_attach: () => PAIRED,
    })

    const paired = await connectAppWindow({ invoke, enroll, finalize, identity: async () => identity })

    expect(paired).toEqual(PAIRED)
    expect(enroll).not.toHaveBeenCalled()
    expect(finalize).not.toHaveBeenCalled()
    expect(calls.map((c) => c.cmd)).toEqual(['agent_window_status', 'agent_window_attach'])
    // Public values only: the key id and the public JWK of this document's key.
    expect(calls[1]!.args).toEqual({
      browserKeyId: identity.browserKeyId,
      browserPublicKey: identity.publicSignJwk,
    })
  })

  it('registers in RLY-4-11 order: the page enrolls, the app proposes, the page finalises', async () => {
    const identity = await createEphemeralIdentity()
    const order: string[] = []
    const enroll = vi.fn(async (body: unknown) => {
      order.push('enroll')
      expect(body).toMatchObject({
        browserKeyId: identity.browserKeyId,
        browserPublicKey: identity.publicSignJwk,
      })
      return { pairingId: 'pair_1', expiresAt: '2099-01-01T00:00:00Z', deploymentOrigin: PAIRED.deploymentId }
    })
    const finalize = vi.fn(async (pairingId: string, deviceKeyId: string) => {
      order.push(`finalize ${pairingId} ${deviceKeyId}`)
      return {} as never
    })
    const { invoke, calls } = shell({
      agent_window_status: () => ({ state: 'needs_enrollment' }),
      agent_window_enroll: (args) => {
        order.push('propose')
        expect(args).toEqual({
          pairingId: 'pair_1',
          browserKeyId: identity.browserKeyId,
          browserPublicKey: identity.publicSignJwk,
        })
        return { deviceKeyId: 'dk_1' }
      },
      agent_window_attach: () => {
        order.push('attach')
        return PAIRED
      },
    })

    await connectAppWindow({ invoke, enroll, finalize, identity: async () => identity })

    expect(order).toEqual(['enroll', 'propose', 'finalize pair_1 dk_1', 'attach'])
    expect(calls.map((c) => c.cmd)).not.toContain('agent_loopback_frame')
  })

  it('throws the reason the app gave, and registers nothing', async () => {
    const enroll = vi.fn()
    const { invoke } = shell({
      agent_window_status: () => ({ state: 'unavailable', reason: 'insecure_origin' }),
    })
    const failure = await connectAppWindow({
      invoke,
      enroll,
      finalize: vi.fn(),
      identity: createEphemeralIdentity,
    }).catch((e: unknown) => e)
    expect(failure).toBeInstanceOf(AppWindowError)
    expect((failure as AppWindowError).reason).toBe('insecure_origin')
    expect(enroll).not.toHaveBeenCalled()
  })

  it('reads a refused attach as its reason', async () => {
    const { invoke } = shell({
      agent_window_status: () => ({ state: 'ready' }),
      agent_window_attach: () => {
        throw 'document_changed'
      },
    })
    const failure = await connectAppWindow({
      invoke,
      enroll: vi.fn(),
      finalize: vi.fn(),
      identity: createEphemeralIdentity,
    }).catch((e: unknown) => e)
    expect((failure as AppWindowError).reason).toBe('document_changed')
  })
})

describe('appWindowFetch', () => {
  it('hands over the path, method, headers and body, and builds the answer back', async () => {
    const { invoke, calls } = shell({
      agent_loopback_frame: () => ({ status: 200, contentType: 'application/json', body: '{"ok":true}' }),
    })
    const response = await appWindowFetch(invoke)('http://127.0.0.1:27411/v1/conversations/c/events?after=3', {
      method: 'GET',
      headers: { 'X-Relay-Session': 'ses_1' },
    })
    expect(response.status).toBe(200)
    expect(await response.json()).toEqual({ ok: true })
    expect(calls[0]!.args).toEqual({
      path: '/v1/conversations/c/events?after=3',
      method: 'GET',
      headers: [['x-relay-session', 'ses_1']],
      body: null,
    })
  })

  it('turns a refused invoke into a network failure, which the client reads as DISCONNECTED', async () => {
    const { invoke } = shell({
      agent_loopback_frame: () => {
        throw 'not_attached'
      },
    })
    await expect(appWindowFetch(invoke)('http://127.0.0.1:1/v1/capabilities')).rejects.toBeInstanceOf(
      TypeError,
    )
  })

  it('carries a whole relay session: handshake and a sealed read, unchanged on the wire', async () => {
    const device = await DeviceDouble.create()
    // The app side of the relay: what the shell hands the loopback handler, with the header names
    // in the spelling the handler matches case-insensitively.
    const canonical: Record<string, string> = {
      'x-relay-session': 'X-Relay-Session',
      'content-type': 'Content-Type',
    }
    const { invoke, calls } = shell({
      agent_loopback_frame: async (args) => {
        const a = args as { path: string; method: string; headers: Array<[string, string]>; body: string | null }
        const headers: Record<string, string> = {}
        for (const [name, value] of a.headers) headers[canonical[name] ?? name] = value
        const response = await device.fetch(`http://127.0.0.1:${device.pairing.loopbackPort}${a.path}`, {
          method: a.method,
          headers,
          body: a.body ?? undefined,
        })
        return {
          status: response.status,
          contentType: response.headers.get('content-type'),
          body: await response.text(),
        }
      },
    })
    const client = new RelayClient(device.pairing, {
      ...device.clientDeps(),
      fetch: appWindowFetch(invoke),
      webSocket: null,
    })

    const capabilities = await client.capabilities()

    expect(capabilities.features).toBeTruthy()
    const paths = calls.map((c) => (c.args as { path: string }).path)
    expect(paths).toEqual(['/v1/connections/challenge', '/v1/connections/open', '/v1/capabilities'])
  })
})
