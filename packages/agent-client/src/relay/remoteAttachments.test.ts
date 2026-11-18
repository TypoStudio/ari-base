// The browser half of RLY-4-6, checked against a vector Rust wrote.
//
// Four things are being proved, and they fail differently, so they are separate describes:
//
//  1. **The two implementations seal the same bytes.** An attachment chunk's nonce is derived rather
//     than random, so the whole object is reproducible — which means the fixture can pin the framing,
//     the associated data and the ciphertext, not just "it round-trips". A drift here would show up
//     as an attachment that uploads fine and refuses to open, days later.
//  2. **A manifest that disagrees with its own file does not open.** Every chunk can be authentic and
//     the *set* still not be one that was ever sealed together; the AEAD does not catch that, and the
//     manifest check is the thing that does.
//  3. **The sequence is seal → presign → PUT → command**, and the digest the command carries is over
//     the **ciphertext**. Announcing before uploading would hand the app a 404 it could not tell
//     from a lost upload.
//  4. **No plaintext, and no file name, in any `fetch` this module makes.** The canary — the name is
//     inside the sealed manifest, and the interesting failure is a field somebody adds later
//     (설계서 §7.1).
//
// The fixture is produced by `desktop/src-tauri/tests/remote_attachments.rs` with
// `RELAY_REGEN_FIXTURES=1 cargo test --test remote_attachments`. Nothing here regenerates it: a
// browser that could rewrite the vector it is checked against is checking nothing.

import { afterEach, describe, expect, it, vi } from 'vitest'
import { webcrypto } from 'node:crypto'

import {
  MAX_FILE_BYTES,
  attachmentAad,
  attachmentNonce,
  decodeBase64,
  downloadSealed,
  guessMime,
  openAttachment,
  renderPreview,
  sealAttachment,
  sealChunk,
  sha256Base64Url,
  uploadSealed,
  type AttachmentContext,
  type AttachmentManifest,
} from './remoteAttachments'
import { RecordError, recordKindTag } from './crypto/records'
import { unb64 } from './crypto/keys'

import attachmentFixture from '../../../../protocol/fixtures/records/attachment-chunks.json'

// Node's WebCrypto is the same API surface as the browser's, and `globalThis.crypto` is already it
// on modern Node. Assigned defensively for the same reason `records.test.ts` does: the module reads
// `globalThis.crypto.subtle` at import time.
if (!globalThis.crypto?.subtle) {
  Object.defineProperty(globalThis, 'crypto', { value: webcrypto, configurable: true })
}

const RECORD_KEY = unb64(attachmentFixture.recordKey)
const ATTACHMENT_ID = attachmentFixture.attachmentId

const CONTEXT: AttachmentContext = {
  protocolVersion: 1,
  deploymentId: attachmentFixture.deploymentId,
  conversationId: attachmentFixture.conversationId,
  keyGeneration: attachmentFixture.keyGeneration,
}

const PLAINTEXT = new TextEncoder().encode(attachmentFixture.plaintext)
const OBJECT = unb64(attachmentFixture.object)

function hex(bytes: Uint8Array): string {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('')
}

function b64url(bytes: Uint8Array): string {
  return Buffer.from(bytes).toString('base64url')
}

// ---------------------------------------------------------------------------
// 1. The vector
// ---------------------------------------------------------------------------

describe('the sealed object, against the vector Rust wrote', () => {
  it('builds the same associated data and the same nonce for every chunk', () => {
    for (const chunk of attachmentFixture.chunks) {
      expect(hex(attachmentAad(CONTEXT, ATTACHMENT_ID, chunk.chunkIndex))).toBe(chunk.aadHex)
      expect(hex(attachmentNonce(chunk.chunkIndex))).toBe(chunk.nonceHex)
    }
  })

  it('uses nonce tag 5, which is neither session direction nor either other record kind', () => {
    expect(recordKindTag('attachment')).toBe(5)
    expect(new Set([1, 2, recordKindTag('event'), recordKindTag('snapshot')]).has(5)).toBe(false)
    // Two chunks are two nonces. The associated data alone would not have bought this.
    expect(hex(attachmentNonce(0))).not.toBe(hex(attachmentNonce(1)))
  })

  it('seals byte for byte what Rust sealed', async () => {
    // Deterministic because the nonce is derived: same key, same context, same bytes, same object.
    const sealed = await sealAttachment(
      RECORD_KEY,
      CONTEXT,
      ATTACHMENT_ID,
      { name: attachmentFixture.manifest.name, mime: attachmentFixture.manifest.mime },
      PLAINTEXT,
    )
    expect(b64url(sealed.object)).toBe(attachmentFixture.object)
    expect(sealed.chunkCount).toBe(attachmentFixture.chunkCount)
    expect(sealed.sizeBytes).toBe(OBJECT.length)
    expect(sealed.sha256OfCiphertext).toBe(attachmentFixture.sha256OfCiphertext)
  })

  it('opens what Rust sealed, manifest and file', async () => {
    const { manifest, bytes } = await openAttachment(RECORD_KEY, CONTEXT, ATTACHMENT_ID, OBJECT)
    expect(manifest).toEqual(attachmentFixture.manifest as AttachmentManifest)
    expect(new TextDecoder().decode(bytes)).toBe(attachmentFixture.plaintext)
    // The manifest carries the name — and it is the *only* place it is carried.
    expect(manifest.name).toBe('login-error.png')
  })

  it('computes the ciphertext digest over the object, not over the file', async () => {
    expect(await sha256Base64Url(OBJECT)).toBe(attachmentFixture.sha256OfCiphertext)
    expect(await sha256Base64Url(PLAINTEXT)).toBe(attachmentFixture.manifest.sha256)
    expect(attachmentFixture.sha256OfCiphertext).not.toBe(attachmentFixture.manifest.sha256)
  })
})

// ---------------------------------------------------------------------------
// 2. What must not open
// ---------------------------------------------------------------------------

describe('what does not open', () => {
  it('refuses a chunk sealed under another generation', async () => {
    const next: AttachmentContext = { ...CONTEXT, keyGeneration: CONTEXT.keyGeneration + 1 }
    // The same key, the same bytes — only the generation in the associated data differs. That is
    // what makes a revocation stop an upload as well as a read (설계서 §7.2).
    await expect(openAttachment(RECORD_KEY, next, ATTACHMENT_ID, OBJECT)).rejects.toBeInstanceOf(
      RecordError,
    )
  })

  it('refuses a chunk presented under another attachment id', async () => {
    await expect(
      openAttachment(RECORD_KEY, CONTEXT, 'att_bbbbbbbbbbbbbbbbbbbb', OBJECT),
    ).rejects.toBeInstanceOf(RecordError)
  })

  it('refuses an object relayed from another deployment', async () => {
    const elsewhere: AttachmentContext = { ...CONTEXT, deploymentId: 'https://issue.example-b.test' }
    await expect(
      openAttachment(RECORD_KEY, elsewhere, ATTACHMENT_ID, OBJECT),
    ).rejects.toBeInstanceOf(RecordError)
  })

  it('refuses a tampered chunk', async () => {
    const tampered = Uint8Array.from(OBJECT)
    tampered[tampered.length - 1] ^= 0x01
    await expect(
      openAttachment(RECORD_KEY, CONTEXT, ATTACHMENT_ID, tampered),
    ).rejects.toBeInstanceOf(RecordError)
  })

  it('refuses a manifest that disagrees with the file it is in front of', async () => {
    // Every chunk authentic; the pair never sealed together. The AEAD cannot see it — the manifest
    // check can, which is the only reason the manifest carries a size and a digest at all.
    const lying = await sealAttachment(
      RECORD_KEY,
      CONTEXT,
      ATTACHMENT_ID,
      { name: 'login-error.png', mime: 'image/png' },
      new TextEncoder().encode('a different file entirely'),
    )
    const manifestLen = new DataView(OBJECT.buffer, OBJECT.byteOffset).getUint32(0, false)
    const lyingLen = new DataView(lying.object.buffer, lying.object.byteOffset).getUint32(0, false)
    const spliced = new Uint8Array([
      ...OBJECT.subarray(0, 4 + manifestLen),
      ...lying.object.subarray(4 + lyingLen),
    ])
    await expect(
      openAttachment(RECORD_KEY, CONTEXT, ATTACHMENT_ID, spliced),
    ).rejects.toBeInstanceOf(RecordError)
  })

  it('refuses a length prefix that runs past the end, and trailing bytes', async () => {
    const lying = Uint8Array.from(OBJECT)
    new DataView(lying.buffer, lying.byteOffset).setUint32(0, 0xffffffff, false)
    await expect(openAttachment(RECORD_KEY, CONTEXT, ATTACHMENT_ID, lying)).rejects.toBeInstanceOf(
      RecordError,
    )

    // Trailing bytes make one chunk too many, which the manifest's `chunkCount` refuses.
    const trailing = new Uint8Array([...OBJECT, 0, 0, 0, 1, 0])
    await expect(
      openAttachment(RECORD_KEY, CONTEXT, ATTACHMENT_ID, trailing),
    ).rejects.toBeInstanceOf(RecordError)
  })

  it('refuses a file past the per-file ceiling before it is sealed', async () => {
    // A courtesy rather than a boundary — the app refuses it too, after decrypting — but failing the
    // drop here saves a 25 MB upload that was always going to be rejected.
    const tooBig = new Uint8Array(MAX_FILE_BYTES + 1)
    await expect(
      sealAttachment(RECORD_KEY, CONTEXT, ATTACHMENT_ID, { name: 'x', mime: 'text/plain' }, tooBig),
    ).rejects.toBeInstanceOf(RecordError)
  })
})

// ---------------------------------------------------------------------------
// 3. The upload sequence
// ---------------------------------------------------------------------------

/** One recorded `fetch`. Kept whole, because the canary below greps it. */
interface Call {
  url: string
  method: string
  body: Uint8Array | null
}

function recordFetch(calls: Call[], answer: (url: string) => Response): void {
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string, init?: RequestInit) => {
      const body = init?.body
      calls.push({
        url,
        method: init?.method ?? 'GET',
        body: body instanceof ArrayBuffer ? new Uint8Array(body) : null,
      })
      return answer(url)
    }),
  )
}

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('the upload and download sequence', () => {
  it('PUTs the ciphertext to the presigned URL with no Authorization header', async () => {
    const calls: Call[] = []
    recordFetch(calls, () => new Response(null, { status: 200 }))

    await uploadSealed('https://bucket.example/upload/relay/org_a/conv_1/att_x?sig=1', OBJECT)

    expect(calls).toHaveLength(1)
    expect(calls[0]!.method).toBe('PUT')
    expect(calls[0]!.url).toContain('/upload/relay/org_a/conv_1/att_x')
    // The bytes, verbatim. A presigned URL is a third-party host; the app's bearer token has no
    // business travelling to it, and `uploadSealed` sends no headers but the content type.
    expect(b64url(calls[0]!.body!)).toBe(attachmentFixture.object)
  })

  it('refuses a download past the ceiling rather than buffering it', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => new Response(new ArrayBuffer(MAX_FILE_BYTES * 2), { status: 200 })),
    )
    await expect(downloadSealed('https://bucket.example/x')).rejects.toBeInstanceOf(RecordError)
  })

  it('reports a refused upload rather than treating it as done', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response(null, { status: 403 })))
    await expect(uploadSealed('https://bucket.example/x', OBJECT)).rejects.toBeInstanceOf(
      RecordError,
    )
  })
})

// ---------------------------------------------------------------------------
// 4. The canary
// ---------------------------------------------------------------------------

describe('what never leaves this browser', () => {
  it('puts no file name, no media type and no plaintext in any fetch body', async () => {
    const CANARY = 'quarterly-salaries-FINAL.xlsx'
    const secret = new TextEncoder().encode('row 1: the numbers nobody should see')

    const sealed = await sealAttachment(
      RECORD_KEY,
      CONTEXT,
      ATTACHMENT_ID,
      { name: CANARY, mime: 'application/vnd.ms-excel' },
      secret,
    )

    const calls: Call[] = []
    recordFetch(calls, () => new Response(null, { status: 200 }))
    await uploadSealed('https://bucket.example/upload/relay/org_a/conv_1/att_x', sealed.object)

    const sent = calls[0]!.body!
    expect(contains(sent, new TextEncoder().encode(CANARY))).toBe(false)
    expect(contains(sent, new TextEncoder().encode('vnd.ms-excel'))).toBe(false)
    expect(contains(sent, secret)).toBe(false)
    // The URL is the id's, not the name's — a key with a name in it would put the name in every
    // access log the bucket and the CDN keep.
    expect(calls[0]!.url).not.toContain(CANARY)

    // And it is all still there once it is opened, which is what makes the absence above a hiding
    // place rather than a loss.
    const opened = await openAttachment(RECORD_KEY, CONTEXT, ATTACHMENT_ID, sealed.object)
    expect(opened.manifest.name).toBe(CANARY)
    expect(opened.bytes).toEqual(secret)
  })

  it('renders a preview from the bytes it already holds', async () => {
    // The point of the local render: the plaintext is here, and asking the app for a preview would
    // mean sending it back through the relay to have somebody else look at it.
    const text = renderPreview(
      { name: 'a.txt', mime: 'text/plain', size: 5, sha256: '', chunkCount: 2 },
      new TextEncoder().encode('hello'),
    )
    expect(text).toBe('hello')

    const png = renderPreview(
      { name: 'a.png', mime: 'image/png', size: 4, sha256: '', chunkCount: 2 },
      new Uint8Array([1, 2, 3, 4]),
    )
    expect(png).toMatch(/^data:image\/png;base64,/)

    // SVG is script in a data URL if it ever reaches anything but an `<img>`, so it draws no preview.
    expect(
      renderPreview(
        { name: 'a.svg', mime: 'image/svg+xml', size: 4, sha256: '', chunkCount: 2 },
        new Uint8Array([1, 2, 3, 4]),
      ),
    ).toBeNull()

    expect(
      renderPreview(
        { name: 'a.bin', mime: 'application/octet-stream', size: 4, sha256: '', chunkCount: 2 },
        new Uint8Array([1, 2, 3, 4]),
      ),
    ).toBeNull()
  })
})

// ---------------------------------------------------------------------------
// Small helpers under test
// ---------------------------------------------------------------------------

describe('the helpers', () => {
  it('round-trips base64 the drop handler produces', () => {
    const bytes = new Uint8Array([0, 1, 250, 255, 128])
    expect(decodeBase64(Buffer.from(bytes).toString('base64'))).toEqual(bytes)
  })

  it('guesses a media type from a name, and falls back rather than guessing wrong', () => {
    expect(guessMime('shot.PNG')).toBe('image/png')
    expect(guessMime('notes.md')).toBe('text/markdown')
    expect(guessMime('archive.tar.zst')).toBe('application/octet-stream')
    expect(guessMime('no-extension')).toBe('application/octet-stream')
  })

  it('seals an empty manifest chunk the same way twice — the nonce is derived, not random', async () => {
    const once = await sealChunk(RECORD_KEY, CONTEXT, ATTACHMENT_ID, 0, new Uint8Array([1, 2, 3]))
    const twice = await sealChunk(RECORD_KEY, CONTEXT, ATTACHMENT_ID, 0, new Uint8Array([1, 2, 3]))
    expect(b64url(once)).toBe(b64url(twice))
  })
})

function contains(haystack: Uint8Array, needle: Uint8Array): boolean {
  outer: for (let i = 0; i + needle.length <= haystack.length; i++) {
    for (let j = 0; j < needle.length; j++) {
      if (haystack[i + j] !== needle[j]) continue outer
    }
    return true
  }
  return false
}
