// Browser identity lifetime: opt-in persistence, per-deployment isolation, non-extractable keys.
// fake-indexeddb stands in for the browser store; real-browser behaviour is checked by hand
// per docs/relay-browser-support.md.

import 'fake-indexeddb/auto'
import { IDBFactory } from 'fake-indexeddb'
import { beforeEach, describe, expect, it, vi } from 'vitest'

const DEPLOYMENT_A = 'https://issue.example-a.test'
const DEPLOYMENT_B = 'https://issue.example-b.test'

/** A fresh module registry is a fresh tab: IndexedDB survives it, module memory does not. */
async function newTab() {
  vi.resetModules()
  return import('./identityStore')
}

beforeEach(() => {
  // A new factory is an empty browser profile.
  globalThis.indexedDB = new IDBFactory()
})

describe('getOrCreateIdentity', () => {
  it('generates a non-extractable signing key and a brw_ id', async () => {
    const store = await newTab()
    const id = await store.getOrCreateIdentity(DEPLOYMENT_A, { remember: false })

    expect(id.signKeys.privateKey.extractable).toBe(false)
    expect(id.browserKeyId).toMatch(/^brw_[A-Za-z0-9_-]{22}$/)
    expect(id.publicSignJwk.crv).toBe('P-256')
  })

  async function storedRecord(deploymentId: string): Promise<Record<string, unknown>> {
    const db = await new Promise<IDBDatabase>((resolve, reject) => {
      const req = indexedDB.open('sitk-relay', 1)
      req.onsuccess = () => resolve(req.result)
      req.onerror = () => reject(req.error)
    })
    const record = await new Promise<Record<string, unknown>>((resolve, reject) => {
      const req = db.transaction('identities').objectStore('identities').get(deploymentId)
      req.onsuccess = () => resolve(req.result as Record<string, unknown>)
      req.onerror = () => reject(req.error)
    })
    db.close()
    return record
  }

  // RLY-4-1 결함 6 and RLY-4-4 together. The *session* agreement pair used to live here, long-term
  // and persisted, which meant a profile compromised later could recompute every past session key —
  // the device's agreement key is fresh per challenge but travels in the clear, so the browser's was
  // the whole secret. That pair is now made per handshake in client.ts and never written down.
  //
  // The *record* agreement pair is a different key with a different job and it is persisted on
  // purpose: a record key has to stay readable after a reload, which is what makes it a record key
  // rather than a session key (design §7.2). What bounds its damage is generation rollover on
  // revocation, not ephemerality. The two must not be confused, so this test names both.
  it('keeps a record agreement key and no session agreement key', async () => {
    const store = await newTab()
    const id = await store.getOrCreateIdentity(DEPLOYMENT_A, { remember: true })

    expect(Object.keys(id).sort()).toEqual([
      'browserKeyId',
      'publicRecordAgreeJwk',
      'publicSignJwk',
      'recordAgreeKeys',
      'signKeys',
    ])
    // Non-extractable, like the signing key: the bytes stay out of the JS heap.
    expect(id.recordAgreeKeys.privateKey.extractable).toBe(false)
    expect(id.recordAgreeKeys.privateKey.algorithm.name).toBe('ECDH')
    expect(id.signKeys.privateKey.algorithm.name).toBe('ECDSA')
    // Two distinct keys, not one key used for both algorithms.
    expect(id.publicRecordAgreeJwk.x).not.toBe(id.publicSignJwk.x)

    const record = await storedRecord(DEPLOYMENT_A)
    expect(Object.keys(record).sort()).toEqual([
      'browserKeyId',
      'createdAtMs',
      'deploymentId',
      'recordAgreePrivateKey',
      'recordAgreePublicKey',
      'signPrivateKey',
      'signPublicKey',
    ])
    // Nothing named for the session handshake reached storage.
    expect(Object.keys(record)).not.toContain('agreePrivateKey')
    expect(Object.keys(record)).not.toContain('agreePublicKey')
  })

  it('completes a pre-RLY-4-4 record in place rather than discarding the signing key', async () => {
    // The upgrade path: a profile written by the previous build has a signing pair and no record
    // agreement pair. Dropping it would make the user pair again to gain a capability they did not
    // have before, so the pair is generated and written back and the browserKeyId survives.
    const store = await newTab()
    const first = await store.getOrCreateIdentity(DEPLOYMENT_A, { remember: true })

    const db = await new Promise<IDBDatabase>((resolve, reject) => {
      const req = indexedDB.open('sitk-relay', 1)
      req.onsuccess = () => resolve(req.result)
      req.onerror = () => reject(req.error)
    })
    await new Promise<void>((resolve, reject) => {
      const os = db.transaction('identities', 'readwrite').objectStore('identities')
      const read = os.get(DEPLOYMENT_A)
      read.onsuccess = () => {
        const legacy = read.result as Record<string, unknown>
        delete legacy.recordAgreePrivateKey
        delete legacy.recordAgreePublicKey
        const write = os.put(legacy)
        write.onsuccess = () => resolve()
        write.onerror = () => reject(write.error)
      }
      read.onerror = () => reject(read.error)
    })
    db.close()

    const reopened = await newTab()
    const upgraded = await reopened.getOrCreateIdentity(DEPLOYMENT_A, { remember: false })
    expect(upgraded.browserKeyId).toBe(first.browserKeyId)
    expect(upgraded.publicSignJwk).toEqual(first.publicSignJwk)
    expect(upgraded.recordAgreeKeys.privateKey.algorithm.name).toBe('ECDH')
    // And it was written back, so the next tab does not make a third one.
    expect(Object.keys(await storedRecord(DEPLOYMENT_A))).toContain('recordAgreePrivateKey')
  })

  it('returns the same identity twice within one tab', async () => {
    const store = await newTab()
    const first = await store.getOrCreateIdentity(DEPLOYMENT_A, { remember: false })
    const second = await store.getOrCreateIdentity(DEPLOYMENT_A, { remember: false })
    expect(second.browserKeyId).toBe(first.browserKeyId)
    expect(second.signKeys.privateKey).toBe(first.signKeys.privateKey)
  })

  it('remembers the identity across a new tab when remember is true', async () => {
    const first = await (await newTab()).getOrCreateIdentity(DEPLOYMENT_A, { remember: true })
    const second = await (await newTab()).getOrCreateIdentity(DEPLOYMENT_A, { remember: true })

    expect(second.browserKeyId).toBe(first.browserKeyId)
    expect(second.publicSignJwk.x).toBe(first.publicSignJwk.x)
    // The restored key is still a usable, still non-extractable CryptoKey.
    expect(second.signKeys.privateKey.extractable).toBe(false)
    const sig = await crypto.subtle.sign(
      { name: 'ECDSA', hash: 'SHA-256' },
      second.signKeys.privateKey,
      new Uint8Array([1, 2, 3]),
    )
    expect(sig.byteLength).toBe(64)
  })

  it('forgets the identity when remember is false', async () => {
    const first = await (await newTab()).getOrCreateIdentity(DEPLOYMENT_A, { remember: false })
    const second = await (await newTab()).getOrCreateIdentity(DEPLOYMENT_A, { remember: false })

    expect(second.browserKeyId).not.toBe(first.browserKeyId)
    expect(second.publicSignJwk.x).not.toBe(first.publicSignJwk.x)
  })

  it('gives each deployment its own keys (D8)', async () => {
    const store = await newTab()
    const a = await store.getOrCreateIdentity(DEPLOYMENT_A, { remember: true })
    const b = await store.getOrCreateIdentity(DEPLOYMENT_B, { remember: true })

    expect(b.browserKeyId).not.toBe(a.browserKeyId)
    expect(b.publicSignJwk.x).not.toBe(a.publicSignJwk.x)

    // And each one is restored independently.
    const reopened = await newTab()
    expect((await reopened.getOrCreateIdentity(DEPLOYMENT_A, { remember: true })).browserKeyId).toBe(a.browserKeyId)
    expect((await reopened.getOrCreateIdentity(DEPLOYMENT_B, { remember: true })).browserKeyId).toBe(b.browserKeyId)
  })

  it('rejects an empty deploymentId', async () => {
    const store = await newTab()
    await expect(store.getOrCreateIdentity('', { remember: false })).rejects.toBeInstanceOf(store.IdentityStoreError)
  })
})

describe('forgetIdentity', () => {
  it('removes the stored record and leaves other deployments alone', async () => {
    const store = await newTab()
    const a = await store.getOrCreateIdentity(DEPLOYMENT_A, { remember: true })
    const b = await store.getOrCreateIdentity(DEPLOYMENT_B, { remember: true })
    await store.forgetIdentity(DEPLOYMENT_A)

    const reopened = await newTab()
    expect((await reopened.getOrCreateIdentity(DEPLOYMENT_A, { remember: true })).browserKeyId).not.toBe(a.browserKeyId)
    expect((await reopened.getOrCreateIdentity(DEPLOYMENT_B, { remember: true })).browserKeyId).toBe(b.browserKeyId)
  })

  it('is a no-op for a deployment that was never stored', async () => {
    const store = await newTab()
    await expect(store.forgetIdentity(DEPLOYMENT_A)).resolves.toBeUndefined()
  })
})
