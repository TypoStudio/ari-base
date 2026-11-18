// Same vectors.json as the Rust suite. Any byte difference between the two implementations
// surfaces here, under Node's WebCrypto, before it can surface in a browser handshake.

import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { describe, expect, it } from 'vitest'
import {
  PROTOCOL_VERSION, SUITE, b64, unb64, bytesEqual,
  importOwnAgreementKey, importPeerAgreementKey, importVerifyKey, importSignKey, exportPublicJwk,
  transcript, salt, sharedSecret, deriveSessionKeys,
  aad, nonce, seal, open,
  signingPayload, verifyCommand, signCommand,
  type PrivateJwk, type PublicJwk, type Direction, type EnvelopeHeader, type CommandBinding,
} from './index'

interface Vectors {
  protocolVersion: number
  suite: string
  sessionCases: Array<{
    name: string; deploymentId: string; devicePrivate: PrivateJwk; browserPrivate: PrivateJwk
    pairingId: string; keyGeneration: number
    expected: { transcript: string; salt: string; sharedSecret: string; deviceToBrowserKey: string; browserToDeviceKey: string }
  }>
  envelopeCases: Array<{
    name: string; key: string; plaintext: string
    header: Omit<EnvelopeHeader, 'seq' | 'expiresAtMs'> & { seq: number | string; expiresAtMs: number | string }
    expected: { aad: string; nonce: string; ciphertext: string }
  }>
  signatureCases: Array<{
    name: string; signerPublic: PublicJwk; ciphertext: string; signature: string; valid: boolean; expectedPayload: string
    binding: Omit<CommandBinding, 'seq' | 'expiresAtMs'> & { seq: number | string; expiresAtMs: number | string }
  }>
  nonceCases: Array<{ name: string; direction: Direction; seq: number | string; expectedNonce: string }>
}

const raw = readFileSync(fileURLToPath(new URL('../../../../../app/spike/crypto/vectors.json', import.meta.url)), 'utf8')
// u64 values above 2^53 lose precision as JSON numbers, so re-parse them as BigInt from the source text.
const vectors: Vectors = JSON.parse(raw.replace(/"(seq|expiresAtMs)":\s*(\d+)/g, '"$1":"$2"'))
const big = (v: number | string) => BigInt(v)
const pub = (p: PrivateJwk): PublicJwk => ({ kty: 'EC', crv: 'P-256', x: p.x, y: p.y })

describe('vectors.json', () => {
  it('matches this implementation version', () => {
    expect(vectors.protocolVersion).toBe(PROTOCOL_VERSION)
    expect(vectors.suite).toBe(SUITE)
    const n = vectors.sessionCases.length + vectors.envelopeCases.length + vectors.signatureCases.length + vectors.nonceCases.length
    expect(n).toBeGreaterThanOrEqual(20)
  })
})

describe('session cases', () => {
  for (const c of vectors.sessionCases) {
    it(c.name, async () => {
      const ctx = { deploymentId: c.deploymentId, devicePublic: pub(c.devicePrivate), browserPublic: pub(c.browserPrivate), pairingId: c.pairingId, keyGeneration: c.keyGeneration }
      expect(b64(transcript(ctx))).toBe(c.expected.transcript)
      expect(b64(await salt(ctx))).toBe(c.expected.salt)

      // Browser side: own private + device public.
      const browserOwn = await importOwnAgreementKey(c.browserPrivate)
      const devicePeer = await importPeerAgreementKey(pub(c.devicePrivate))
      expect(b64(await sharedSecret(browserOwn, devicePeer))).toBe(c.expected.sharedSecret)
      const keys = await deriveSessionKeys(browserOwn, devicePeer, ctx)
      expect(b64(keys.deviceToBrowser)).toBe(c.expected.deviceToBrowserKey)
      expect(b64(keys.browserToDevice)).toBe(c.expected.browserToDeviceKey)

      // Reverse role gives the same result.
      const deviceOwn = await importOwnAgreementKey(c.devicePrivate)
      const browserPeer = await importPeerAgreementKey(pub(c.browserPrivate))
      expect(b64(await sharedSecret(deviceOwn, browserPeer))).toBe(c.expected.sharedSecret)
    })
  }
})

describe('envelope cases', () => {
  for (const c of vectors.envelopeCases) {
    it(c.name, async () => {
      const h: EnvelopeHeader = { ...c.header, seq: big(c.header.seq), expiresAtMs: big(c.header.expiresAtMs) }
      const key = unb64(c.key)
      const plaintext = unb64(c.plaintext)
      expect(b64(aad(h))).toBe(c.expected.aad)
      expect(b64(nonce(h))).toBe(c.expected.nonce)
      const ct = await seal(key, h, plaintext)
      expect(b64(ct)).toBe(c.expected.ciphertext)
      expect(bytesEqual(await open(key, h, ct), plaintext)).toBe(true)
      // And the Rust-produced ciphertext opens here too.
      expect(bytesEqual(await open(key, h, unb64(c.expected.ciphertext)), plaintext)).toBe(true)
    })
  }
})

describe('signature cases', () => {
  for (const c of vectors.signatureCases) {
    it(`${c.name} (valid=${c.valid})`, async () => {
      const b: CommandBinding = { ...c.binding, seq: big(c.binding.seq), expiresAtMs: big(c.binding.expiresAtMs) }
      const ct = unb64(c.ciphertext)
      expect(b64(await signingPayload(b, ct))).toBe(c.expectedPayload)
      const key = await importVerifyKey(c.signerPublic)
      const result = verifyCommand(key, b, ct, unb64(c.signature))
      if (c.valid) await expect(result).resolves.toBeUndefined()
      else await expect(result).rejects.toThrow()
    })
  }
})

describe('nonce cases', () => {
  for (const c of vectors.nonceCases) {
    it(c.name, () => {
      const h: EnvelopeHeader = { protocolVersion: 1, deploymentId: 'x', keyGeneration: 0, senderId: 's', targetId: 't', conversationId: 'c', seq: big(c.seq), expiresAtMs: 0n, direction: c.direction }
      expect(b64(nonce(h))).toBe(c.expectedNonce)
    })
  }
})

describe('browser-signed commands verify with a Rust-known key', () => {
  it('signs with the vector private key and verifies with its public half', async () => {
    const c = vectors.sessionCases[0]
    const signKey = await importSignKey(c.devicePrivate)
    const verifyKey = await importVerifyKey(pub(c.devicePrivate))
    const b: CommandBinding = { deploymentId: c.deploymentId, commandId: 'cmd', clientRequestId: 'req', conversationId: 'conv', targetDeviceId: 'dev', generation: 1, seq: 5n, expiresAtMs: 1n }
    const sig = await signCommand(signKey, b, new Uint8Array([1, 2, 3]))
    expect(sig.length).toBe(64)
    await expect(verifyCommand(verifyKey, b, new Uint8Array([1, 2, 3]), sig)).resolves.toBeUndefined()
    await expect(verifyCommand(verifyKey, b, new Uint8Array([1, 2, 4]), sig)).rejects.toThrow()
  })

  it('exports a generated public key as the same JWK shape the vectors use', async () => {
    const { generateIdentity } = await import('./keys')
    const pair = await generateIdentity()
    expect(pair.privateKey.extractable).toBe(false)
    const jwk = await exportPublicJwk(pair.publicKey)
    expect(unb64(jwk.x).length).toBe(32)
    expect(unb64(jwk.y).length).toBe(32)
  })
})
