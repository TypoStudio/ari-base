// Rejection behaviour, one changed field per assertion. Mirrors rust/tests/negative.rs.

import { describe, expect, it } from 'vitest'
import {
  importPeerAgreementKey, importVerifyKey, exportPublicJwk, generateAgreementKey,
  deriveSessionKeys, seal, open, signCommand, verifyCommand, KeyError,
  type EnvelopeHeader, type CommandBinding, type PublicJwk,
} from './index'

async function pair() {
  const device = await generateAgreementKey()
  const browser = await generateAgreementKey()
  const ctx = { deploymentId: 'https://issue.example-a.test', devicePublic: await exportPublicJwk(device.publicKey), browserPublic: await exportPublicJwk(browser.publicKey), pairingId: 'pair_1', keyGeneration: 3 }
  const keys = await deriveSessionKeys(browser.privateKey, device.publicKey, ctx)
  return { device, browser, ctx, keys }
}

const header = (): EnvelopeHeader => ({
  protocolVersion: 2, deploymentId: 'https://issue.example-a.test', keyGeneration: 3,
  senderId: 'brw_1', targetId: 'dev_1', conversationId: 'conv_1', seq: 42n, expiresAtMs: 1_800_000_000_000n, direction: 'browser-to-device',
})

describe('envelope rejects', () => {
  it('tampered ciphertext and tag', async () => {
    const { keys } = await pair()
    const h = header()
    const ct = await seal(keys.browserToDevice, h, new TextEncoder().encode('hello'))
    const a = ct.slice(); a[0] ^= 1
    await expect(open(keys.browserToDevice, h, a)).rejects.toThrow()
    const b = ct.slice(); b[b.length - 1] ^= 0x80
    await expect(open(keys.browserToDevice, h, b)).rejects.toThrow()
  })

  it('every header field change', async () => {
    const { keys } = await pair()
    const h = header()
    const ct = await seal(keys.browserToDevice, h, new TextEncoder().encode('hello'))
    const mutations: Array<[string, Partial<EnvelopeHeader>]> = [
      ['protocolVersion', { protocolVersion: 1 }],
      ['protocolVersion', { protocolVersion: 3 }],
      ['deploymentId', { deploymentId: 'https://issue.example-b.test' }],
      ['keyGeneration', { keyGeneration: 4 }],
      ['senderId', { senderId: 'brw_1x' }],
      ['targetId', { targetId: 'dev_other' }],
      ['conversationId', { conversationId: 'conv_other' }],
      ['seq', { seq: 43n }],
      ['expiresAtMs', { expiresAtMs: 1_800_000_000_001n }],
      ['direction', { direction: 'device-to-browser' }],
    ]
    for (const [name, m] of mutations) {
      await expect(open(keys.browserToDevice, { ...h, ...m }, ct), name).rejects.toThrow()
    }
  })

  it('wrong direction key and short ciphertext', async () => {
    const { keys } = await pair()
    const h = header()
    const ct = await seal(keys.browserToDevice, h, new Uint8Array(3))
    await expect(open(keys.deviceToBrowser, h, ct)).rejects.toThrow()
    await expect(open(keys.browserToDevice, h, new Uint8Array(15))).rejects.toThrow()
  })
})

describe('key import rejects', () => {
  it('off-curve point', async () => {
    const one = 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAE'
    const jwk: PublicJwk = { kty: 'EC', crv: 'P-256', x: one, y: one }
    await expect(importPeerAgreementKey(jwk)).rejects.toBeInstanceOf(KeyError)
    await expect(importVerifyKey(jwk)).rejects.toBeInstanceOf(KeyError)
  })
  it('wrong length coordinate and wrong curve label', async () => {
    await expect(importPeerAgreementKey({ kty: 'EC', crv: 'P-256', x: 'AQID', y: 'AQID' })).rejects.toBeInstanceOf(KeyError)
    await expect(importPeerAgreementKey({ kty: 'EC', crv: 'P-384' as 'P-256', x: 'AQID', y: 'AQID' })).rejects.toBeInstanceOf(KeyError)
  })
})

describe('session derivation', () => {
  it('differs per deployment, generation and pairing', async () => {
    const { device, browser, ctx, keys } = await pair()
    const d = async (c: typeof ctx) => deriveSessionKeys(browser.privateKey, device.publicKey, c)
    const hex = (k: Uint8Array) => Array.from(k).map((b) => b.toString(16).padStart(2, '0')).join('')
    expect(hex((await d({ ...ctx, deploymentId: 'https://issue.example-b.test' })).browserToDevice)).not.toBe(hex(keys.browserToDevice))
    expect(hex((await d({ ...ctx, keyGeneration: 4 })).browserToDevice)).not.toBe(hex(keys.browserToDevice))
    expect(hex((await d({ ...ctx, pairingId: 'pair_2' })).browserToDevice)).not.toBe(hex(keys.browserToDevice))
  })
})

describe('signature rejects', () => {
  const binding = (): CommandBinding => ({
    deploymentId: 'https://issue.example-a.test', commandId: 'cmd_1', clientRequestId: 'req_1', conversationId: 'conv_1', targetDeviceId: 'dev_1', generation: 2, seq: 9n, expiresAtMs: 1_800_000_000_000n,
  })

  it('every binding field change, other key, wrong length', async () => {
    const id = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify'])
    const other = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify'])
    const b = binding()
    const ct = new TextEncoder().encode('ciphertext')
    const sig = await signCommand(id.privateKey, b, ct)
    await expect(verifyCommand(id.publicKey, b, ct, sig)).resolves.toBeUndefined()
    await expect(verifyCommand(id.publicKey, b, new TextEncoder().encode('ciphertexT'), sig)).rejects.toThrow()
    const mutations: Array<[string, Partial<CommandBinding>]> = [
      ['deploymentId', { deploymentId: 'https://issue.example-b.test' }],
      ['commandId', { commandId: 'cmd_2' }],
      ['clientRequestId', { clientRequestId: 'req_2' }],
      ['conversationId', { conversationId: 'conv_2' }],
      ['targetDeviceId', { targetDeviceId: 'dev_2' }],
      ['generation', { generation: 3 }],
      ['seq', { seq: 10n }],
      ['expiresAtMs', { expiresAtMs: 1_800_000_000_001n }],
    ]
    for (const [name, m] of mutations) {
      await expect(verifyCommand(id.publicKey, { ...b, ...m }, ct, sig), name).rejects.toThrow()
    }
    await expect(verifyCommand(other.publicKey, b, ct, sig)).rejects.toThrow()
    await expect(verifyCommand(id.publicKey, b, ct, sig.slice(0, 63))).rejects.toThrow()
  })
})
