// Connection registration — "이 컴퓨터 연결" (RLY-2-4, design §6 steps 1–4).
//
// What the browser does, in order, and why that order:
//
//  1. **Refuse before anything else if this page is not the deployment.** D8 makes the
//     `deploymentId` the origin the server declares in `/api/agent/manifest`, and the relay app
//     binds every session to it. A page served from anywhere else cannot hold a session for this
//     server, so starting an enrolment would only burn a one-time ticket and leave the user
//     looking at an app window they cannot complete.
//  2. Enrol: the server issues a `pairingId`. **It does not issue a confirmation code** — since
//     RLY-4-4 both ends derive one from the two public keys (`crypto/records.ts::sasCode`,
//     condition C3), because a code the server drew was a code the server chose and a substituted
//     browser key would still have produced two matching numbers.
//  3. Open `sitk://pair?pairingId=…&deployment=…`. **Nothing else goes in the URL** — no
//     token, and not the confirm code. A deep link lands in shell history and in whatever handler
//     the OS decides owns the scheme; design §6 step 2 is explicit that only the registration id
//     travels this way. The app holds no credential for the server, and none of the calls it makes
//     with that id creates anything — so there is still no sign-in step for a user to get stuck on.
//  4. Poll `GET /devices/pairings/:id/proposals` until the app has proposed its key.
//  5. **Confirm.** Derive the SAS from the proposal's device key and this browser's own signing key,
//     show it with both fingerprints, and wait for the user to say it matches the app's native
//     window. This is the step that authorises the registration (RLY-4-11): at a first pairing the
//     browser session is the only authenticated party in the flow, so its "yes" is the only one that
//     can carry authority. Refusing here is what `DEVICE_KEY_MISMATCH` used to only *detect*.
//  6. `POST …/finalize` with the confirmed proposal's key id. Only now does a device exist.
//  7. Ask the loopback which key *this machine* holds and refuse if it is not the key that was
//     registered (design §2: "로컬 연결 등록으로 확인한 공개 키가 선택한 기기의 키와 일치해야").
//     A mismatch here **revokes the device that was just created** rather than leaving it live.
//  8. Open a session, which is the proof that the app really did approve this browser key.
//
// The asymmetry RLY-4-10 left behind is gone with it. The code is now derivable as soon as the app
// proposes — the proposal carries the device key, and the proposal happens before anything is
// registered — so the user always compares two live values *before* a device or a token exists,
// which is the case design §7.2's second paragraph asks for and the one a first pairing used not to
// get.
//
// Every server call is injected rather than imported: this module is unit-tested with vitest under
// node (D7), where `@/api/client` and `window` do not exist. `defaultPairingDeps` in the store is
// the one place the real ones are wired.

import {
  b64,
  exportPublicJwk,
  generateAgreementKey,
  importVerifyKey,
  publicJwkToSec1,
  unb64,
  type PublicJwk,
} from './crypto/keys'
import { getOrCreateIdentity, type BrowserIdentity } from './crypto/identityStore'
import { keyFingerprint, sasCode } from './crypto/records'
import { Writer, bs } from './crypto/wire'

/** Its own label, so a connect signature can never verify as a command signature. Mirrors
 *  `transport::session::CONNECT_LABEL` + `ConnectRole::suffix` in the relay app. The role suffix is
 *  R-4 — the device and the browser must not sign byte-identical transcripts. */
const CONNECT_LABEL_DEVICE = 'SITKRELAY-CONNECT-v1:device'
const CONNECT_LABEL_BROWSER = 'SITKRELAY-CONNECT-v1:browser'

/** Where this browser remembers how far its `keyGeneration` has got, per deployment (D8). */
export const KEY_GENERATION_STORAGE_PREFIX = 'relay-keygen:'

/** How often the browser asks whether the app has finished approving. Design §7's polling value. */
export const POLL_INTERVAL_MS = 2000

/** Where a finished registration is remembered, per deployment (D8). */
export const PAIRING_STORAGE_PREFIX = 'relay-pairing:'

// ---------------------------------------------------------------------------
// Shapes
// ---------------------------------------------------------------------------

export interface RelayManifestInfo {
  enabled: boolean
  protocolVersions: number[]
  /** The `deploymentId`. Null on a server whose FRONT_URL is unset — pairing cannot start. */
  deploymentOrigin: string | null
}

/**
 * What `POST /devices/enroll` answers. **No `confirmCode`** since RLY-4-4 (condition C3): this
 * server does not draw one any more, because a code it drew would be a code it chose, and a server
 * that substituted the browser's public key on the way to the app could then still show the user two
 * matching numbers. Both ends derive it from the two public keys instead — see `confirmCodeFor`.
 */
export interface EnrolledPairing {
  pairingId: string
  expiresAt: string
  deploymentOrigin: string
}

/**
 * One row of `GET /api/agent/devices`, masked as the server sends it.
 *
 * No longer part of this flow: pairing waits for a *proposal* now, not for a device to appear
 * (RLY-4-11). Kept because the settings screen reads the same list.
 */
export interface RelayDeviceSummary {
  deviceId: string
  deviceName: string | null
  devicePublicKey: PublicJwk
  loopbackPort: number | null
  revokedAt: string | null
  browsers: { browserKeyId: string; approvedAt: string | null }[]
}

/**
 * One key the relay app has offered for this pairing (RLY-4-11).
 *
 * **No SAS comes with it**, and that is the point: this browser derives the code from
 * `devicePublicKey` and its *own* signing key, so a server that substituted either half produces a
 * number that does not match the app's native window and the user is the one who notices. A code the
 * server handed over would be a code the server chose (RLY-4-4, condition C3).
 */
export interface PairingProposal {
  deviceKeyId: string
  devicePublicKey: PublicJwk
  deviceName: string | null
  loopbackPort: number
  protocolVersions: number[]
  proposedAt: string | null
  /** When the human on that machine approved it, if they have (RLY-5-23). */
  confirmedAt?: string | null
}

export interface PairingProposalList {
  pairingId: string
  expiresAt: string
  browserKeyId: string
  proposals: PairingProposal[]
}

/** What the user is asked about: one proposal, and the two values they compare with the app. */
export interface PairingCandidate {
  proposal: PairingProposal
  /** The six digits this browser derived. The app's native window shows the same derivation. */
  confirmCode: string
  browserFingerprint: string
  deviceFingerprint: string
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

export type PairingStep =
  | 'checking'
  | 'enrolling'
  /** The app has been opened; the browser is waiting for it to propose a key. */
  | 'confirming'
  /** A proposal is on screen and the user is being asked whether the two codes match (RLY-4-11). */
  | 'awaiting-confirm'
  /** The user said yes; the registration is being created. */
  | 'finalizing'
  | 'verifying'
  | 'connecting'
  | 'done'

export type PairingErrorCode =
  | 'ORIGIN_MISMATCH'
  | 'RELAY_DISABLED'
  | 'EXPIRED'
  | 'DEVICE_KEY_MISMATCH'
  /** The user said the two codes did not match, or closed the question (RLY-4-11). */
  | 'NOT_CONFIRMED'
  | 'LOOPBACK_UNREACHABLE'
  | 'SESSION_REFUSED'
  | 'SERVER'

/** A refusal with a code the UI can turn into its own sentence. `detail` carries the values worth
 *  showing the user verbatim — both origins, for the mismatch they have to act on. */
export class PairingFailure extends Error {
  constructor(
    readonly code: PairingErrorCode,
    message: string,
    readonly detail: Record<string, string> = {},
  ) {
    super(message)
    this.name = 'PairingFailure'
  }
}

export interface PairingDeps {
  /** `location.origin` of the page. Injected so this module never touches `window`. */
  origin: string
  manifest: () => Promise<{ relay?: RelayManifestInfo | null }>
  enroll: (body: {
    browserPublicKey: PublicJwk
    browserKeyId: string
    deviceName?: string
  }) => Promise<EnrolledPairing>
  /** `GET /devices/pairings/:id/proposals` — what the app has offered, for this browser to confirm. */
  listProposals: (pairingId: string) => Promise<PairingProposalList>
  /** `POST /devices/pairings/:id/finalize` — the authorised step, and the only one that registers. */
  finalize: (pairingId: string, deviceKeyId: string) => Promise<FinalizedDevice>
  /**
   * `DELETE /devices/:deviceId`. Used on exactly one path: the local key check after finalisation
   * fails, and the registration that was just created has to go rather than be left live with a
   * credential attached (검토 D1's "브라우저는 아무것도 회수하지 않으며").
   */
  revokeDevice: (deviceId: string) => Promise<void>
  identity: (deploymentId: string, options: { remember: boolean }) => Promise<BrowserIdentity>
  /** Opens the deep link. The browser hands it to the OS; nothing comes back. */
  openLink: (url: string) => void
  /** Used for the loopback calls only. The tracker API goes through the injected functions above. */
  fetch: typeof fetch
  now: () => number
  sleep: (ms: number) => Promise<void>
}

export interface StartPairingOptions {
  /** Keep this browser's identity in IndexedDB. Off means a tab-lifetime key (design §7.2). */
  remember: boolean
  /** A hint for the server's device list; the app uses it as the device's name. */
  deviceName?: string
  /**
   * The question that authorises the registration (RLY-4-11).
   *
   * Called once a proposal is on screen with the SAS this browser derived and both fingerprints.
   * Resolving `false` — or never resolving, until the ticket expires — registers nothing, because
   * nothing has been registered yet at this point in the flow. Without it there is no confirmation
   * step and `startPairing` refuses rather than finalising unasked: a caller that forgot to wire the
   * question must not silently become a caller that skipped it.
   */
  confirm?: (candidate: PairingCandidate) => Promise<boolean>
  onStep?: (
    step: PairingStep,
    info?: {
      confirmCode?: string
      expiresAt?: string
      /** First 8 base64url chars of `SHA-256(SEC1)`, shown under the code on both screens (C3). */
      browserFingerprint?: string
      deviceFingerprint?: string
    },
  ) => void
}

// ---------------------------------------------------------------------------
// The deep link
// ---------------------------------------------------------------------------

/**
 * `sitk://pair?pairingId=…&deployment=…` and nothing else.
 *
 * Deliberately not a template with room for more: adding a parameter here is adding it to shell
 * history and to the OS's handler logs, which is the thing design §6 step 2 rules out.
 */
export function buildPairLink(pairingId: string, deploymentId: string): string {
  const query = new URLSearchParams({ pairingId, deployment: deploymentId })
  return `sitk://pair?${query.toString()}`
}

// ---------------------------------------------------------------------------
// Remembered registrations
// ---------------------------------------------------------------------------

function storageKey(deploymentId: string): string {
  return PAIRING_STORAGE_PREFIX + deploymentId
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

export function loadPairing(deploymentId: string): PairedDevice | null {
  if (typeof localStorage === 'undefined') return null
  const raw = localStorage.getItem(storageKey(deploymentId))
  if (!raw) return null
  try {
    const parsed = JSON.parse(raw) as PairedDevice
    // The port, the device key and the pairing id are what a connection is made from; a record
    // missing any of them is not a registration, it is a leftover. A record written before the
    // pairing id was kept cannot derive a session key, so it is dropped rather than offered —
    // re-registering is the only way back and pretending otherwise would fail at the first
    // command.
    if (!parsed?.deviceId || !parsed.loopbackPort || !parsed.devicePublicJwk || !parsed.pairingId)
      return null
    return parsed
  } catch {
    return null
  }
}

export function savePairing(paired: PairedDevice): void {
  if (typeof localStorage === 'undefined') return
  localStorage.setItem(storageKey(paired.deploymentId), JSON.stringify(paired))
}

export function forgetPairing(deploymentId: string): void {
  if (typeof localStorage === 'undefined') return
  localStorage.removeItem(storageKey(deploymentId))
  // The generation counter stays. A remembered identity (`identityStore`) outlives the pairing, so
  // the next pairing reuses the same browser key — and the app's ledger, keyed by
  // `(deployment, browserKeyId)`, still holds the last generation that key opened a session under.
  // Starting over at 0 was refused with 409 until the app restarted, which read as
  // `SESSION_REFUSED (step: connecting)` on every attempt to pair again.
}

// ---------------------------------------------------------------------------
// The flow
// ---------------------------------------------------------------------------

export async function startPairing(
  deps: PairingDeps,
  options: StartPairingOptions,
): Promise<PairedDevice> {
  const step = options.onStep ?? (() => {})

  step('checking')
  const relay = (await deps.manifest()).relay
  if (!relay?.enabled) {
    throw new PairingFailure('RELAY_DISABLED', 'the relay feature is not enabled on this server')
  }
  const deploymentId = relay.deploymentOrigin
  if (!deploymentId) {
    throw new PairingFailure('RELAY_DISABLED', 'this server declares no deployment origin')
  }
  // D8, and before any request: the app binds the session to the origin the *server* declares, so
  // a page on another origin could never open one. Both values are reported, because the user is
  // the only one who can tell which of the two is wrong.
  if (deps.origin !== deploymentId) {
    throw new PairingFailure('ORIGIN_MISMATCH', 'this page is not the deployment origin', {
      origin: deps.origin,
      deploymentOrigin: deploymentId,
    })
  }

  const identity = await deps.identity(deploymentId, { remember: options.remember })
  const browserFingerprint = await keyFingerprint(identity.publicSignJwk)

  step('enrolling')
  const enrolled = await deps.enroll({
    browserPublicKey: identity.publicSignJwk,
    browserKeyId: identity.browserKeyId,
    deviceName: options.deviceName,
  })
  const expiresAtMs = Date.parse(enrolled.expiresAt)

  step('confirming', { expiresAt: enrolled.expiresAt, browserFingerprint })
  deps.openLink(buildPairLink(enrolled.pairingId, deploymentId))

  // The app proposes a key; nothing is registered by that. Polling for a *proposal* rather than for
  // a device is what moved the user's comparison in front of the registration (RLY-4-11).
  const proposal = await waitForProposal(deps, enrolled.pairingId, expiresAtMs)
  const candidate: PairingCandidate = {
    proposal,
    confirmCode: await confirmCodeFor(
      deploymentId,
      enrolled.pairingId,
      identity,
      proposal.devicePublicKey,
    ),
    browserFingerprint,
    deviceFingerprint: await keyFingerprint(proposal.devicePublicKey),
  }
  step('awaiting-confirm', {
    confirmCode: candidate.confirmCode,
    expiresAt: enrolled.expiresAt,
    browserFingerprint,
    deviceFingerprint: candidate.deviceFingerprint,
  })

  // The step that authorises everything after it, and either screen may carry it (RLY-5-23).
  //
  // Both windows show this same number from the moment the proposal is filed, and the person
  // compares them once. Whoever they say yes to — this dialog, or the app's window on the machine —
  // is the answer; asking for the second click adds no check, because neither screen has anything
  // to compare that the other did not already show.
  //
  // A caller with no `confirm` still gets nothing: "nobody was asked" must never read the same as
  // "somebody said yes", so the app's approval is only waited for when somebody is being asked here
  // too.
  let racing = true
  const confirmed = options.confirm
    ? await Promise.race([
        options.confirm(candidate),
        waitForAppApproval(
          deps,
          enrolled.pairingId,
          proposal.deviceKeyId,
          expiresAtMs,
          () => racing,
        ),
      ]).finally(() => {
        racing = false
      })
    : false
  if (!confirmed) {
    throw new PairingFailure(
      'NOT_CONFIRMED',
      'the codes were not confirmed, so nothing was registered',
    )
  }

  step('finalizing')
  const device = await deps.finalize(enrolled.pairingId, proposal.deviceKeyId)
  // The server was asked to bind the key the user just compared a code for. If it bound something
  // else and says so, that is the substitution design §7.2 rules out.
  if (!sameJwk(device.devicePublicKey, proposal.devicePublicKey)) {
    await revokeQuietly(deps, device.deviceId)
    throw new PairingFailure(
      'DEVICE_KEY_MISMATCH',
      'the server registered a different key than the one that was confirmed',
    )
  }

  const confirmedLocally = await completeWhenAppIsReady(
    deps,
    device.loopbackPort,
    enrolled.pairingId,
    identity.browserKeyId,
  )
  // The check the whole local path rests on. The server said this device has that public key; the
  // app on this machine says it holds this one. If they differ, the "device" on the list is not the
  // computer in front of the user — and since this registration has already been created, it is
  // revoked here rather than left live with a credential attached.
  if (!sameJwk(confirmedLocally.devicePublicJwk, device.devicePublicKey)) {
    await revokeQuietly(deps, device.deviceId)
    throw new PairingFailure(
      'DEVICE_KEY_MISMATCH',
      'the local app holds a different key than the server listed for this device',
    )
  }

  step('verifying', {
    confirmCode: candidate.confirmCode,
    browserFingerprint,
    deviceFingerprint: await keyFingerprint(confirmedLocally.devicePublicJwk),
  })

  step('connecting')
  try {
    await openSession(
      deps,
      deploymentId,
      identity,
      device.loopbackPort,
      confirmedLocally.devicePublicJwk,
    )
  } catch (e) {
    // A handshake the machine will not complete means the registration is not usable, and leaving it
    // on the server would leave its agent token with it.
    if (e instanceof PairingFailure && e.code === 'DEVICE_KEY_MISMATCH') {
      await revokeQuietly(deps, device.deviceId)
    }
    throw e
  }

  const paired: PairedDevice = {
    deploymentId,
    pairingId: enrolled.pairingId,
    deviceId: device.deviceId,
    loopbackPort: device.loopbackPort,
    devicePublicJwk: confirmedLocally.devicePublicJwk,
    browserKeyId: identity.browserKeyId,
  }
  savePairing(paired)
  step('done')
  return paired
}

/**
 * Undoes a registration this browser has decided not to trust.
 *
 * Best effort: the caller is already throwing, and a revocation that could not be delivered must not
 * replace the reason the user needs to see. The device list is where a leftover would show up, and
 * `DELETE /devices/:id` takes its agent token with it.
 */
async function revokeQuietly(deps: PairingDeps, deviceId: string): Promise<void> {
  try {
    await deps.revokeDevice(deviceId)
  } catch {
    // Reported by the failure that is already on its way up.
  }
}

/** Polls the proposal list until the app has offered a key, or the pairing runs out. */
async function waitForProposal(
  deps: PairingDeps,
  pairingId: string,
  expiresAtMs: number,
): Promise<PairingProposal> {
  for (;;) {
    const list = await deps.listProposals(pairingId)
    // The newest, because a retry after a dropped response replaces its own entry and anything else
    // in the list is a key this user is about to be shown a non-matching code for.
    const proposal = list.proposals?.[list.proposals.length - 1]
    if (proposal) return proposal

    // Checked after the attempt, so a proposal that lands on the deadline still counts.
    if (!Number.isFinite(expiresAtMs) || deps.now() >= expiresAtMs) {
      throw new PairingFailure('EXPIRED', 'the enrolment expired before the app proposed a key')
    }
    await deps.sleep(POLL_INTERVAL_MS)
  }
}

/**
 * The six digits this browser puts on screen (RLY-4-4, condition C3).
 *
 * A thin wrapper so there is exactly one place that decides *which* two keys go in: this browser's
 * own signing key — never one the server echoed back — and the device key named by the caller.
 */
async function confirmCodeFor(
  deploymentId: string,
  pairingId: string,
  identity: BrowserIdentity,
  devicePublicJwk: PublicJwk,
): Promise<string> {
  return sasCode(deploymentId, pairingId, identity.publicSignJwk, devicePublicJwk)
}

interface CompletedPairing {
  deviceId: string
  devicePublicJwk: PublicJwk
  protocolVersions: number[]
}

/**
 * How long the browser waits for the app to record the approval before calling the local check a
 * failure, and how often it asks. The app only writes the approval once it has collected its
 * credential from the server, so this window covers one poll of `/devices/pairings/:id/result`
 * plus the writing.
 */
const APP_RECORD_WAIT_MS = 60_000
const APP_RECORD_POLL_MS = 500
/** How many times an *unreadable* failure is retried before it is reported. See below. */
const OPAQUE_RETRIES = 3

/**
 * `completeOnLoopback`, but waiting for the app instead of racing it (RLY-5-21).
 *
 * Approving in the app and finalising in the browser happen at the same moment, and the app has
 * work to do afterwards — collect the credential, write the approval — before it can answer this
 * call at all. Until then the loopback says one of two things, both of which used to end the
 * registration on the spot:
 *
 *   `404 unknown-pairing`  the approval is not written yet
 *   `403 origin-rejected`  this is the first pairing, so the app does not know this server yet
 *
 * Neither is a refusal; both are "not yet". The user saw `이 컴퓨터의 앱에 연결하지 못했습니다`
 * while the app's own log said `paired with …` a moment later.
 */
async function completeWhenAppIsReady(
  deps: PairingDeps,
  port: number,
  pairingId: string,
  browserKeyId: string,
): Promise<CompletedPairing> {
  const deadline = deps.now() + APP_RECORD_WAIT_MS
  let opaqueLeft = OPAQUE_RETRIES
  for (;;) {
    try {
      return await completeOnLoopback(deps, port, pairingId, browserKeyId)
    } catch (e) {
      // `404 unknown-pairing` — not written yet. `403 origin-rejected` — a first pairing, so the
      // app does not know this server yet. Both wait out the whole deadline.
      const status = e instanceof PairingFailure ? e.detail.status : undefined
      const notYet = status === '404' || status === '403'
      // No status at all is the ambiguous one: a refused *preflight* reads exactly like an app that
      // is not running, because `fetch` reports both as an opaque network error. A few quick
      // retries cover the moment the app is still recording the approval; past that the honest
      // answer is the one the user needs — that nothing is listening — and it must not take a
      // minute to say so.
      const opaque = e instanceof PairingFailure && e.code === 'LOOPBACK_UNREACHABLE' && !status
      if (opaque && opaqueLeft > 0) {
        opaqueLeft -= 1
      } else if (!notYet || deps.now() >= deadline) {
        throw e
      }
      await deps.sleep(APP_RECORD_POLL_MS)
    }
  }
}

/** How often the browser looks to see whether the app's window was answered. */
const APP_APPROVAL_POLL_MS = 1000

/**
 * Resolves `true` once the app reports that a human approved on that machine, or `false` when the
 * ticket runs out (RLY-5-23).
 *
 * Never resolves `false` early: this races the user's click here, and a `false` would cancel a
 * registration they are still deciding about.
 */
async function waitForAppApproval(
  deps: PairingDeps,
  pairingId: string,
  deviceKeyId: string,
  expiresAtMs: number,
  stillWaiting: () => boolean,
): Promise<boolean> {
  for (;;) {
    // The race is over — the user answered here first. Without this the loop outlives the
    // registration it was helping with and keeps polling for the life of the page.
    if (!stillWaiting()) return false
    if (deps.now() >= expiresAtMs) return false
    await deps.sleep(APP_APPROVAL_POLL_MS)
    try {
      const list = await deps.listProposals(pairingId)
      const mine = list.proposals.find((p) => p.deviceKeyId === deviceKeyId)
      if (mine?.confirmedAt) return true
    } catch {
      // A failed poll is not an answer. The dialog is still on screen.
    }
  }
}

/** `POST /v1/pairings/complete` — asks the machine itself what key it holds. */
async function completeOnLoopback(
  deps: PairingDeps,
  port: number,
  pairingId: string,
  browserKeyId: string,
): Promise<CompletedPairing> {
  const body = await loopback<CompletedPairing>(deps, port, '/v1/pairings/complete', {
    pairingId,
    browserKeyId,
  })
  if (!body?.devicePublicJwk) {
    throw new PairingFailure('LOOPBACK_UNREACHABLE', 'the local app answered without a device key')
  }
  return body
}

/**
 * The authenticated key exchange (design §6 step 4), run here only to prove the app really has
 * this browser's key approved — a session nobody can open means the registration did not take.
 *
 * The session itself is dropped: `AgentTransport` (RLY-2-8) opens its own when a conversation
 * starts, and a session held open by a settings screen would idle out unused.
 */
async function openSession(
  deps: PairingDeps,
  deploymentId: string,
  identity: BrowserIdentity,
  port: number,
  devicePublicJwk: PublicJwk,
): Promise<void> {
  // Fresh per handshake and never stored (결함 6), the same as `RelayClient.negotiate` does it.
  const keyGeneration = takeKeyGeneration(deploymentId)
  const agreeKeys = await generateAgreementKey()
  const browserAgreePublicJwk = await exportPublicJwk(agreeKeys.publicKey)

  const challenge = await challengeAheadOfTheApp(deps, port, {
    deploymentId,
    browserKeyId: identity.browserKeyId,
    browserAgreePublicJwk,
    keyGeneration,
  })

  // One transcript per role (R-4); everything after the label is the same bytes.
  const transcript = (label: string) =>
    new Writer()
      .label(label)
      .str(deploymentId)
      .str(challenge.challengeId)
      .str(identity.browserKeyId)
      .bytes(unb64(challenge.serverNonce))
      .bytes(publicJwkToSec1(browserAgreePublicJwk))
      .bytes(publicJwkToSec1(challenge.deviceAgreePublicJwk))
      .u32(keyGeneration)
      .finish()

  // 결함 4 — the device's half. `devicePublicJwk` is the key `/v1/pairings/complete` just handed
  // back *and* the key the server listed for this device, already compared by the caller. A
  // challenge it did not sign is not this machine's.
  if (
    !(await verifiedByDevice(
      devicePublicJwk,
      transcript(CONNECT_LABEL_DEVICE),
      challenge.deviceSignature,
    ))
  ) {
    throw new PairingFailure(
      'DEVICE_KEY_MISMATCH',
      'the local app did not sign the connection challenge with the key it published',
    )
  }

  const signature = new Uint8Array(
    await crypto.subtle.sign(
      { name: 'ECDSA', hash: 'SHA-256' },
      identity.signKeys.privateKey,
      bs(transcript(CONNECT_LABEL_BROWSER)),
    ),
  )

  await loopback(deps, port, '/v1/connections/open', {
    challengeId: challenge.challengeId,
    browserSignature: b64(signature),
  })
}

interface ChallengeAnswer {
  challengeId: string
  serverNonce: string
  deviceAgreePublicJwk: PublicJwk
  deviceSignature?: string
}

/** How many times a refused generation is raised before the failure is the user's to see. */
const GENERATION_RETRIES = 5

/**
 * `POST /v1/connections/challenge`, raising `keyGeneration` when the app says it is not ahead.
 *
 * 결함 7 has the app refuse a generation that is not past the last one this browser key opened a
 * session under, and `session.rs` says in as many words that the browser answers by proposing a
 * higher one. That answer was never written: a first handshake straight after pairing met a counter
 * the app had already seen — a re-pair in the same app run reuses the browser key while the app
 * keeps its map — and the registration ended at `연결 실패 (단계: connecting)` even though it had in
 * fact succeeded, which is why reloading the page showed the computer connected.
 *
 * Raised one at a time rather than jumped: the app does not say what it last saw, and the realistic
 * gap is one or two. Five attempts and then the error stands, so a genuinely refusing app is not
 * hidden behind a loop.
 */
async function challengeAheadOfTheApp(
  deps: PairingDeps,
  port: number,
  request: {
    deploymentId: string
    browserKeyId: string
    browserAgreePublicJwk: PublicJwk
    keyGeneration: number
  },
): Promise<ChallengeAnswer> {
  let keyGeneration = request.keyGeneration
  for (let attempt = 0; ; attempt += 1) {
    try {
      return await loopback<ChallengeAnswer>(deps, port, '/v1/connections/challenge', {
        ...request,
        keyGeneration,
      })
    } catch (e) {
      const stale = e instanceof PairingFailure && e.detail.status === '409'
      if (!stale || attempt >= GENERATION_RETRIES) throw e
      // `take` both reads and records, so the next tab to negotiate starts above this one too.
      keyGeneration = takeKeyGeneration(request.deploymentId)
    }
  }
}

/** ECDSA P-256/SHA-256 over the connect transcript, 64-byte r‖s. Absent or malformed is `false`. */
async function verifiedByDevice(
  devicePublicJwk: PublicJwk,
  payload: Uint8Array,
  signature: string | undefined,
): Promise<boolean> {
  if (!signature) return false
  try {
    const raw = unb64(signature)
    if (raw.length !== 64) return false
    const key = await importVerifyKey(devicePublicJwk)
    return await crypto.subtle.verify(
      { name: 'ECDSA', hash: 'SHA-256' },
      key,
      bs(raw),
      bs(payload),
    )
  } catch {
    return false
  }
}

/** One POST to the loopback API, with its two failure modes kept apart. */
async function loopback<T>(
  deps: PairingDeps,
  port: number,
  path: string,
  body: unknown,
): Promise<T> {
  let response: Response
  try {
    response = await deps.fetch(`http://127.0.0.1:${port}${path}`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    })
  } catch (e) {
    // Blocked by the browser (local network permission, mixed content, CSP `connect-src`) or the
    // app is not running. Design §6 asks that the reason be shown rather than swallowed.
    throw new PairingFailure('LOOPBACK_UNREACHABLE', String((e as Error)?.message ?? e))
  }
  if (!response.ok) {
    // 403/404 here mean the app does not recognise this registration — a stale port from an older
    // pairing, most often. Everything else is the app refusing, which is not a network problem.
    const code: PairingErrorCode =
      path === '/v1/pairings/complete' ? 'LOOPBACK_UNREACHABLE' : 'SESSION_REFUSED'
    throw new PairingFailure(code, `the local app refused ${path} (${response.status})`, {
      status: String(response.status),
    })
  }
  return (await response.json()) as T
}

function sameJwk(a: PublicJwk | undefined, b: PublicJwk | undefined): boolean {
  return !!a && !!b && a.kty === b.kty && a.crv === b.crv && a.x === b.x && a.y === b.y
}

// ---------------------------------------------------------------------------
// The real dependencies
// ---------------------------------------------------------------------------

/** The halves that do not depend on the API client, so the store only has to supply three calls. */
export function browserPairingDeps(): Pick<
  PairingDeps,
  'origin' | 'identity' | 'openLink' | 'fetch' | 'now' | 'sleep'
> {
  return {
    origin: window.location.origin,
    identity: getOrCreateIdentity,
    // `location.href` rather than `window.open`: a custom scheme opens no window, and a popup
    // blocker would eat the navigation.
    openLink: (url) => {
      window.location.href = url
    },
    fetch: (...args) => fetch(...args),
    now: () => Date.now(),
    sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
  }
}

/** A short, honest name for this browser, for the server's device list. */
export function browserLabel(userAgent: string = navigator.userAgent): string {
  const browser = /Edg\//.test(userAgent)
    ? 'Edge'
    : /Chrome\//.test(userAgent)
      ? 'Chrome'
      : /Firefox\//.test(userAgent)
        ? 'Firefox'
        : /Safari\//.test(userAgent)
          ? 'Safari'
          : 'Browser'
  const platform = /Mac/.test(userAgent)
    ? 'macOS'
    : /Windows/.test(userAgent)
      ? 'Windows'
      : /Linux/.test(userAgent)
        ? 'Linux'
        : ''
  return platform ? `${browser} · ${platform}` : browser
}
