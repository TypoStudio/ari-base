// What survives of browser pairing (design §6.1): the shapes a connection is opened from, and the
// `keyGeneration` counter the handshake proposes.
//
// The pairing flow itself — enrolment, the deep link, the SAS comparison, the server's device list —
// was the issue tracker's way of connecting an ordinary browser to the app on this computer. Ari Base
// does not connect ordinary browsers (design Q9): a page reaches the agent from an app window, which
// gets its `PairedDevice` from the app over IPC (`appWindow.ts`). The flow is in the issue tracker's
// git history.

import type { PublicJwk } from './crypto/keys'

/** Where this browser remembers how far its `keyGeneration` has got, per deployment (D8). */
export const KEY_GENERATION_STORAGE_PREFIX = 'relay-keygen:'

/** What the server's enrolment answers. `appWindow.ts`'s registration path still reads it. */
export interface EnrolledPairing {
  pairingId: string
  expiresAt: string
  deploymentOrigin: string
}

/** What `POST …/finalize` answers. The agent token is **not** here — the app collects its own. */
export interface FinalizedDevice {
  deviceId: string
  devicePublicKey: PublicJwk
  deviceKeyId: string
  loopbackPort: number
  browserKeyId: string
}

/** What a finished registration leaves behind, and what a later connection is opened from. */
export interface PairedDevice {
  deploymentId: string
  deviceId: string
  loopbackPort: number
  devicePublicJwk: PublicJwk
  browserKeyId: string
  /**
   * The registration this approval came from. Kept because the handshake transcript binds it
   * (`HandshakeContext.pairingId` in crypto/session.ts, `session.rs` of the app): without it the
   * browser cannot derive the session keys of a *later* connection, only of the one opened here.
   */
  pairingId: string
}

/**
 * The next `keyGeneration` to propose for this deployment, and the recording of it (결함 7).
 *
 * The app refuses a challenge whose generation is not ahead of the last one that opened a session
 * for this browser key, so the browser cannot keep this number in a field: a reloaded tab would
 * propose 0 again and be told 409 for the rest of the app's run. `localStorage` is the right home —
 * it is per origin, which is per deployment, and it survives exactly as long as the pairing beside
 * it does.
 *
 * Taken (read *and* incremented) rather than read, so two tabs negotiating at once propose two
 * different values. A profile with storage blocked falls back to 0, which is correct for a first
 * handshake and produces a 409 the user resolves by re-pairing — that is the honest outcome for a
 * browser that cannot remember anything.
 */
export function takeKeyGeneration(deploymentId: string): number {
  if (typeof localStorage === 'undefined') return 0
  const key = KEY_GENERATION_STORAGE_PREFIX + deploymentId
  let next = 0
  try {
    const stored = Number(localStorage.getItem(key))
    next = Number.isSafeInteger(stored) && stored > 0 ? stored : 0
    // u32 in the transcript (`u32(keyGeneration)`), so it wraps there rather than silently
    // truncating here. Re-pairing is the way out; nobody reaches four billion handshakes.
    localStorage.setItem(key, String(next + 1))
  } catch {
    return next
  }
  return next
}
