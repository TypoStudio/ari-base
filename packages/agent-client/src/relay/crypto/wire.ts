// Moved from relay/spike/crypto/web/src/wire.ts (RLY-2-2). Vectors: desktop/spike/crypto/vectors.json
// Canonical byte encoding. Must match desktop/spike/crypto/rust/src/wire.rs byte for byte.

export const AAD_LABEL = 'SITKRELAY-AAD-v1'
export const HANDSHAKE_LABEL = 'SITKRELAY-HS-v1'
export const SIGNATURE_LABEL = 'SITKRELAY-SIG-v1'
export const KEY_INFO_DEVICE_TO_BROWSER = 'SITKRELAY-KEY-v1:device-to-browser'
export const KEY_INFO_BROWSER_TO_DEVICE = 'SITKRELAY-KEY-v1:browser-to-device'

/**
 * The short authentication string the user compares between the native window and this browser
 * (RLY-4-4, condition C3). Must match `SAS_LABEL` in `crypto/wire.rs`.
 */
export const SAS_LABEL = 'SITKRELAY-SAS-v1'

/** Associated data label for a record sealed with a record key (RLY-4-4). */
export const RECORD_AAD_LABEL = 'SITKRELAY-REC-v1'

/** HKDF info and salt label for wrapping a record key for one recipient browser (RLY-4-4). */
export const RECORD_WRAP_LABEL = 'SITKRELAY-RECWRAP-v1'

/** Associated data and signing label for a per-recipient key envelope (RLY-4-4). */
export const RECORD_ENVELOPE_LABEL = 'SITKRELAY-RECENV-v1'

/** What a browser signs to claim a record agreement public key (RLY-4-4). */
export const RECORD_AGREEMENT_LABEL = 'SITKRELAY-RECAGREE-v1'

/**
 * HKDF salt label for the pair of command keys derived from a record key (RLY-4-4, for RLY-4-5's
 * relayed path). See `deriveRecordCommandKeys` in `crypto/records.ts` for why commands get derived
 * keys rather than a third nonce tag.
 */
export const RECORD_COMMAND_LABEL = 'SITKRELAY-RECCMD-v1'

/**
 * Device enrollment proof, **v2** since RLY-4-4: the payload gained `lp(browserPub SEC1)`, so the
 * label moved with the layout. Mirrors `ENROLL_LABEL` in `crypto/wire.rs` and `relayDeviceService.js`.
 */
export const ENROLL_LABEL = 'SITKRELAY-ENROLL-v2'

export const MAX_FIELD_LEN = 0xffff

const utf8 = new TextEncoder()

export class WireError extends Error {}

/** Growable big-endian byte builder mirroring the Rust `put_*` helpers. */
export class Writer {
  private chunks: Uint8Array[] = []

  label(s: string): this {
    this.chunks.push(utf8.encode(s))
    return this
  }

  u8(v: number): this {
    this.chunks.push(Uint8Array.of(v & 0xff))
    return this
  }

  u32(v: number): this {
    const b = new Uint8Array(4)
    new DataView(b.buffer).setUint32(0, v >>> 0, false)
    this.chunks.push(b)
    return this
  }

  u64(v: bigint): this {
    const b = new Uint8Array(8)
    new DataView(b.buffer).setBigUint64(0, BigInt.asUintN(64, v), false)
    this.chunks.push(b)
    return this
  }

  bytes(v: Uint8Array): this {
    if (v.length > MAX_FIELD_LEN) throw new WireError('length-prefixed field exceeds 65535 bytes')
    const len = new Uint8Array(2)
    new DataView(len.buffer).setUint16(0, v.length, false)
    this.chunks.push(len, v)
    return this
  }

  str(v: string): this {
    return this.bytes(utf8.encode(v))
  }

  finish(): Uint8Array {
    const total = this.chunks.reduce((n, c) => n + c.length, 0)
    const out = new Uint8Array(total)
    let off = 0
    for (const c of this.chunks) {
      out.set(c, off)
      off += c.length
    }
    return out
  }
}

export function concat(...parts: Uint8Array[]): Uint8Array {
  const w = new Writer()
  for (const p of parts) w['chunks'].push(p)
  return w.finish()
}

/**
 * WebCrypto parameters are typed as BufferSource over a plain ArrayBuffer, while TS 5.7+ types a
 * Uint8Array over ArrayBufferLike. Copying into a fresh ArrayBuffer satisfies the type and also
 * guarantees the crypto call never reads a shared or reused buffer.
 */
export function bs(x: Uint8Array): ArrayBuffer {
  const out = new ArrayBuffer(x.byteLength)
  new Uint8Array(out).set(x)
  return out
}

export function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false
  let diff = 0
  // `?? 0` is for `noUncheckedIndexedAccess` only: the index is always in range here, and the
  // loop must stay length-independent so the comparison does not leak where the bytes differ.
  for (let i = 0; i < a.length; i++) diff |= (a[i] ?? 0) ^ (b[i] ?? 0)
  return diff === 0
}
