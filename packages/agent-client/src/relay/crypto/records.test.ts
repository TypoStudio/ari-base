// The browser half of RLY-4-4, checked against vectors Rust wrote.
//
// Two things are being proved, and they fail differently, so they are separate describes:
//
//  1. **The SAS is the same number on both sides.** That is the whole of condition C3 — a code the
//     two ends derive independently is only a channel-binding check if they derive it identically.
//     A drift here would not break anything visibly; it would make every pairing look like an
//     attack, and users would learn to approve through the mismatch.
//  2. **A key envelope opens, and a tampered one does not.** The browser is the recipient design
//     §7.2 asks to verify ("앱은 키 전달·브라우저 승인 범위를 서명 등으로 인증하고 수신자가
//     검증한다"), so the negative cases carry as much weight as the positive one.
//
// The fixtures are produced by `desktop/src-tauri/tests/record_keys.rs` with
// `RELAY_REGEN_FIXTURES=1 cargo test --test record_keys`. Nothing here regenerates them: a browser
// that could rewrite the vector it is checked against is checking nothing.

import { describe, expect, it } from 'vitest'
import { webcrypto } from 'node:crypto'

import {
  RecordError,
  agreementClaimPayload,
  claimAgreementKey,
  deriveRecordCommandKey,
  deriveRecordCommandKeys,
  keyFingerprint,
  openRecordEvent,
  recordKindTag,
  recordNonce,
  sasCode,
  sealRecord,
  unwrapRecordKey,
  type KeyEnvelope,
  type RecipientBinding,
  type RecordHeader,
} from './records'
import { b64, importSignKey, importVerifyKey, unb64, type PrivateJwk, type PublicJwk } from './keys'
import { bs } from './wire'
import { PROTOCOL_VERSION } from './index'

import sasBaseline from '../../../../../protocol/fixtures/sas/sas-baseline.json'
import sasSubstituted from '../../../../../protocol/fixtures/sas/sas-substituted-browser-key.json'
import sasOtherDeployment from '../../../../../protocol/fixtures/sas/sas-other-deployment.json'
import keyEnvelopeFixture from '../../../../../protocol/fixtures/records/key-envelope.json'
import sealedRecordsFixture from '../../../../../protocol/fixtures/records/sealed-records.json'

const subtle = webcrypto.subtle as SubtleCrypto

/** The fixture's browser agreement key, imported as the non-extractable pair production would hold. */
async function agreementKeys(jwk: PrivateJwk): Promise<CryptoKeyPair> {
  const privateKey = await subtle.importKey(
    'jwk',
    { ...jwk, key_ops: ['deriveBits'] },
    { name: 'ECDH', namedCurve: 'P-256' },
    false,
    ['deriveBits'],
  )
  const publicKey = await subtle.importKey(
    'jwk',
    { kty: jwk.kty, crv: jwk.crv, x: jwk.x, y: jwk.y },
    { name: 'ECDH', namedCurve: 'P-256' },
    true,
    [],
  )
  return { privateKey, publicKey }
}

function envelopeOf(): KeyEnvelope {
  return JSON.parse(JSON.stringify(keyEnvelopeFixture.envelope)) as KeyEnvelope
}

async function binding(overrides: Partial<RecipientBinding> = {}): Promise<RecipientBinding> {
  return {
    deploymentId: keyEnvelopeFixture.deploymentId,
    browserKeyId: keyEnvelopeFixture.browserKeyId,
    agreementKeys: await agreementKeys(
      keyEnvelopeFixture.browserAgreementPrivateJwk as PrivateJwk,
    ),
    appIdentityPublicJwk: keyEnvelopeFixture.appIdentityPublicJwk as PublicJwk,
    ...overrides,
  }
}

function headerOf(which: 'event' | 'snapshot'): RecordHeader {
  const raw = sealedRecordsFixture[which].header
  return {
    protocolVersion: raw.protocolVersion,
    deploymentId: raw.deploymentId,
    conversationId: raw.conversationId,
    keyGeneration: raw.keyGeneration,
    seq: BigInt(raw.seq),
    kind: raw.kind as 'event' | 'snapshot',
  }
}

function hex(bytes: Uint8Array): string {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('')
}

describe('the confirmation code (C3)', () => {
  it('computes the same six digits Rust computed, for every vector', async () => {
    for (const vector of [sasBaseline, sasSubstituted, sasOtherDeployment]) {
      const code = await sasCode(
        vector.deploymentId,
        vector.pairingId,
        vector.browserPublicJwk as PublicJwk,
        vector.devicePublicJwk as PublicJwk,
      )
      expect(code, vector.label).toBe(vector.confirmCode)
      expect(code).toMatch(/^\d{6}$/)
    }
  })

  it('changes when the deployment server substitutes the browser key', async () => {
    // The case design §7.2 is about. The app derives its code from the key the server handed it; this
    // browser derives its code from the key it actually holds. If a relay swapped one, the two numbers
    // differ and the user is the one who refuses.
    expect(sasSubstituted.confirmCode).not.toBe(sasBaseline.confirmCode)
    expect(sasBaseline.pairingId).toBe(sasSubstituted.pairingId)
    expect(sasBaseline.devicePublicJwk).toEqual(sasSubstituted.devicePublicJwk)

    const asIfSubstituted = await sasCode(
      sasBaseline.deploymentId,
      sasBaseline.pairingId,
      sasSubstituted.browserPublicJwk as PublicJwk,
      sasBaseline.devicePublicJwk as PublicJwk,
    )
    expect(asIfSubstituted).not.toBe(sasBaseline.confirmCode)
  })

  it('does not carry across deployments, and does not treat the two key slots as interchangeable', async () => {
    // D8: one server's code must not be reusable on another.
    expect(sasOtherDeployment.confirmCode).not.toBe(sasBaseline.confirmCode)

    // Browser first, device second. If the slots were swappable, a machine could show a code derived
    // from its own key in the browser slot and match a browser doing the mirror image.
    const swapped = await sasCode(
      sasBaseline.deploymentId,
      sasBaseline.pairingId,
      sasBaseline.devicePublicJwk as PublicJwk,
      sasBaseline.browserPublicJwk as PublicJwk,
    )
    expect(swapped).not.toBe(sasBaseline.confirmCode)
  })

  it('fingerprints both keys the way the native window does', async () => {
    expect(await keyFingerprint(sasBaseline.browserPublicJwk as PublicJwk)).toBe(
      sasBaseline.browserFingerprint,
    )
    expect(await keyFingerprint(sasBaseline.devicePublicJwk as PublicJwk)).toBe(
      sasBaseline.deviceFingerprint,
    )
    expect(sasBaseline.browserFingerprint).toHaveLength(8)
    expect(sasBaseline.browserFingerprint).not.toBe(sasBaseline.deviceFingerprint)
  })
})

describe('key envelopes (C4)', () => {
  it('unwraps the record key the app wrapped for this browser', async () => {
    const key = await unwrapRecordKey(envelopeOf(), await binding(), PROTOCOL_VERSION)
    expect(b64(key)).toBe(keyEnvelopeFixture.recordKey)
    expect(key).toHaveLength(32)
  })

  it('refuses an envelope this app did not sign', async () => {
    // A relay is the party delivering envelopes, so "it arrived" is not evidence of anything. The
    // signature is checked before the wrap key is derived.
    const stranger = await subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, true, [
      'sign',
      'verify',
    ])
    const strangerJwk = await subtle.exportKey('jwk', (stranger as CryptoKeyPair).publicKey)
    await expect(
      unwrapRecordKey(
        envelopeOf(),
        await binding({
          appIdentityPublicJwk: { kty: 'EC', crv: 'P-256', x: strangerJwk.x!, y: strangerJwk.y! },
        }),
        PROTOCOL_VERSION,
      ),
    ).rejects.toThrow(RecordError)
  })

  it('refuses a tampered envelope, field by field', async () => {
    const mutations: [string, (e: KeyEnvelope) => void][] = [
      ['conversation', (e) => (e.conversationId = 'conv_2')],
      ['generation', (e) => (e.keyGeneration = e.keyGeneration + 1)],
      ['protocol version', (e) => (e.protocolVersion = e.protocolVersion + 1)],
      ['recipient', (e) => (e.browserKeyId = 'brw_someone_else_____a')],
      [
        'ciphertext',
        (e) => {
          const raw = unb64(e.ciphertext)
          raw[0] ^= 1
          e.ciphertext = b64(raw)
        },
      ],
      [
        'nonce',
        (e) => {
          const raw = unb64(e.nonce)
          raw[0] ^= 1
          e.nonce = b64(raw)
        },
      ],
      [
        'signature',
        (e) => {
          const raw = unb64(e.signature)
          raw[0] ^= 1
          e.signature = b64(raw)
        },
      ],
      ['nonce length', (e) => (e.nonce = b64(new Uint8Array(11)))],
      ['signature length', (e) => (e.signature = b64(new Uint8Array(32)))],
    ]

    for (const [name, mutate] of mutations) {
      const broken = envelopeOf()
      mutate(broken)
      await expect(
        unwrapRecordKey(broken, await binding(), PROTOCOL_VERSION),
        `a changed ${name} was accepted`,
      ).rejects.toThrow(RecordError)
    }
  })

  it('refuses an envelope relayed from another deployment or wrapped to another browser key', async () => {
    // Neither value is on the wire: the browser supplies both, so a relay cannot pick them (D8).
    await expect(
      unwrapRecordKey(
        envelopeOf(),
        await binding({ deploymentId: 'https://issue.example-b.test' }),
        PROTOCOL_VERSION,
      ),
    ).rejects.toThrow(RecordError)

    const otherAgreement = (await subtle.generateKey({ name: 'ECDH', namedCurve: 'P-256' }, true, [
      'deriveBits',
    ])) as CryptoKeyPair
    await expect(
      unwrapRecordKey(envelopeOf(), await binding({ agreementKeys: otherAgreement }), PROTOCOL_VERSION),
    ).rejects.toThrow(RecordError)
  })
})

describe('records', () => {
  it('opens the event and the snapshot Rust sealed, with the unwrapped key', async () => {
    const key = await unwrapRecordKey(envelopeOf(), await binding(), PROTOCOL_VERSION)
    for (const which of ['event', 'snapshot'] as const) {
      const header = headerOf(which)
      const opened = await openRecordEvent(
        key,
        header.keyGeneration,
        header,
        sealedRecordsFixture[which].ciphertext,
      )
      expect(new TextDecoder().decode(opened), which).toBe(sealedRecordsFixture[which].plaintext)
    }
  })

  it('builds the same associated data and the same nonce as Rust', async () => {
    // Byte-level, not behavioural: a difference here would show up as an unexplainable tag failure
    // somewhere else entirely.
    const { recordAad } = await import('./records')
    for (const which of ['event', 'snapshot'] as const) {
      const header = headerOf(which)
      expect(hex(recordAad(header)), `${which} aad`).toBe(sealedRecordsFixture[which].aadHex)
      expect(hex(recordNonce(header)), `${which} nonce`).toBe(sealedRecordsFixture[which].nonceHex)
    }
  })

  it('gives an event and a snapshot at one seq two different nonces', async () => {
    // If the kind only lived in the associated data, these two would share a nonce under one key —
    // and AAD does not separate nonces. 1 and 2 belong to the session directions.
    const event = headerOf('event')
    const snapshot = headerOf('snapshot')
    expect(event.seq).toBe(snapshot.seq)
    expect(hex(recordNonce(event))).not.toBe(hex(recordNonce(snapshot)))
    expect(recordKindTag('event')).toBe(3)
    expect(recordKindTag('snapshot')).toBe(4)
  })

  it('refuses a record from a generation this key was not unwrapped for', async () => {
    // What a revoked browser hits: it holds the key it was granted, and the app has moved on.
    const key = await unwrapRecordKey(envelopeOf(), await binding(), PROTOCOL_VERSION)
    const header = headerOf('event')
    await expect(
      openRecordEvent(key, header.keyGeneration + 1, header, sealedRecordsFixture.event.ciphertext),
    ).rejects.toThrow(/key generation/)

    // And a key from another generation does not open it either, even with a matching header.
    const other = unb64(sealedRecordsFixture.recordKey)
    other[0] ^= 0xff
    await expect(
      openRecordEvent(other, header.keyGeneration, header, sealedRecordsFixture.event.ciphertext),
    ).rejects.toThrow(RecordError)
  })

  it('round-trips a record it sealed itself', async () => {
    const key = unb64(sealedRecordsFixture.recordKey)
    const header = headerOf('event')
    const sealed = await sealRecord(key, header, new TextEncoder().encode('mine'))
    expect(new TextDecoder().decode(await openRecordEvent(key, header.keyGeneration, header, b64(sealed)))).toBe(
      'mine',
    )
    // And the fixture's own ciphertext is what this implementation would have produced.
    expect(b64(sealed)).not.toBe(sealedRecordsFixture.event.ciphertext) // different plaintext
    const same = await sealRecord(
      key,
      header,
      new TextEncoder().encode(sealedRecordsFixture.event.plaintext),
    )
    expect(b64(same)).toBe(sealedRecordsFixture.event.ciphertext)
  })
})

describe('command keys for the relayed path', () => {
  it('derives the same pair Rust derived', async () => {
    const key = unb64(sealedRecordsFixture.recordKey)
    const ctx = {
      deploymentId: sealedRecordsFixture.deploymentId,
      conversationId: headerOf('event').conversationId,
      keyGeneration: headerOf('event').keyGeneration,
    }
    const keys = await deriveRecordCommandKeys(key, ctx)
    expect(b64(keys.deviceToBrowser)).toBe(sealedRecordsFixture.commandKeys.deviceToBrowser)
    expect(b64(keys.browserToDevice)).toBe(sealedRecordsFixture.commandKeys.browserToDevice)

    // The default direction is the one a browser seals with.
    expect(b64(await deriveRecordCommandKey(key, ctx))).toBe(
      sealedRecordsFixture.commandKeys.browserToDevice,
    )
  })

  it('is not the record key, and rotates with the generation', async () => {
    const key = unb64(sealedRecordsFixture.recordKey)
    const ctx = {
      deploymentId: sealedRecordsFixture.deploymentId,
      conversationId: 'conv_1',
      keyGeneration: 3,
    }
    const base = await deriveRecordCommandKey(key, ctx)
    expect(b64(base)).not.toBe(b64(key))
    // A rotation changes the record key *and* the command key, so a revoked browser loses sending
    // as well as reading.
    expect(b64(await deriveRecordCommandKey(key, { ...ctx, keyGeneration: 4 }))).not.toBe(b64(base))
    expect(b64(await deriveRecordCommandKey(key, { ...ctx, conversationId: 'conv_2' }))).not.toBe(
      b64(base),
    )
    expect(
      b64(await deriveRecordCommandKey(key, { ...ctx, deploymentId: 'https://issue.example-b.test' })),
    ).not.toBe(b64(base))
  })
})

describe('the record agreement claim', () => {
  it('signs the key the app will wrap to, and the signature does not survive a swap', async () => {
    const deploymentId = keyEnvelopeFixture.deploymentId
    const browserKeyId = keyEnvelopeFixture.browserKeyId
    const identity = keyEnvelopeFixture.browserIdentityPublicJwk as PublicJwk
    const agreementPublic = keyEnvelopeFixture.browserAgreementPublicJwk as PublicJwk

    // A browser identity this test controls, since the fixture only carries the public half.
    const pair = (await subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, true, [
      'sign',
      'verify',
    ])) as CryptoKeyPair
    const claim = await claimAgreementKey(pair.privateKey, deploymentId, browserKeyId, agreementPublic)
    expect(claim.browserKeyId).toBe(browserKeyId)
    expect(claim.agreementPublicKey).toEqual(agreementPublic)
    expect(unb64(claim.signature)).toHaveLength(64)

    const payload = agreementClaimPayload(deploymentId, browserKeyId, agreementPublic)
    expect(
      await subtle.verify(
        { name: 'ECDSA', hash: 'SHA-256' },
        pair.publicKey,
        bs(unb64(claim.signature)),
        bs(payload),
      ),
    ).toBe(true)

    // The relay swaps the key and keeps the signature — the case design §7.2 names.
    const swapped = agreementClaimPayload(
      deploymentId,
      browserKeyId,
      keyEnvelopeFixture.appAgreementPrivateJwk as PublicJwk,
    )
    expect(
      await subtle.verify(
        { name: 'ECDSA', hash: 'SHA-256' },
        pair.publicKey,
        bs(unb64(claim.signature)),
        bs(swapped),
      ),
    ).toBe(false)
    // And it does not lift onto another deployment (D8).
    expect(
      await subtle.verify(
        { name: 'ECDSA', hash: 'SHA-256' },
        pair.publicKey,
        bs(unb64(claim.signature)),
        bs(agreementClaimPayload('https://issue.example-b.test', browserKeyId, agreementPublic)),
      ),
    ).toBe(false)
    // The fixture's own browser identity is a different key, which is what the app checks against.
    expect(identity.x).not.toBe((await subtle.exportKey('jwk', pair.publicKey)).x)
  })

  it('signs with a key importable the way production imports one', async () => {
    // `importSignKey`/`importVerifyKey` are the only two importers production uses; a claim built
    // through a path the app cannot verify would pass this file and fail in the app.
    const jwk = keyEnvelopeFixture.browserAgreementPrivateJwk as PrivateJwk
    const signing = await importSignKey({ ...jwk, kty: 'EC', crv: 'P-256' })
    expect(signing.type).toBe('private')
    const verifying = await importVerifyKey(keyEnvelopeFixture.appIdentityPublicJwk as PublicJwk)
    expect(verifying.type).toBe('public')
  })
})
