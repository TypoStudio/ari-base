// Moved from relay/spike/crypto/web/src/keys.ts (RLY-2-2). Vectors: desktop/spike/crypto/vectors.json
// Key import and encoding. JWK is the one private-key format WebCrypto and the Rust side can both
// read without an ASN.1 parser. Keys created for real use are non-extractable; the vectors import
// known private keys only so the two implementations can be compared.

import { RelayError } from '../client'

export interface PublicJwk {
  kty: 'EC'
  crv: 'P-256'
  x: string
  y: string
}

export interface PrivateJwk extends PublicJwk {
  d: string
}

export class KeyError extends Error {}

// Bound at module scope, as every module here has always done — but read through the accessor
// below rather than used directly.
const webSubtle: SubtleCrypto | undefined = globalThis.crypto?.subtle

/**
 * The one gate in front of WebCrypto (RLY-5-7, 결함 B-1).
 *
 * An engine without `crypto.subtle` — an insecure context, or an old browser — used to surface as a
 * bare `TypeError` at the first call, which no screen can turn into a sentence. It is a typed
 * refusal instead, and the message is the i18n key the screen shows.
 *
 * This is **not** a capability check with a fallback behind it. There is no plaintext path (design
 * §7.3): the throw happens before any body is built, so the browser that cannot encrypt sends
 * nothing. Every other module in `agent/relay` seals through this accessor so the refusal is the
 * same one wherever the first call happens to be.
 *
 * `RelayError` comes from `../client`, which imports this file back. The cycle is safe in both
 * import orders because nothing here touches the class at module-evaluation time — `subtle` is a
 * hoisted function declaration and the `new RelayError` is inside it. Keeping the one failure type
 * is worth more than avoiding the edge: a second class would break every `instanceof RelayError`
 * downstream.
 */
export function subtle(): SubtleCrypto {
  if (!webSubtle) {
    throw new RelayError('UNSUPPORTED_ENVIRONMENT', 'agent.relay.unsupportedEnvironment')
  }
  return webSubtle
}

export function b64(bytes: Uint8Array): string {
  let bin = ''
  for (const b of bytes) bin += String.fromCharCode(b)
  return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '')
}

export function unb64(s: string): Uint8Array {
  if (!/^[A-Za-z0-9_-]*$/.test(s)) throw new KeyError('invalid base64url')
  const std = s.replace(/-/g, '+').replace(/_/g, '/')
  const pad = std.length % 4 === 0 ? '' : '='.repeat(4 - (std.length % 4))
  const bin = atob(std + pad)
  const out = new Uint8Array(bin.length)
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i)
  return out
}

function checkJwk(jwk: PublicJwk): void {
  if (jwk.kty !== 'EC' || jwk.crv !== 'P-256') throw new KeyError('unsupported key type or curve')
  for (const c of [jwk.x, jwk.y]) {
    if (unb64(c).length !== 32) throw new KeyError('key coordinate is not 32 bytes')
  }
}

/**
 * WebCrypto validates that the point is on the curve during import and throws otherwise, which is
 * what rejects a malicious peer key. The wrapper turns that into KeyError so callers see one type.
 */
export async function importPeerAgreementKey(jwk: PublicJwk): Promise<CryptoKey> {
  checkJwk(jwk)
  try {
    return await subtle().importKey('jwk', { kty: 'EC', crv: 'P-256', x: jwk.x, y: jwk.y }, { name: 'ECDH', namedCurve: 'P-256' }, true, [])
  } catch {
    throw new KeyError('public key is not a valid P-256 point')
  }
}

export async function importOwnAgreementKey(jwk: PrivateJwk): Promise<CryptoKey> {
  checkJwk(jwk)
  return subtle().importKey('jwk', { ...jwk, key_ops: ['deriveBits'] }, { name: 'ECDH', namedCurve: 'P-256' }, false, ['deriveBits'])
}

export async function importVerifyKey(jwk: PublicJwk): Promise<CryptoKey> {
  checkJwk(jwk)
  try {
    return await subtle().importKey('jwk', { kty: 'EC', crv: 'P-256', x: jwk.x, y: jwk.y }, { name: 'ECDSA', namedCurve: 'P-256' }, true, ['verify'])
  } catch {
    throw new KeyError('public key is not a valid P-256 point')
  }
}

export async function importSignKey(jwk: PrivateJwk): Promise<CryptoKey> {
  checkJwk(jwk)
  return subtle().importKey('jwk', { ...jwk, key_ops: ['sign'] }, { name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign'])
}

/** Non-extractable long-term identity, the production shape of a browser key. */
export async function generateIdentity(): Promise<CryptoKeyPair> {
  return subtle().generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify'])
}

export async function generateAgreementKey(): Promise<CryptoKeyPair> {
  return subtle().generateKey({ name: 'ECDH', namedCurve: 'P-256' }, false, ['deriveBits'])
}

export async function exportPublicJwk(key: CryptoKey): Promise<PublicJwk> {
  const jwk = await subtle().exportKey('jwk', key)
  return { kty: 'EC', crv: 'P-256', x: jwk.x!, y: jwk.y! }
}

/** Uncompressed SEC1 point (0x04 || x || y), the form the handshake transcript uses. */
export function publicJwkToSec1(jwk: PublicJwk): Uint8Array {
  const out = new Uint8Array(65)
  out[0] = 0x04
  out.set(unb64(jwk.x), 1)
  out.set(unb64(jwk.y), 33)
  return out
}
