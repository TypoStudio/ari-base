// Encrypted attachments over the relay, browser half (RLY-4-6).
//
// Mirrors `desktop/src-tauri/src/runtime/remote_attachments.rs` byte for byte; the vectors are in
// `desktop/protocol/fixtures/records/attachment-chunks.json`, written by Rust.
//
// RLY-3-5 uploads a dropped file to the app in 256 KiB chunks inside sealed commands. Over the relay
// that road is closed: the queue caps an envelope at 256 KiB, so a 25 MB screenshot would be a
// hundred queued commands, each a row in somebody's quota. So the bytes go to the object store
// instead — sealed here, with the conversation's **record key**, and the server is handed a
// presigned URL's worth of ciphertext and three fields of metadata.
//
// ## The object
//
// ```text
// object    := chunk(0) ‖ chunk(1) ‖ … ‖ chunk(n-1)
// chunk(i)  := u32(len of ciphertext, big endian) ‖ ciphertext(i)
// nonce(i)  := u32(5) ‖ u64(i)
// aad(i)    := "SITKRELAY-REC-v1" ‖ u8(pv) ‖ lp(deploymentId) ‖ lp(conversationId)
//              ‖ u32(keyGeneration) ‖ u64(i) ‖ lp("attachment") ‖ lp(attachmentId) ‖ u32(i)
// plain(0)  := the manifest — {"name","mime","size","sha256","chunkCount"}
// plain(i>0):= bytes [ (i-1)·1MiB, i·1MiB ) of the file
// ```
//
// Three consequences, and each is why a line of that layout is there:
//
//  1. **The name is chunk 0.** It is plaintext inside the sealed manifest, so the tracker stores
//     `{attachmentId, sizeBytes, createdAt}` and has no field that could hold a name — design §7.1's
//     첨부 본문·파일명 are both on the end-to-end side of the table. `remoteAttachments.test.ts`
//     asserts that against every `fetch` body this module makes.
//  2. **The length prefixes are the only unauthenticated bytes**, and safe to be: a wrong length
//     produces a wrong slice, and a wrong slice does not open. They exist because chunk 0 and the
//     last data chunk are both variable-length.
//  3. **`attachmentId` is in the associated data.** Two files of one conversation are two streams of
//     chunk indices under one record key; without the id, chunk 3 of A and chunk 3 of B are
//     interchangeable to the AEAD and a relay could splice one into the other.
//
// ## What this side is *not* responsible for
//
// The app re-runs every check after decrypting — the ceilings, the media type, the path (design
// §7.1: 크기·형식·경로 검사는 복호화하는 앱에서 다시 수행한다). Nothing here is a security boundary
// for the app; the cap below is a courtesy that fails the drop early rather than after a 25 MB
// upload the app was always going to refuse.

import { RECORD_AAD_LABEL, Writer, bs } from './crypto/wire'
import { RecordError, recordKindTag, type RecordKey } from './crypto/records'
import { subtle } from './crypto/keys'

/** Plaintext bytes per sealed data chunk. The app's `CHUNK_BYTES`. */
export const CHUNK_BYTES = 1024 * 1024

/** The most the sealed manifest may be, as plaintext. The app's `MAX_MANIFEST_BYTES`. */
export const MAX_MANIFEST_BYTES = 4096

/** The app's `MAX_FILE_BYTES` — 25 MiB of plaintext, and the number the composer's chip shows. */
export const MAX_FILE_BYTES = 25 * 1024 * 1024

/** The app's `MAX_CHUNKS`: the manifest plus one per megabyte of the ceiling. */
export const MAX_CHUNKS = 1 + Math.ceil(MAX_FILE_BYTES / CHUNK_BYTES)

/** The app's `MAX_OBJECT_BYTES`, and the tracker's per-file cap. */
export const MAX_OBJECT_BYTES = MAX_FILE_BYTES + 16 * MAX_CHUNKS + MAX_MANIFEST_BYTES + 16

const LEN_PREFIX = 4
const TAG_LEN = 16

/** Chunk 0: everything about the file the server must not learn. */
export interface AttachmentManifest {
  name: string
  mime: string
  /** Plaintext bytes of the file. */
  size: number
  /** base64url, no padding, of SHA-256 over the **plaintext**. */
  sha256: string
  /** Including this chunk. `1 + ceil(size / CHUNK_BYTES)`. */
  chunkCount: number
}

/** Which `(deployment, conversation, generation)` a chunk is sealed for. */
export interface AttachmentContext {
  protocolVersion: number
  /** This page's own origin, supplied here and never read off the wire (D8). */
  deploymentId: string
  conversationId: string
  keyGeneration: number
}

// ---------------------------------------------------------------------------
// Associated data and nonces
// ---------------------------------------------------------------------------

/**
 * The record associated data, then `lp(attachmentId) ‖ u32(chunkIndex)`.
 *
 * Appended rather than woven in, so the first half is byte-identical to what an event or a snapshot
 * binds (`recordAad`) and a reader can compare the two layouts directly. `seq` is the chunk index,
 * which is what makes the nonce below fall out of the record layout unchanged.
 */
export function attachmentAad(
  ctx: AttachmentContext,
  attachmentId: string,
  chunkIndex: number,
): Uint8Array {
  return new Writer()
    .label(RECORD_AAD_LABEL)
    .u8(ctx.protocolVersion)
    .str(ctx.deploymentId)
    .str(ctx.conversationId)
    .u32(ctx.keyGeneration)
    .u64(BigInt(chunkIndex))
    .str('attachment')
    .str(attachmentId)
    .u32(chunkIndex)
    .finish()
}

/** `u32(5) ‖ u64(chunkIndex)`. */
export function attachmentNonce(chunkIndex: number): Uint8Array {
  return new Writer().u32(recordKindTag('attachment')).u64(BigInt(chunkIndex)).finish()
}

async function aesKey(raw: RecordKey, usage: KeyUsage): Promise<CryptoKey> {
  if (raw.length !== 32) throw new RecordError('a record key must be 32 bytes')
  return subtle().importKey('raw', bs(raw), 'AES-GCM', false, [usage])
}

export async function sealChunk(
  recordKey: RecordKey,
  ctx: AttachmentContext,
  attachmentId: string,
  chunkIndex: number,
  plaintext: Uint8Array,
): Promise<Uint8Array> {
  const key = await aesKey(recordKey, 'encrypt')
  return new Uint8Array(
    await subtle().encrypt(
      {
        name: 'AES-GCM',
        iv: bs(attachmentNonce(chunkIndex)),
        additionalData: bs(attachmentAad(ctx, attachmentId, chunkIndex)),
        tagLength: 128,
      },
      key,
      bs(plaintext),
    ),
  )
}

export async function openChunk(
  recordKey: RecordKey,
  ctx: AttachmentContext,
  attachmentId: string,
  chunkIndex: number,
  ciphertext: Uint8Array,
): Promise<Uint8Array> {
  if (ciphertext.length < TAG_LEN) throw new RecordError('attachment chunk opening failed')
  const key = await aesKey(recordKey, 'decrypt')
  try {
    return new Uint8Array(
      await subtle().decrypt(
        {
          name: 'AES-GCM',
          iv: bs(attachmentNonce(chunkIndex)),
          additionalData: bs(attachmentAad(ctx, attachmentId, chunkIndex)),
          tagLength: 128,
        },
        key,
        bs(ciphertext),
      ),
    )
  } catch {
    throw new RecordError('attachment chunk opening failed')
  }
}

// ---------------------------------------------------------------------------
// The object
// ---------------------------------------------------------------------------

/** What a sealed object is, and what the command that announces it has to carry. */
export interface SealedAttachment {
  object: Uint8Array
  chunkCount: number
  sizeBytes: number
  /** base64url SHA-256 over the **ciphertext**. The app re-computes it over what it downloads. */
  sha256OfCiphertext: string
}

/**
 * Seals a file into the object's bytes.
 *
 * `size`, `sha256` and `chunkCount` are computed here rather than taken, exactly as the app's
 * `seal_object` does: a manifest that could disagree with its own file would be a manifest not worth
 * checking, and checking it is what catches a spliced object (every chunk authentic, the *set* not
 * one that was ever sealed together).
 */
export async function sealAttachment(
  recordKey: RecordKey,
  ctx: AttachmentContext,
  attachmentId: string,
  meta: { name: string; mime: string },
  plaintext: Uint8Array,
): Promise<SealedAttachment> {
  if (plaintext.length > MAX_FILE_BYTES) {
    throw new RecordError(`an attachment may be at most ${MAX_FILE_BYTES} bytes`)
  }
  const manifest: AttachmentManifest = {
    name: meta.name,
    mime: meta.mime,
    size: plaintext.length,
    sha256: await sha256Base64Url(plaintext),
    chunkCount: 1 + Math.ceil(plaintext.length / CHUNK_BYTES),
  }
  const manifestBytes = new TextEncoder().encode(JSON.stringify(manifest))
  if (manifestBytes.length > MAX_MANIFEST_BYTES) {
    throw new RecordError('the attachment manifest is too long')
  }

  const parts: Uint8Array[] = [await sealChunk(recordKey, ctx, attachmentId, 0, manifestBytes)]
  for (let index = 1; index < manifest.chunkCount; index++) {
    const start = (index - 1) * CHUNK_BYTES
    const slice = plaintext.subarray(start, Math.min(start + CHUNK_BYTES, plaintext.length))
    parts.push(await sealChunk(recordKey, ctx, attachmentId, index, slice))
  }

  const total = parts.reduce((sum, part) => sum + LEN_PREFIX + part.length, 0)
  const object = new Uint8Array(total)
  const view = new DataView(object.buffer)
  let at = 0
  for (const part of parts) {
    view.setUint32(at, part.length, false)
    at += LEN_PREFIX
    object.set(part, at)
    at += part.length
  }

  return {
    object,
    chunkCount: manifest.chunkCount,
    sizeBytes: object.length,
    sha256OfCiphertext: await sha256Base64Url(object),
  }
}

/**
 * Walks the length prefixes. Does not open anything, so a malformed *frame* is distinguishable from a
 * wrong key — the first is a corrupt download, the second is a revoked browser.
 */
function split(object: Uint8Array): Uint8Array[] {
  const out: Uint8Array[] = []
  const view = new DataView(object.buffer, object.byteOffset, object.byteLength)
  let at = 0
  while (at < object.length) {
    if (at + LEN_PREFIX > object.length) throw new RecordError('a truncated attachment chunk')
    const len = view.getUint32(at, false)
    at += LEN_PREFIX
    // A length that runs past the end, or one only an attempt to allocate would explain.
    if (len > object.length - at || len > CHUNK_BYTES + MAX_MANIFEST_BYTES + TAG_LEN) {
      throw new RecordError('an attachment chunk length past the end of the object')
    }
    out.push(object.subarray(at, at + len))
    at += len
    if (out.length > MAX_CHUNKS) throw new RecordError('too many attachment chunks')
  }
  return out
}

/**
 * Opens every chunk and reassembles the file.
 *
 * The plaintext is checked against the manifest it came sealed with — size, digest and chunk count —
 * because a manifest that disagrees with its own file is the shape of a spliced object, and the AEAD
 * alone does not catch it.
 */
export async function openAttachment(
  recordKey: RecordKey,
  ctx: AttachmentContext,
  attachmentId: string,
  object: Uint8Array,
): Promise<{ manifest: AttachmentManifest; bytes: Uint8Array }> {
  const chunks = split(object)
  const first = chunks[0]
  if (!first) throw new RecordError('an empty attachment object')

  const manifestBytes = await openChunk(recordKey, ctx, attachmentId, 0, first)
  if (manifestBytes.length > MAX_MANIFEST_BYTES) {
    throw new RecordError('the attachment manifest is too long')
  }
  let manifest: AttachmentManifest
  try {
    manifest = JSON.parse(new TextDecoder().decode(manifestBytes)) as AttachmentManifest
  } catch {
    throw new RecordError('the attachment manifest did not parse')
  }
  if (manifest.chunkCount !== chunks.length) {
    throw new RecordError('the manifest does not describe this object')
  }
  if (!(manifest.size >= 0) || manifest.size > MAX_FILE_BYTES) {
    throw new RecordError('the manifest declares a size past the ceiling')
  }

  const bytes = new Uint8Array(manifest.size)
  let at = 0
  for (let index = 1; index < chunks.length; index++) {
    const sealed = chunks[index]
    if (!sealed) throw new RecordError('a missing attachment chunk')
    const part = await openChunk(recordKey, ctx, attachmentId, index, sealed)
    if (at + part.length > manifest.size) throw new RecordError('the file is longer than declared')
    bytes.set(part, at)
    at += part.length
  }
  if (at !== manifest.size || (await sha256Base64Url(bytes)) !== manifest.sha256) {
    throw new RecordError('the file does not hash to what the manifest declared')
  }
  return { manifest, bytes }
}

// ---------------------------------------------------------------------------
// The presign route and the bucket
// ---------------------------------------------------------------------------

export type PresignDirection = 'put' | 'get'

/** `POST /api/agent/relay/conversations/:id/attachments/presign` — the request. */
export interface AttachmentPresignRequest {
  attachmentId: string
  direction: PresignDirection
  /** `put` only. **Ciphertext** bytes. */
  sizeBytes?: number
  /** `put` only, and required there: the app compares it with what it downloads. */
  sha256OfCiphertext?: string
}

/** …and the answer. No name and no media type, in either direction. */
export interface AttachmentPresign {
  attachmentId: string
  direction: PresignDirection
  method: 'PUT' | 'GET'
  url: string
  sizeBytes: number
  expiresInSeconds: number
}

/**
 * Sends the sealed bytes straight to the object store.
 *
 * A bare `fetch` rather than the tracker client: the URL is a presigned S3 capability, and sending
 * the app's `Authorization` header to a third-party host is how a credential leaks. Nothing but the
 * ciphertext is in the body.
 */
export async function uploadSealed(url: string, object: Uint8Array): Promise<void> {
  const response = await fetch(url, {
    method: 'PUT',
    headers: { 'content-type': 'application/octet-stream' },
    body: bs(object),
  })
  if (!response.ok) {
    // The body is not read: an error page from an object store quotes the URL, and the URL carries a
    // signature (design §7.1 — nothing about a request in a log).
    throw new RecordError(`the attachment upload was refused (HTTP ${response.status})`)
  }
}

/** The same, downward. The ceiling is re-checked because the answer is a stranger's bytes. */
export async function downloadSealed(url: string): Promise<Uint8Array> {
  const response = await fetch(url, { method: 'GET' })
  if (!response.ok) {
    throw new RecordError(`the attachment download was refused (HTTP ${response.status})`)
  }
  const buffer = await response.arrayBuffer()
  if (buffer.byteLength > MAX_OBJECT_BYTES) {
    throw new RecordError('the attachment object is past the ceiling')
  }
  return new Uint8Array(buffer)
}

// ---------------------------------------------------------------------------
// Previews, rendered here
// ---------------------------------------------------------------------------

/** Most of a text file a preview shows. The app's `MAX_PREVIEW_BYTES`. */
export const MAX_PREVIEW_BYTES = 64 * 1024

/**
 * What the composer can show for an attachment it has opened: a data URL, a text excerpt, or null.
 *
 * **Rendered here and never round-tripped.** The app's `attachment.preview` would answer the same
 * three shapes, but asking it would mean sending the file back through the relay to have someone
 * else look at it — and this browser already holds the plaintext, having just decrypted it. The one
 * that matters is the negative: no plaintext goes back out (design §7.1).
 */
export function renderPreview(manifest: AttachmentManifest, bytes: Uint8Array): string | null {
  if (isText(manifest.mime)) {
    const kept = bytes.subarray(0, Math.min(bytes.length, MAX_PREVIEW_BYTES))
    return new TextDecoder(undefined, { fatal: false }).decode(kept)
  }
  if (manifest.mime.startsWith('image/')) {
    // The same ceiling the app applies, for the same reason: a chip is not worth a megabyte of
    // base64 in the DOM. `image/svg+xml` is excluded — a data URL of one is script the page would
    // run if it ever reached an `<object>` rather than an `<img>`.
    if (manifest.mime === 'image/svg+xml' || bytes.length > MAX_PREVIEW_BYTES) return null
    return `data:${manifest.mime};base64,${encodeBase64(bytes)}`
  }
  return null
}

function isText(mime: string): boolean {
  return (
    mime.startsWith('text/') ||
    mime === 'application/json' ||
    mime === 'application/xml' ||
    mime === 'application/javascript' ||
    mime === 'application/x-sh'
  )
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/** Bytes to base64url with no padding — the encoding every field of the contract uses. */
export function encodeBase64Url(bytes: Uint8Array): string {
  return encodeBase64(bytes).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '')
}

function encodeBase64(bytes: Uint8Array): string {
  let binary = ''
  // Chunked: `String.fromCharCode(...bytes)` blows the argument limit on anything sizeable, and
  // "anything sizeable" is the ordinary case for an attachment.
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000))
  }
  return btoa(binary)
}

/** Standard base64 (what a drop handler produces) to bytes. */
export function decodeBase64(data: string): Uint8Array {
  const binary = atob(data)
  const out = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i)
  return out
}

/** SHA-256, base64url. WebCrypto, so the two sides cannot disagree about what a digest is. */
export async function sha256Base64Url(bytes: Uint8Array): Promise<string> {
  const digest = await subtle().digest('SHA-256', bs(bytes))
  return encodeBase64Url(new Uint8Array(digest))
}

/** A media type from a file name, for a drop that did not carry one. */
export function guessMime(name: string): string {
  const ext = name.split('.').pop()?.toLowerCase() ?? ''
  const table: Record<string, string> = {
    png: 'image/png',
    jpg: 'image/jpeg',
    jpeg: 'image/jpeg',
    gif: 'image/gif',
    webp: 'image/webp',
    bmp: 'image/bmp',
    svg: 'image/svg+xml',
    pdf: 'application/pdf',
    json: 'application/json',
    md: 'text/markdown',
    txt: 'text/plain',
    log: 'text/plain',
    csv: 'text/plain',
  }
  return table[ext] ?? 'application/octet-stream'
}
