// Moved from relay/spike/crypto/web/src/session.ts (RLY-2-2). Vectors: desktop/spike/crypto/vectors.json
// ECDH + HKDF into one AES-256-GCM key per direction. Mirrors rust/src/session.rs.

import { HANDSHAKE_LABEL, KEY_INFO_BROWSER_TO_DEVICE, KEY_INFO_DEVICE_TO_BROWSER, Writer, bs } from './wire'
import { publicJwkToSec1, subtle, type PublicJwk } from './keys'

const utf8 = new TextEncoder()

export type Direction = 'device-to-browser' | 'browser-to-device'

export function directionTag(d: Direction): number {
  return d === 'device-to-browser' ? 1 : 2
}

export interface HandshakeContext {
  /** Canonical origin of the deployment, e.g. https://issue.example.com. See design §2.1. */
  deploymentId: string
  devicePublic: PublicJwk
  browserPublic: PublicJwk
  pairingId: string
  keyGeneration: number
}

export function transcript(ctx: HandshakeContext): Uint8Array {
  return new Writer()
    .label(HANDSHAKE_LABEL)
    .str(ctx.deploymentId)
    .bytes(publicJwkToSec1(ctx.devicePublic))
    .bytes(publicJwkToSec1(ctx.browserPublic))
    .str(ctx.pairingId)
    .u32(ctx.keyGeneration)
    .finish()
}

export async function salt(ctx: HandshakeContext): Promise<Uint8Array> {
  return new Uint8Array(await subtle().digest('SHA-256', bs(transcript(ctx))))
}

export interface SessionKeys {
  deviceToBrowser: Uint8Array
  browserToDevice: Uint8Array
}

export async function sharedSecret(own: CryptoKey, peer: CryptoKey): Promise<Uint8Array> {
  return new Uint8Array(await subtle().deriveBits({ name: 'ECDH', public: peer }, own, 256))
}

export async function deriveFromShared(ikm: Uint8Array, ctx: HandshakeContext): Promise<SessionKeys> {
  const s = await salt(ctx)
  const base = await subtle().importKey('raw', bs(ikm), 'HKDF', false, ['deriveBits'])
  const expand = async (info: string) =>
    new Uint8Array(await subtle().deriveBits({ name: 'HKDF', hash: 'SHA-256', salt: bs(s), info: bs(utf8.encode(info)) }, base, 256))
  return {
    deviceToBrowser: await expand(KEY_INFO_DEVICE_TO_BROWSER),
    browserToDevice: await expand(KEY_INFO_BROWSER_TO_DEVICE),
  }
}

export async function deriveSessionKeys(own: CryptoKey, peer: CryptoKey, ctx: HandshakeContext): Promise<SessionKeys> {
  return deriveFromShared(await sharedSecret(own, peer), ctx)
}

export function keyForDirection(keys: SessionKeys, d: Direction): Uint8Array {
  return d === 'device-to-browser' ? keys.deviceToBrowser : keys.browserToDevice
}
