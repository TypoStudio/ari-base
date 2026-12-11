// The app window's road to this computer's agent: the probe, the attach, a T3 window's enrolment,
// and the IPC relay carrying the same sealed frames a browser sends to the port.

import { describe, expect, it } from 'vitest'

import {
  AppWindowError,
  appWindowFetch,
  connectAppWindow,
  enrollAppWindow,
  probeAppWindow,
  retryAppWindow,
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
      agent_window_status: () => ({ state: 'unavailable', reason: 'not_trusted' }),
    })
    expect(await probeAppWindow(invoke)).toEqual({ state: 'unavailable', reason: 'not_trusted' })
  })
})

describe('connectAppWindow', () => {
  it('attaches with this document’s public key', async () => {
    const identity = await createEphemeralIdentity()
    const { invoke, calls } = shell({
      agent_window_status: () => ({ state: 'ready' }),
      agent_window_attach: () => PAIRED,
    })

    const paired = await connectAppWindow({ invoke, identity: async () => identity })

    expect(paired).toEqual(PAIRED)
    expect(calls.map((c) => c.cmd)).toEqual(['agent_window_status', 'agent_window_attach'])
    // Public values only: the key id and the public JWK of this document's key.
    expect(calls[1]!.args).toEqual({
      browserKeyId: identity.browserKeyId,
      browserPublicKey: identity.publicSignJwk,
    })
  })

  it.each(['insecure_origin', 'not_trusted'])('throws the reason the app gave (%s), and attaches nothing', async (reason) => {
    const { invoke, calls } = shell({
      agent_window_status: () => ({ state: 'unavailable', reason }),
    })
    const failure = await connectAppWindow({ invoke, identity: createEphemeralIdentity }).catch((e: unknown) => e)
    expect(failure).toBeInstanceOf(AppWindowError)
    expect((failure as AppWindowError).reason).toBe(reason)
    expect(calls.map((c) => c.cmd)).toEqual(['agent_window_status'])
  })

  it('stops at a T3 window whose account is not connected yet, and attaches nothing', async () => {
    const { invoke, calls } = shell({ agent_window_status: () => ({ state: 'needs_enrollment', level: 'server' }) })
    const failure = await connectAppWindow({ invoke, identity: createEphemeralIdentity }).catch((e: unknown) => e)
    expect((failure as AppWindowError).reason).toBe('needs_enrollment')
    expect(calls.map((c) => c.cmd)).toEqual(['agent_window_status'])
  })

  it('reads a state it does not know as unknown, and attaches nothing', async () => {
    const { invoke, calls } = shell({ agent_window_status: () => ({ state: 'pending' }) })
    const failure = await connectAppWindow({ invoke, identity: createEphemeralIdentity }).catch((e: unknown) => e)
    expect((failure as AppWindowError).reason).toBe('unknown')
    expect(calls.map((c) => c.cmd)).toEqual(['agent_window_status'])
  })

  it('reads a refused attach as its reason', async () => {
    const { invoke } = shell({
      agent_window_status: () => ({ state: 'ready' }),
      agent_window_attach: () => {
        throw 'document_changed'
      },
    })
    const failure = await connectAppWindow({ invoke, identity: createEphemeralIdentity }).catch((e: unknown) => e)
    expect((failure as AppWindowError).reason).toBe('document_changed')
  })
})

describe('enrollAppWindow and retryAppWindow', () => {
  it('hands the request to the app as one object and answers what it answers', async () => {
    const { invoke, calls } = shell({ agent_window_enroll: () => ({ registered: 'reg_1' }) })
    expect(await enrollAppWindow(invoke, { registration: 'r_1', key: 'k' })).toEqual({ registered: 'reg_1' })
    expect(calls).toEqual([{ cmd: 'agent_window_enroll', args: { request: { registration: 'r_1', key: 'k' } } }])
  })

  it('reads a refusal as the app’s reason, and the feature’s own code as unknown', async () => {
    for (const [thrown, reason] of [['bad_request', 'bad_request'], ['declined_by_the_server', 'unknown']] as const) {
      const { invoke } = shell({
        agent_window_enroll: () => {
          throw thrown
        },
      })
      const failure = await enrollAppWindow(invoke, {}).catch((e: unknown) => e)
      expect((failure as AppWindowError).reason).toBe(reason)
    }
  })

  it('answers whether a retry changed anything, and false without the command', async () => {
    expect(await retryAppWindow(shell({ agent_window_retry: () => true }).invoke)).toBe(true)
    expect(await retryAppWindow(shell({ agent_window_retry: () => false }).invoke)).toBe(false)
    expect(await retryAppWindow(shell({}).invoke)).toBe(false)
  })
})

describe('appWindowFetch', () => {
  it('hands over the path, method, headers and body, and builds the answer back', async () => {
    const { invoke, calls } = shell({
      agent_loopback_frame: () => ({ status: 200, contentType: 'application/json', body: '{"ok":true}' }),
    })
    const response = await appWindowFetch(invoke)('http://127.0.0.1:27411/v1/conversations/c/events?after=3', {
      method: 'GET',
      headers: { 'X-Agent-Session': 'ses_1' },
    })
    expect(response.status).toBe(200)
    expect(await response.json()).toEqual({ ok: true })
    expect(calls[0]!.args).toEqual({
      path: '/v1/conversations/c/events?after=3',
      method: 'GET',
      headers: [['x-agent-session', 'ses_1']],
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
      'x-agent-session': 'X-Agent-Session',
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
