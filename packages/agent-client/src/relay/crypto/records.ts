// Record keys, the SAS confirmation code, and the key envelopes the app wraps them in (RLY-4-4).
// Mirrors desktop/src-tauri/src/crypto/records.rs byte for byte; vectors in
// desktop/protocol/fixtures/records/ and desktop/protocol/fixtures/sas/, both written by Rust.
//
// This is the browser half of design §7.2's fourth paragraph:
//
// > 통신용 세션 키와 보관 기록용 키는 분리한다. 서버에 보관하는 대화·첨부는 대화와 키 세대별 키로
// > 암호화하고, 기록 열람을 승인한 각 브라우저의 검증된 키에만 키를 암호화하여 전달한다. …
// > 앱은 키 전달·브라우저 승인 범위를 서명 등으로 인증하고 수신자가 검증한다.
//
// The browser never *makes* a record key. It receives one wrapped for it, checks who wrapped it, and
// opens records with it. Three consequences worth stating, because they are what the code enforces:
//
//  1. **The signature is checked before the AEAD.** `unwrapRecordKey` verifies the app's ECDSA
//     signature over the ciphertext first, so a relay-invented envelope is refused without the wrap
//     key ever being derived — the same order `verifyAndOpen` uses for a command frame.
//  2. **`deploymentId` and `browserKeyId` are supplied by this browser, not read from the wire.**
//     They are in the associated data, so an envelope relayed from another deployment or addressed to
//     another browser fails the tag check rather than being quietly accepted (D8, §7.4's "다른
//     계정·조직의 암호문 목록·메타데이터·키 봉투 조회도 서버에서 거부하고" — and the client does not
//     rely on the server having done that).
//  3. **A generation is a key.** Nothing here re-keys or upgrades: if the app rotated, the browser
//     needs the new generation's envelope, and the records written under the old one stay openable
//     only with the old key it still holds. That is what makes revocation work (design §7.2), and it
//     is why `openRecordEvent` refuses a header whose generation is not the one the key came from.

import { b64, importPeerAgreementKey, publicJwkToSec1, subtle, unb64, type PublicJwk } from './keys'
import { importVerifyKey } from './keys'
import {
  KEY_INFO_BROWSER_TO_DEVICE,
  KEY_INFO_DEVICE_TO_BROWSER,
  RECORD_AAD_LABEL,
  RECORD_AGREEMENT_LABEL,
  RECORD_COMMAND_LABEL,
  RECORD_ENVELOPE_LABEL,
  RECORD_WRAP_LABEL,
  SAS_LABEL,
  Writer,
  bs,
} from './wire'
import type { Direction, SessionKeys } from './session'

/** A record key is an AES-256 key: 32 bytes, nothing else. */
export const RECORD_KEY_LEN = 32
export const NONCE_LEN = 12
export const TAG_LEN = 16
export const SIGNATURE_LEN = 64

/** Six digits, which is what a user will actually read off one screen and compare with another. */
export const SAS_DIGITS = 6

/** The first 8 base64url characters of `SHA-256(SEC1)` — 48 bits of the digest. */
export const FINGERPRINT_CHARS = 8

export class RecordError extends Error {}

/** 32 raw bytes. Not a branded type: it goes straight into `subtle().importKey('raw', …)`. */
export type RecordKey = Uint8Array

// ---------------------------------------------------------------------------
// The SAS confirmation code (C3)
// ---------------------------------------------------------------------------

/**
 * The six digits the user compares between the relay app's native window and this browser.
 *
 * `SHA-256("SITKRELAY-SAS-v1" ‖ lp(deploymentId) ‖ lp(pairingId) ‖ lp(browserPub SEC1) ‖
 * lp(devicePub SEC1))`, then the first four bytes as a big-endian u32 modulo 10^6, zero padded.
 *
 * Derived on both sides rather than issued by the server (RLY-4-1 결함 3 / condition C3). Until
 * RLY-4-4 the deployment server drew six digits and handed the same number to both ends, so a server
 * that substituted the browser's public key on the way to the app could still show the user two codes
 * that matched. Because the number is now a function of **both** public keys, the app's window shows
 * a digest of the key it is about to trust and this browser shows a digest of the key it actually
 * holds: they agree only if nothing was swapped, and the user is the one who notices.
 *
 * The two key slots are not interchangeable — browser first, device second. `sasCode` in
 * `crypto/device_identity.rs` builds the same bytes, and `desktop/protocol/fixtures/sas/` pins that
 * they agree.
 */
export async function sasCode(
  deploymentId: string,
  pairingId: string,
  browserPublicJwk: PublicJwk,
  devicePublicJwk: PublicJwk,
): Promise<string> {
  const payload = new Writer()
    .label(SAS_LABEL)
    .str(deploymentId)
    .str(pairingId)
    .bytes(publicJwkToSec1(browserPublicJwk))
    .bytes(publicJwkToSec1(devicePublicJwk))
    .finish()
  const digest = new Uint8Array(await subtle().digest('SHA-256', bs(payload)))
  const head = new DataView(digest.buffer, digest.byteOffset, 4).getUint32(0, false)
  const modulus = 10 ** SAS_DIGITS
  return String(head % modulus).padStart(SAS_DIGITS, '0')
}

/**
 * A short, stable name for one public key, for the line under the code on both screens.
 *
 * Defence in depth on top of the SAS rather than a replacement: the SAS already depends on both keys,
 * but a user shown a mismatch has no way to tell *which* key differs, and "브라우저 키 지문이 앱
 * 화면과 다르다" is something they can act on. Over the digest rather than the key bytes, so two keys
 * sharing a coordinate prefix do not share a fingerprint.
 */
export async function keyFingerprint(jwk: PublicJwk): Promise<string> {
  const digest = new Uint8Array(await subtle().digest('SHA-256', bs(publicJwkToSec1(jwk))))
  return b64(digest).slice(0, FINGERPRINT_CHARS)
}

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

/**
 * What a sealed record is. The value is in the associated data *and* it picks the nonce tag: 1 and 2
 * belong to the session directions (`crypto/session.ts`), so this layer starts at 3. Without the tag,
 * a snapshot and an event at the same `seq` would share a nonce under one key, which the associated
 * data does not prevent.
 */
export type RecordKind = 'event' | 'snapshot' | 'attachment'

export function recordKindTag(kind: RecordKind): number {
  if (kind === 'event') return 3
  if (kind === 'snapshot') return 4
  // RLY-4-6. An attachment chunk, whose `seq` is the chunk index — so its nonce is
  // `u32(5) ‖ u64(chunkIndex)`. Sealed through `agent/relay/remoteAttachments.ts`, which binds two
  // more fields than a record header carries; the tag is allocated here because a number picked
  // somewhere else is a number that collides with the next one picked here.
  return 5
}

/** Everything a sealed record is bound to. Mirrors `RecordHeader` in `crypto/records.rs`. */
export interface RecordHeader {
  protocolVersion: number
  /** Canonical origin of the deployment (D8). Supplied by this browser, never read from the wire. */
  deploymentId: string
  conversationId: string
  keyGeneration: number
  /** For an event, its `inner.seq`. For a snapshot, the highest event seq it covers. */
  seq: bigint
  kind: RecordKind
}

export function recordAad(h: RecordHeader): Uint8Array {
  return new Writer()
    .label(RECORD_AAD_LABEL)
    .u8(h.protocolVersion)
    .str(h.deploymentId)
    .str(h.conversationId)
    .u32(h.keyGeneration)
    .u64(h.seq)
    .str(h.kind)
    .finish()
}

/** `u32(kind tag) ‖ u64(seq)`. See [`RecordKind`] and the module note on why it cannot collide. */
export function recordNonce(h: RecordHeader): Uint8Array {
  return new Writer().u32(recordKindTag(h.kind)).u64(h.seq).finish()
}

async function aesKey(raw: Uint8Array, usage: KeyUsage): Promise<CryptoKey> {
  if (raw.length !== RECORD_KEY_LEN) throw new RecordError('a record key must be 32 bytes')
  return subtle().importKey('raw', bs(raw), 'AES-GCM', false, [usage])
}

/**
 * Opens one sealed record.
 *
 * `header.keyGeneration` is checked against `keyGeneration` — the generation the key was unwrapped
 * for — before the AEAD, so a caller that fetched the wrong generation gets a named error rather than
 * an opaque decrypt failure. The AEAD would refuse it too (the generation is in the associated data);
 * having both means the *reason* survives to the call site, which is what a "revoked browser cannot
 * read the new generation" test wants to assert on.
 */
export async function openRecordEvent(
  recordKey: RecordKey,
  keyGeneration: number,
  header: RecordHeader,
  ciphertextB64: string,
): Promise<Uint8Array> {
  if (header.keyGeneration !== keyGeneration) {
    throw new RecordError(
      `record is at key generation ${header.keyGeneration}, this key is generation ${keyGeneration}`,
    )
  }
  const ciphertext = unb64(ciphertextB64)
  if (ciphertext.length < TAG_LEN) throw new RecordError('record opening failed')
  const key = await aesKey(recordKey, 'decrypt')
  try {
    return new Uint8Array(
      await subtle().decrypt(
        {
          name: 'AES-GCM',
          iv: bs(recordNonce(header)),
          additionalData: bs(recordAad(header)),
          tagLength: 128,
        },
        key,
        bs(ciphertext),
      ),
    )
  } catch {
    throw new RecordError('record opening failed')
  }
}

/**
 * Seals one record. The browser does not normally do this — the app writes records — but the fixture
 * tests need to prove the two implementations agree in both directions, and a browser that can only
 * open cannot show that it builds the same associated data.
 */
export async function sealRecord(
  recordKey: RecordKey,
  header: RecordHeader,
  plaintext: Uint8Array,
): Promise<Uint8Array> {
  const key = await aesKey(recordKey, 'encrypt')
  return new Uint8Array(
    await subtle().encrypt(
      {
        name: 'AES-GCM',
        iv: bs(recordNonce(header)),
        additionalData: bs(recordAad(header)),
        tagLength: 128,
      },
      key,
      bs(plaintext),
    ),
  )
}

// ---------------------------------------------------------------------------
// Command keys for the relayed path (RLY-4-5)
// ---------------------------------------------------------------------------

/** Which conversation and generation a command key belongs to. */
export interface RecordContext {
  deploymentId: string
  conversationId: string
  keyGeneration: number
}

/**
 * The pair of AEAD keys a **relayed command** travels under, derived from the conversation's record
 * key.
 *
 * On the relayed path there is no loopback handshake, so there is no ECDH session key: after the SAS
 * approval the only shared secret is the record key. Commands therefore need keys derived from it —
 * and *derived* rather than the record key itself, because a command travels in an ordinary §2.1
 * envelope whose nonce is `u32(direction 1|2) ‖ u64(seq)`. Sealing commands under the record key
 * would put that counter and the records' `u32(3|4) ‖ u64(seq)` counter under one key, with each side
 * counting independently — the exact shape of RLY-4-1 결함 1. One HKDF expansion makes them different
 * keys, so `crypto/envelope.ts`, the nine AAD fields, the two `direction` values, `parseFixture` and
 * `protocolVersion` are all untouched.
 *
 * Salted with the deployment, the conversation and the generation, so a command cannot be replayed
 * into another conversation or from one server's relay into another's (D8) — and so the keys **rotate
 * with the generation**, which means a revoked browser loses sending as well as reading. That falls
 * out of the derivation rather than needing its own rule, and it is the stronger reading of design
 * §7.2's "해당 키의 새 연결과 명령을 거부한다".
 */
export async function deriveRecordCommandKeys(
  recordKey: RecordKey,
  ctx: RecordContext,
): Promise<SessionKeys> {
  const transcript = new Writer()
    .label(RECORD_COMMAND_LABEL)
    .str(ctx.deploymentId)
    .str(ctx.conversationId)
    .u32(ctx.keyGeneration)
    .finish()
  const salt = new Uint8Array(await subtle().digest('SHA-256', bs(transcript)))
  const base = await subtle().importKey('raw', bs(recordKey), 'HKDF', false, ['deriveBits'])
  const expand = async (info: string) =>
    new Uint8Array(
      await subtle().deriveBits(
        { name: 'HKDF', hash: 'SHA-256', salt: bs(salt), info: bs(new TextEncoder().encode(info)) },
        base,
        256,
      ),
    )
  return {
    deviceToBrowser: await expand(KEY_INFO_DEVICE_TO_BROWSER),
    browserToDevice: await expand(KEY_INFO_BROWSER_TO_DEVICE),
  }
}

/** The one direction a browser seals with, for callers that want a single key. */
export async function deriveRecordCommandKey(
  recordKey: RecordKey,
  ctx: RecordContext,
  direction: Direction = 'browser-to-device',
): Promise<Uint8Array> {
  const keys = await deriveRecordCommandKeys(recordKey, ctx)
  return direction === 'device-to-browser' ? keys.deviceToBrowser : keys.browserToDevice
}

// ---------------------------------------------------------------------------
// The browser's record agreement key
// ---------------------------------------------------------------------------

/**
 * What this browser signs so the app will wrap record keys for it.
 *
 * `"SITKRELAY-RECAGREE-v1" ‖ lp(deploymentId) ‖ lp(browserKeyId) ‖ lp(agreementPub SEC1)`, signed by
 * the long-term identity key. The agreement key reaches the app through the deployment server, so on
 * its own it is a key a relay chose; the signature ties it to the identity key that was approved
 * during pairing under a SAS the user compared. Design §7.2: "서버가 보내 준 공개 키만으로 새 상대를
 * 자동 신뢰하거나 키 변경을 자동 수락하지 않는다."
 */
export function agreementClaimPayload(
  deploymentId: string,
  browserKeyId: string,
  agreementPublicJwk: PublicJwk,
): Uint8Array {
  return new Writer()
    .label(RECORD_AGREEMENT_LABEL)
    .str(deploymentId)
    .str(browserKeyId)
    .bytes(publicJwkToSec1(agreementPublicJwk))
    .finish()
}

export interface AgreementKeyClaim {
  browserKeyId: string
  agreementPublicKey: PublicJwk
  /** base64url of the 64-byte `r ‖ s`. */
  signature: string
}

/** Signs this browser's record agreement key with its identity key. */
export async function claimAgreementKey(
  identityPrivateKey: CryptoKey,
  deploymentId: string,
  browserKeyId: string,
  agreementPublicJwk: PublicJwk,
): Promise<AgreementKeyClaim> {
  const payload = agreementClaimPayload(deploymentId, browserKeyId, agreementPublicJwk)
  const signature = new Uint8Array(
    await subtle().sign({ name: 'ECDSA', hash: 'SHA-256' }, identityPrivateKey, bs(payload)),
  )
  return {
    browserKeyId,
    agreementPublicKey: agreementPublicJwk,
    signature: b64(signature),
  }
}

// ---------------------------------------------------------------------------
// Key envelopes
// ---------------------------------------------------------------------------

/**
 * One record key, wrapped for one browser and signed by the app. What
 * `GET /api/agent/relay/conversations/:id/key-envelopes` returns, one per generation.
 *
 * `deploymentId` is deliberately **not** a field: it is bound into the associated data and the
 * signature, and each end supplies its own. A field the receiver takes from the sender is a field the
 * sender chooses, and D8's whole point is that the deployment is not the relay's to choose.
 */
export interface KeyEnvelope {
  protocolVersion: number
  conversationId: string
  keyGeneration: number
  /** Which browser this is for. Re-checked against the key id this browser holds. */
  browserKeyId: string
  appAgreementPublicKey: PublicJwk
  browserAgreementPublicKey: PublicJwk
  /** base64url, 12 bytes. Random per wrap — see `crypto/records.rs` on why not a counter. */
  nonce: string
  /** base64url of `wrapped record key ‖ 16-byte tag`, i.e. 48 bytes. */
  ciphertext: string
  /** base64url of the app identity key's 64-byte `r ‖ s`. */
  signature: string
}

/** Who this browser is, for the two fields the receiver supplies itself. */
export interface RecipientBinding {
  deploymentId: string
  browserKeyId: string
  /** The browser's long-term record agreement pair. The public half names the recipient. */
  agreementKeys: CryptoKeyPair
  /** The device public key from the pairing record — the key that must have signed the envelope. */
  appIdentityPublicJwk: PublicJwk
}

function envelopeAad(
  binding: RecipientBinding,
  envelope: KeyEnvelope,
  appAgreementPublicJwk: PublicJwk,
  browserAgreementPublicJwk: PublicJwk,
): Uint8Array {
  return new Writer()
    .label(RECORD_ENVELOPE_LABEL)
    .u8(envelope.protocolVersion)
    .str(binding.deploymentId)
    .str(envelope.conversationId)
    .u32(envelope.keyGeneration)
    .str(binding.browserKeyId)
    .bytes(publicJwkToSec1(appAgreementPublicJwk))
    .bytes(publicJwkToSec1(browserAgreementPublicJwk))
    .finish()
}

/**
 * `aad ‖ lp(nonce) ‖ lp(ciphertext)` — what the app's identity key signs.
 *
 * The signature covers the ciphertext rather than the record key, for the same reason
 * `signingPayload` covers a command's ciphertext: the recipient checks it before unwrapping.
 */
function envelopeSigningPayload(aad: Uint8Array, nonce: Uint8Array, ciphertext: Uint8Array): Uint8Array {
  const tail = new Writer().bytes(nonce).bytes(ciphertext).finish()
  const out = new Uint8Array(aad.length + tail.length)
  out.set(aad, 0)
  out.set(tail, aad.length)
  return out
}

/**
 * The wrap key: HKDF over the ECDH secret, salted with everything the envelope is for.
 *
 * One wrap key per `(deployment, conversation, generation, browser, both agreement keys)`, so the
 * same two long-term keys never produce the same AES key twice for two different record keys.
 */
async function wrapKey(
  agreementPrivateKey: CryptoKey,
  appAgreementPublic: CryptoKey,
  binding: RecipientBinding,
  envelope: KeyEnvelope,
  appAgreementPublicJwk: PublicJwk,
  browserAgreementPublicJwk: PublicJwk,
): Promise<CryptoKey> {
  const transcript = new Writer()
    .label(RECORD_WRAP_LABEL)
    .str(binding.deploymentId)
    .str(envelope.conversationId)
    .u32(envelope.keyGeneration)
    .str(binding.browserKeyId)
    .bytes(publicJwkToSec1(appAgreementPublicJwk))
    .bytes(publicJwkToSec1(browserAgreementPublicJwk))
    .finish()
  const salt = new Uint8Array(await subtle().digest('SHA-256', bs(transcript)))

  const ikm = new Uint8Array(
    await subtle().deriveBits({ name: 'ECDH', public: appAgreementPublic }, agreementPrivateKey, 256),
  )
  const base = await subtle().importKey('raw', bs(ikm), 'HKDF', false, ['deriveBits'])
  const raw = new Uint8Array(
    await subtle().deriveBits(
      {
        name: 'HKDF',
        hash: 'SHA-256',
        salt: bs(salt),
        info: bs(new TextEncoder().encode(RECORD_WRAP_LABEL)),
      },
      base,
      256,
    ),
  )
  return subtle().importKey('raw', bs(raw), 'AES-GCM', false, ['decrypt'])
}

/**
 * Opens one key envelope and answers the record key inside it.
 *
 * Order — version, recipient, signature, then the AEAD — is the same "verify before decrypt" order
 * `verifyAndOpen` uses for a command frame, and for the same reason: a forged envelope is refused
 * before the wrap key is derived. `PROTOCOL_VERSION` is checked rather than negotiated, because a
 * version this build does not know is a byte layout it cannot check (README §7).
 */
export async function unwrapRecordKey(
  envelope: KeyEnvelope,
  binding: RecipientBinding,
  protocolVersion: number,
): Promise<RecordKey> {
  if (envelope.protocolVersion !== protocolVersion) {
    throw new RecordError(`key envelope protocol version ${envelope.protocolVersion} is not ${protocolVersion}`)
  }
  if (envelope.browserKeyId !== binding.browserKeyId) {
    throw new RecordError('this key envelope is addressed to another browser')
  }

  const browserAgreementPublicJwk = await exportedPublicJwk(binding.agreementKeys.publicKey)
  // The envelope has to name *this* browser's agreement key, not merely a key on the curve: an
  // envelope addressed to another key must not be attempted.
  if (
    !sameJwk(envelope.browserAgreementPublicKey, browserAgreementPublicJwk)
  ) {
    throw new RecordError('this key envelope was not wrapped to this browser agreement key')
  }

  const nonce = unb64(envelope.nonce)
  const ciphertext = unb64(envelope.ciphertext)
  if (nonce.length !== NONCE_LEN) throw new RecordError('a key envelope nonce must be 12 bytes')
  const signature = unb64(envelope.signature)
  if (signature.length !== SIGNATURE_LEN) throw new RecordError('the key envelope signature did not verify')

  const aad = envelopeAad(
    binding,
    envelope,
    envelope.appAgreementPublicKey,
    browserAgreementPublicJwk,
  )
  const payload = envelopeSigningPayload(aad, nonce, ciphertext)
  const verifyKey = await importVerifyKey(binding.appIdentityPublicJwk)
  const ok = await subtle().verify(
    { name: 'ECDSA', hash: 'SHA-256' },
    verifyKey,
    bs(signature),
    bs(payload),
  )
  if (!ok) throw new RecordError('the key envelope signature did not verify')

  const appAgreementPublic = await importPeerAgreementKey(envelope.appAgreementPublicKey)
  const key = await wrapKey(
    binding.agreementKeys.privateKey,
    appAgreementPublic,
    binding,
    envelope,
    envelope.appAgreementPublicKey,
    browserAgreementPublicJwk,
  )

  let opened: Uint8Array
  try {
    opened = new Uint8Array(
      await subtle().decrypt(
        { name: 'AES-GCM', iv: bs(nonce), additionalData: bs(aad), tagLength: 128 },
        key,
        bs(ciphertext),
      ),
    )
  } catch {
    throw new RecordError('key envelope opening failed')
  }
  if (opened.length !== RECORD_KEY_LEN) throw new RecordError('a wrapped record key is not 32 bytes')
  return opened
}

async function exportedPublicJwk(key: CryptoKey): Promise<PublicJwk> {
  const jwk = await subtle().exportKey('jwk', key)
  return { kty: 'EC', crv: 'P-256', x: jwk.x!, y: jwk.y! }
}

function sameJwk(a: PublicJwk | undefined, b: PublicJwk | undefined): boolean {
  return !!a && !!b && a.kty === b.kty && a.crv === b.crv && a.x === b.x && a.y === b.y
}
