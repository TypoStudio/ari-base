// Moved from relay/spike/crypto/web/src/envelope.ts (RLY-2-2). Vectors: desktop/spike/crypto/vectors.json
// AES-256-GCM envelope with the routing header as associated data. Mirrors rust/src/envelope.rs.

import { AAD_LABEL, Writer, bs } from './wire'
import { subtle } from './keys'
import { directionTag, type Direction } from './session'

export const NONCE_LEN = 12
export const TAG_LEN = 16

export interface EnvelopeHeader {
  protocolVersion: number
  deploymentId: string
  keyGeneration: number
  senderId: string
  targetId: string
  conversationId: string
  seq: bigint
  expiresAtMs: bigint
  direction: Direction
}

export class EnvelopeError extends Error {}

export function aad(h: EnvelopeHeader): Uint8Array {
  return new Writer()
    .label(AAD_LABEL)
    .u8(h.protocolVersion)
    .str(h.deploymentId)
    .u32(h.keyGeneration)
    .str(h.senderId)
    .str(h.targetId)
    .str(h.conversationId)
    .u64(h.seq)
    .u64(h.expiresAtMs)
    .u32(directionTag(h.direction))
    .finish()
}

/** 4-byte direction tag || 8-byte big-endian sequence number. Never reused under one key. */
export function nonce(h: EnvelopeHeader): Uint8Array {
  return new Writer().u32(directionTag(h.direction)).u64(h.seq).finish()
}

async function aesKey(raw: Uint8Array, usage: KeyUsage): Promise<CryptoKey> {
  if (raw.length !== 32) throw new EnvelopeError('session key must be 32 bytes')
  return subtle().importKey('raw', bs(raw), 'AES-GCM', false, [usage])
}

export async function seal(key: Uint8Array, h: EnvelopeHeader, plaintext: Uint8Array): Promise<Uint8Array> {
  const k = await aesKey(key, 'encrypt')
  return new Uint8Array(await subtle().encrypt({ name: 'AES-GCM', iv: bs(nonce(h)), additionalData: bs(aad(h)), tagLength: 128 }, k, bs(plaintext)))
}

export async function open(key: Uint8Array, h: EnvelopeHeader, ciphertext: Uint8Array): Promise<Uint8Array> {
  if (ciphertext.length < TAG_LEN) throw new EnvelopeError('AEAD opening failed')
  const k = await aesKey(key, 'decrypt')
  try {
    return new Uint8Array(await subtle().decrypt({ name: 'AES-GCM', iv: bs(nonce(h)), additionalData: bs(aad(h)), tagLength: 128 }, k, bs(ciphertext)))
  } catch {
    throw new EnvelopeError('AEAD opening failed')
  }
}
