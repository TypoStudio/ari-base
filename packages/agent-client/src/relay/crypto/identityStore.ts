// Long-term browser identity for the relay, one per deployment (D8). New for RLY-2-2.
// Vectors: desktop/spike/crypto/vectors.json
//
// Design §7.2: browser keys are generated non-extractable and are only kept in the browser
// profile the user asked to be remembered. Limitation to keep in mind: a non-extractable key
// cannot be read out, but any script running on the same origin can still *use* it to sign or
// to derive a session key. Non-extractable protects the key bytes, not the key's authority.
//
// D8: one identity per deploymentId, never shared between deployments. Two deployments that
// see the same browser must not be able to correlate it through a shared public key, and a
// key revoked on one server must not stay valid on another.
//
// **The session agreement pair does not live here** (RLY-4-1 결함 6). It used to be long-term and
// persisted beside the signing key, which meant a browser profile compromised later could recompute
// every past session key: the device's agreement key is fresh per challenge but travels in the
// clear, so the browser's long-term one was the whole secret. The session agreement pair is now
// generated per handshake and never stored — see `negotiate` in ../client.ts. That is forward
// secrecy for the transport; it is not confidentiality against a profile compromised *now*, which
// still has the signing key and can open new sessions.
//
// **The record agreement pair does live here, and that is not a reversal of 결함 6** (RLY-4-4).
// It is a second, separate ECDH pair used for one thing only: unwrapping the per-conversation record
// keys the app sends in key envelopes (`crypto/records.ts`). The two cases pull in opposite
// directions and the difference is the whole argument:
//
// - 결함 6 is about **traffic**. A session key protects bytes that were in flight at one moment, so
//   ephemerality costs nothing and buys forward secrecy.
// - A record key protects bytes **at rest on the server**, and design §7.2 requires that an approved
//   browser can still read them after a reload. A record key wrapped to a per-handshake key would be
//   unreadable the moment the handshake ended, which is not forward secrecy — it is losing the data.
//   §7.2's last paragraph is explicit that losing the key means losing the history: "키를 잃으면
//   앱에서 다시 연결하고, 복호화 가능한 앱이나 승인된 단말도 없으면 서버의 암호문만으로 기록을
//   복구할 수 없음을 안내한다."
//
// So the honest statement is: **forward secrecy for the transport, none for at-rest record access.**
// What limits the damage of a record key instead is *generation rollover* — revoking a browser moves
// every shared conversation to a new record key generation and never wraps it for the revoked key
// (`auth/browser_approval.rs`), so a compromised profile reads up to the revocation and no further.
// Non-extractable is still worth having: it keeps the key bytes out of the JS heap, though a script
// on this origin can of course still *use* the key, which is the §7.4 limit that applies to both
// pairs equally.
//
// Do not "fix" this by deleting the record pair. A browser with no record agreement key receives no
// key envelopes at all — the app refuses to wrap to an unverified key — so removing it does not make
// the app fall back to something weaker, it makes remote history unreadable.

import {
  b64,
  exportPublicJwk,
  generateAgreementKey,
  generateIdentity,
  type PublicJwk,
} from './keys'

const DB_NAME = 'sitk-relay'
const STORE_NAME = 'identities'
const DB_VERSION = 1

export const BROWSER_KEY_PREFIX = 'brw_'

export interface BrowserIdentity {
  /** `brw_` + 22 base64url chars, the id the server binds to this browser's public key. */
  browserKeyId: string
  /** ECDSA P-256, signs commands (desktop/protocol/README.md §2.2) and the handshake transcript. */
  signKeys: CryptoKeyPair
  publicSignJwk: PublicJwk
  /**
   * ECDH P-256, **record keys only** (RLY-4-4). Passed to
   * `records.ts::unwrapRecordKey` as `RecipientBinding.agreementKeys`; never used for a session
   * handshake, which has its own fresh pair. See the module comment for why this one is persisted.
   */
  recordAgreeKeys: CryptoKeyPair
  publicRecordAgreeJwk: PublicJwk
}

interface StoredIdentity {
  deploymentId: string
  browserKeyId: string
  /** CryptoKey objects, not exported bytes. IndexedDB structured-clones them as opaque handles. */
  signPrivateKey: CryptoKey
  signPublicKey: CryptoKey
  /**
   * Absent on a record written before RLY-4-4. Such a record is completed in place rather than
   * discarded: the signing key is what the server bound `browserKeyId` to and what the app approved
   * under a compared SAS, so throwing it away would force the user to pair again to gain a
   * capability they did not have before.
   */
  recordAgreePrivateKey?: CryptoKey
  recordAgreePublicKey?: CryptoKey
  createdAtMs: number
}

export class IdentityStoreError extends Error {}

/** Identities for this tab only. Survives navigation within the SPA, never a reload. */
const memory = new Map<string, BrowserIdentity>()

function idb(): IDBFactory | null {
  return typeof indexedDB === 'undefined' ? null : indexedDB
}

function request<T>(req: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    req.onsuccess = () => resolve(req.result)
    req.onerror = () => reject(req.error ?? new IdentityStoreError('IndexedDB request failed'))
  })
}

function openDb(): Promise<IDBDatabase> {
  const factory = idb()
  if (!factory) return Promise.reject(new IdentityStoreError('IndexedDB is not available'))
  return new Promise((resolve, reject) => {
    const req = factory.open(DB_NAME, DB_VERSION)
    req.onupgradeneeded = () => {
      if (!req.result.objectStoreNames.contains(STORE_NAME)) {
        req.result.createObjectStore(STORE_NAME, { keyPath: 'deploymentId' })
      }
    }
    req.onsuccess = () => resolve(req.result)
    req.onerror = () => reject(req.error ?? new IdentityStoreError('IndexedDB open failed'))
    req.onblocked = () => reject(new IdentityStoreError('IndexedDB open blocked'))
  })
}

async function withStore<T>(mode: IDBTransactionMode, run: (store: IDBObjectStore) => Promise<T>): Promise<T> {
  const db = await openDb()
  try {
    const tx = db.transaction(STORE_NAME, mode)
    const done = new Promise<void>((resolve, reject) => {
      tx.oncomplete = () => resolve()
      tx.onabort = () => reject(tx.error ?? new IdentityStoreError('IndexedDB transaction aborted'))
      tx.onerror = () => reject(tx.error ?? new IdentityStoreError('IndexedDB transaction failed'))
    })
    const result = await run(tx.objectStore(STORE_NAME))
    await done
    return result
  } finally {
    db.close()
  }
}

/** `brw_` + 22 base64url characters, the id format of desktop/protocol/README.md §1. */
function newBrowserKeyId(): string {
  return BROWSER_KEY_PREFIX + b64(crypto.getRandomValues(new Uint8Array(16)))
}

async function toIdentity(
  record: StoredIdentity,
  recordAgreeKeys: CryptoKeyPair,
): Promise<BrowserIdentity> {
  return {
    browserKeyId: record.browserKeyId,
    signKeys: { privateKey: record.signPrivateKey, publicKey: record.signPublicKey },
    publicSignJwk: await exportPublicJwk(record.signPublicKey),
    recordAgreeKeys,
    publicRecordAgreeJwk: await exportPublicJwk(recordAgreeKeys.publicKey),
  }
}

/**
 * `null` if nothing is stored for this deployment.
 *
 * A record from before RLY-4-4 has a signing pair and no record agreement pair. It is completed here
 * — a new pair is generated and written back — rather than rejected. The consequence is stated rather
 * than hidden: the new pair has never been given to the app, so until the browser publishes a signed
 * claim for it (`records.ts::claimAgreementKey`) this browser receives no key envelopes. Nothing it
 * could already read becomes unreadable, because there was nothing.
 */
async function loadPersisted(deploymentId: string): Promise<BrowserIdentity | null> {
  if (!idb()) return null
  let record: StoredIdentity | undefined
  try {
    record = await withStore('readonly', (store) => request<StoredIdentity | undefined>(store.get(deploymentId)))
  } catch {
    // A profile that blocks storage must not break the connection; it only loses "remember me".
    return null
  }
  if (!record?.signPrivateKey) return null

  if (record.recordAgreePrivateKey && record.recordAgreePublicKey) {
    return toIdentity(record, {
      privateKey: record.recordAgreePrivateKey,
      publicKey: record.recordAgreePublicKey,
    })
  }

  const recordAgreeKeys = await generateAgreementKey()
  const identity = await toIdentity(record, recordAgreeKeys)
  try {
    await persist(deploymentId, identity)
  } catch {
    // Storage denied after the fact: the pair lives for this tab, which is still better than none.
  }
  return identity
}

async function persist(deploymentId: string, identity: BrowserIdentity): Promise<void> {
  const record: StoredIdentity = {
    deploymentId,
    browserKeyId: identity.browserKeyId,
    signPrivateKey: identity.signKeys.privateKey,
    signPublicKey: identity.signKeys.publicKey,
    recordAgreePrivateKey: identity.recordAgreeKeys.privateKey,
    recordAgreePublicKey: identity.recordAgreeKeys.publicKey,
    createdAtMs: Date.now(),
  }
  await withStore('readwrite', async (store) => {
    store.put(record)
  })
}

/**
 * The browser identity for one deployment. Returns the remembered identity when the user opted
 * in earlier, otherwise a fresh non-extractable pair that lives only in this tab.
 *
 * `remember` only decides whether a *newly created* identity is written to IndexedDB. An
 * identity the user already asked to remember keeps being reused until `forgetIdentity`.
 */
export async function getOrCreateIdentity(
  deploymentId: string,
  options: { remember: boolean },
): Promise<BrowserIdentity> {
  if (!deploymentId) throw new IdentityStoreError('deploymentId is required')

  const cached = memory.get(deploymentId)
  if (cached) return cached

  const stored = await loadPersisted(deploymentId)
  if (stored) {
    memory.set(deploymentId, stored)
    return stored
  }

  const identity = await createEphemeralIdentity()

  if (options.remember) {
    try {
      await persist(deploymentId, identity)
    } catch {
      // Storage denied: fall back to a tab-lifetime identity rather than failing the connection.
    }
  }
  memory.set(deploymentId, identity)
  return identity
}

/**
 * A fresh non-extractable identity, neither stored nor cached (IST-86-4). What an app window
 * connects with: its approval lasts as long as the document, and a key kept anywhere — IndexedDB, or
 * the per-deployment cache above, which a later `remember: true` call would persist — would outlive
 * it.
 */
export async function createEphemeralIdentity(): Promise<BrowserIdentity> {
  const signKeys = await generateIdentity()
  const recordAgreeKeys = await generateAgreementKey()
  return {
    browserKeyId: newBrowserKeyId(),
    signKeys,
    publicSignJwk: await exportPublicJwk(signKeys.publicKey),
    recordAgreeKeys,
    publicRecordAgreeJwk: await exportPublicJwk(recordAgreeKeys.publicKey),
  }
}

/** Drops the identity for one deployment from this tab and from IndexedDB. */
export async function forgetIdentity(deploymentId: string): Promise<void> {
  memory.delete(deploymentId)
  if (!idb()) return
  try {
    await withStore('readwrite', async (store) => {
      store.delete(deploymentId)
    })
  } catch {
    // Nothing persisted, or storage denied. The in-memory copy is gone either way.
  }
}
