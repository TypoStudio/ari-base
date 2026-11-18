// Moved from relay/spike/crypto/web/src/identity.ts (RLY-2-2). Vectors: desktop/spike/crypto/vectors.json
// Command sender authentication with ECDSA P-256 / SHA-256. Mirrors rust/src/identity.rs.
// Signatures are the 64-byte r||s form on both sides; no DER anywhere.

import { SIGNATURE_LABEL, Writer, bs } from './wire'
import { subtle } from './keys'

export const SIGNATURE_LEN = 64

export interface CommandBinding {
  deploymentId: string
  commandId: string
  clientRequestId: string
  conversationId: string
  targetDeviceId: string
  generation: number
  seq: bigint
  expiresAtMs: bigint
}

export class IdentityError extends Error {}

export async function signingPayload(b: CommandBinding, ciphertext: Uint8Array): Promise<Uint8Array> {
  const hash = new Uint8Array(await subtle().digest('SHA-256', bs(ciphertext)))
  return new Writer()
    .label(SIGNATURE_LABEL)
    .str(b.deploymentId)
    .str(b.commandId)
    .str(b.clientRequestId)
    .str(b.conversationId)
    .str(b.targetDeviceId)
    .u32(b.generation)
    .u64(b.seq)
    .u64(b.expiresAtMs)
    .bytes(hash)
    .finish()
}

export async function signCommand(key: CryptoKey, b: CommandBinding, ciphertext: Uint8Array): Promise<Uint8Array> {
  const payload = await signingPayload(b, ciphertext)
  return new Uint8Array(await subtle().sign({ name: 'ECDSA', hash: 'SHA-256' }, key, bs(payload)))
}

export async function verifyCommand(key: CryptoKey, b: CommandBinding, ciphertext: Uint8Array, signature: Uint8Array): Promise<void> {
  if (signature.length !== SIGNATURE_LEN) throw new IdentityError('command signature did not verify')
  const payload = await signingPayload(b, ciphertext)
  const ok = await subtle().verify({ name: 'ECDSA', hash: 'SHA-256' }, key, bs(signature), bs(payload))
  if (!ok) throw new IdentityError('command signature did not verify')
}
