// IST-86-8. Commands sent at once reach the app in the order of their `seq`.
//
// The app refuses an inbound `seq` at or below the highest it has accepted (`frame-seq-replay`, a
// 403 this client reads as a blocked origin). Sealing and signing are asynchronous, so two commands
// sent together could finish in the other order and the lower `seq` arrive second. Its own file
// because the signer is replaced for the whole module.

import { describe, expect, it, vi } from 'vitest'

import { RelayClient } from './client'
import { DeviceDouble } from './deviceDouble'

const slow = vi.hoisted(() => ({ calls: 0 }))

vi.mock('./crypto/identity', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./crypto/identity')>()
  return {
    ...actual,
    // The first signature finishes last, the order an uneven crypto queue can produce.
    signCommand: async (...args: Parameters<typeof actual.signCommand>) => {
      const signature = await actual.signCommand(...args)
      if (++slow.calls === 1) await new Promise((resolve) => setTimeout(resolve, 30))
      return signature
    },
  }
})

describe('RelayClient command order', () => {
  it('hands concurrent commands to fetch in seq order', async () => {
    const device = await DeviceDouble.create()
    const client = new RelayClient(device.pairing, device.clientDeps())

    const sends = ['conv_eBDSuDrJ2V6vMAmsykyHJg', 'conv_Ftz1mYQ9SkyCe8T1hVbXfQ', 'conv_3pLqY9vB2xNmK8rT5wZcAg'].map(
      (conversationId) =>
        client.sendCommand(
          {
            type: 'conversation.prompt',
            commandId: client.newId('cmd_'),
            clientRequestId: client.newId('req_'),
            conversationId,
            generation: 1,
            issuedAtMs: device.nowMs,
            expectedRevision: 1,
            text: 'hi',
          },
          {
            commandId: client.newId('cmd_'),
            clientRequestId: client.newId('req_'),
            targetDeviceId: device.deviceId,
            generation: 1,
          },
        ),
    )
    await Promise.all(sends)

    expect(device.received.map((r) => r.frame.envelope.seq)).toEqual([0, 1, 2])
  })
})
