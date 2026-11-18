// RLY-2-4 / RLY-4-11 — the browser half of connection registration (design §6 steps 1–4).
//
// Six properties, and every one of them is a refusal or a shape rather than happy-path plumbing:
//
//  - a page that is not the deployment origin never starts an enrolment (D8),
//  - the deep link carries the registration id and the server, and *nothing else* — no token and
//    not the confirm code (design §6 step 2),
//  - the browser waits for a *proposal* and derives the code from it, so the user compares two live
//    values before anything is registered,
//  - **nothing is finalised without the user's answer** — this is the browser's half of RLY-4-11,
//    and the reason a stolen pairing id now buys a proposal and stops,
//  - a caller that wires no confirmation gets a refusal rather than an unattended registration,
//  - a device whose key the local app does not hold is refused *and revoked*, where the same check
//    used to detect the swap and leave the registration live (검토 D1).
//
// The server calls and the loopback `fetch` are injected, which is what lets this run under node
// with real WebCrypto and no browser (D7).

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import {
  KEY_GENERATION_STORAGE_PREFIX,
  PairingFailure,
  buildPairLink,
  browserLabel,
  forgetPairing,
  startPairing,
  takeKeyGeneration,
  type PairingCandidate,
  type PairingDeps,
} from './pairing'
import {
  exportPublicJwk,
  generateAgreementKey,
  generateIdentity,
  b64,
  publicJwkToSec1,
  type PublicJwk,
} from './crypto/keys'
import { Writer, bs } from './crypto/wire'
import type { BrowserIdentity } from './crypto/identityStore'

const DEPLOYMENT = 'https://issue.example-a.test'
const BROWSER_KEY_ID = 'brw_19CAqY3_VUp3r-nz-R9mxA'
const PAIRING_ID = 'pair_eBDSuDrJ2V6vMAmsykyHJg'
const DEVICE_ID = 'dev_5BsJZSPshSbKBs11uZRzuQ'
const PORT = 27411

async function browserIdentity(): Promise<BrowserIdentity> {
  const signKeys = await generateIdentity()
  return {
    browserKeyId: BROWSER_KEY_ID,
    signKeys,
    publicSignJwk: await exportPublicJwk(signKeys.publicKey),
  }
}

/**
 * The private halves of the keys `someDeviceKey` handed out, by `x` coordinate.
 *
 * The app signs the connection challenge with its identity key now (RLY-4-1 결함 4), so the harness
 * has to be able to sign as whichever key a test says the machine holds. Keeping the pair here
 * rather than threading it through every call site is what keeps those tests about the one thing
 * each of them is about.
 */
const deviceSigners = new Map<string, CryptoKey>()

/** A P-256 public key standing in for the relay app's identity key. */
async function someDeviceKey(): Promise<PublicJwk> {
  const pair = await generateIdentity()
  const jwk = await exportPublicJwk(pair.publicKey)
  deviceSigners.set(jwk.x, pair.privateKey)
  return jwk
}

/** The name the server files a proposal under: the full digest of the key, not a truncation. */
function keyIdOf(jwk: PublicJwk): string {
  return `dk_${jwk.x}`
}

interface Harness {
  deps: PairingDeps
  opened: string[]
  loopbackCalls: string[]
  enrolls: number
  /** Every `deviceKeyId` the browser asked the server to finalise. */
  finalized: string[]
  /** Every device the browser asked the server to revoke (RLY-4-11's undo path). */
  revoked: string[]
  /** What the user was asked to confirm, in order. */
  asked: PairingCandidate[]
}

/**
 * One run's worth of dependencies. `deviceKeyOnServer` is what `GET /devices` reports and
 * `deviceKeyOnLoopback` is what the machine itself claims — equal in every test but the mismatch
 * one, which is the whole point of the comparison.
 */
async function harness(options: {
  /** How many times `/v1/pairings/complete` answers "not yet" before it works. */
  completeNotReadyTimes?: number
  /** After how many proposal polls the app reports that a human approved on the machine. */
  confirmedByAppAfterPolls?: number
  /** How many times the app refuses the proposed `keyGeneration` before accepting one. */
  staleGenerations?: number
  identity: BrowserIdentity
  deviceKeyOnServer: PublicJwk
  deviceKeyOnLoopback: PublicJwk
  /**
   * What the app does with the challenge transcript (결함 4). `'device'` signs it with the key the
   * loopback published — the honest case — `'wrong'` signs with a key nobody registered, and
   * `'none'` answers without a signature at all.
   */
  signChallenge?: 'device' | 'wrong' | 'none'
  /** How many polls answer with nothing before the app's proposal appears. */
  pollsBeforeApproval?: number
  /** What the server binds, if it does not bind the key that was proposed and confirmed. */
  deviceKeyRegistered?: PublicJwk
  origin?: string
  now?: () => number
}): Promise<Harness> {
  const deviceAgree = await generateAgreementKey()
  const opened: string[] = []
  const loopbackCalls: string[] = []
  let notReadyLeft = options.completeNotReadyTimes ?? 0
  let staleGenerations = options.staleGenerations ?? 0
  const finalized: string[] = []
  const revoked: string[] = []
  const asked: PairingCandidate[] = []
  let enrolls = 0
  let polls = 0

  const deps: PairingDeps = {
    origin: options.origin ?? DEPLOYMENT,
    manifest: async () => ({
      relay: { enabled: true, protocolVersions: [1], deploymentOrigin: DEPLOYMENT },
    }),
    enroll: async () => {
      enrolls += 1
      return {
        pairingId: PAIRING_ID,
        confirmCode: '048213',
        expiresAt: new Date(Date.now() + 5 * 60 * 1000).toISOString(),
        deploymentOrigin: DEPLOYMENT,
      }
    },
    // RLY-4-11: the app proposes and the browser polls for the proposal, not for a device — there
    // is no device until this browser finalises one.
    listProposals: async () => {
      polls += 1
      const expiresAt = new Date(Date.now() + 5 * 60 * 1000).toISOString()
      if (polls <= (options.pollsBeforeApproval ?? 0)) {
        return { pairingId: PAIRING_ID, expiresAt, browserKeyId: BROWSER_KEY_ID, proposals: [] }
      }
      return {
        pairingId: PAIRING_ID,
        expiresAt,
        browserKeyId: BROWSER_KEY_ID,
        proposals: [
          {
            deviceKeyId: keyIdOf(options.deviceKeyOnServer),
            devicePublicKey: options.deviceKeyOnServer,
            deviceName: 'Alice MacBook',
            loopbackPort: PORT,
            protocolVersions: [1],
            proposedAt: '2026-09-13T00:00:00.000Z',
            // The app's window answered, after this many polls (RLY-5-23).
            confirmedAt:
              options.confirmedByAppAfterPolls !== undefined &&
              polls > options.confirmedByAppAfterPolls
                ? '2026-09-13T00:00:01.000Z'
                : null,
          },
        ],
      }
    },
    finalize: async (_pairingId, deviceKeyId) => {
      finalized.push(deviceKeyId)
      const bound = options.deviceKeyRegistered ?? options.deviceKeyOnServer
      return {
        deviceId: DEVICE_ID,
        devicePublicKey: bound,
        deviceKeyId: keyIdOf(bound),
        loopbackPort: PORT,
        browserKeyId: BROWSER_KEY_ID,
      }
    },
    revokeDevice: async (deviceId) => {
      revoked.push(deviceId)
    },
    identity: async () => options.identity,
    openLink: (url) => opened.push(url),
    fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input)
      loopbackCalls.push(url)
      if (url.endsWith('/v1/pairings/complete')) {
        // The app has not written the approval yet. `completeNotReadyTimes` of these come first,
        // which is what a real first pairing looks like — see the retry test.
        if (notReadyLeft > 0) {
          notReadyLeft -= 1
          // Three shapes of "not yet": the two statuses, and the refused *preflight*, which reaches
          // the page as a network error with no status at all.
          if (notReadyLeft % 3 === 0) throw new TypeError('Failed to fetch')
          return new Response('{}', { status: notReadyLeft % 3 === 1 ? 404 : 403 })
        }
        return jsonResponse({
          deviceId: DEVICE_ID,
          devicePublicJwk: options.deviceKeyOnLoopback,
          protocolVersions: [1],
        })
      }
      if (url.endsWith('/v1/connections/challenge')) {
        // The app refuses a generation it has already seen (결함 7). A re-pair in the same app run
        // reuses the browser key while the app keeps its map, so the first try after pairing meets
        // exactly this.
        if (staleGenerations > 0) {
          staleGenerations -= 1
          return new Response('{}', { status: 409 })
        }
        const challengeId = 'chl_8Tdjvus_SJ8G80rLWleiEA'
        const nonce = new Uint8Array(32).fill(7)
        const deviceAgreeJwk = await exportPublicJwk(deviceAgree.publicKey)
        // The browser's agreement key is ephemeral now (결함 6), so the transcript has to be built
        // from what this request carried rather than from the identity.
        const request = JSON.parse(String(init?.body ?? '{}')) as {
          browserAgreePublicJwk: PublicJwk
          keyGeneration: number
        }
        const mode = options.signChallenge ?? 'device'
        const signer =
          mode === 'wrong'
            ? (await generateIdentity()).privateKey
            : deviceSigners.get(options.deviceKeyOnLoopback.x)!
        // R-4 — the app signs the challenge under the `:device` label; `openSession` verifies it
        // against that one and signs `/open` under `:browser`.
        const transcript = new Writer()
          .label('SITKRELAY-CONNECT-v1:device')
          .str(DEPLOYMENT)
          .str(challengeId)
          .str(BROWSER_KEY_ID)
          .bytes(nonce)
          .bytes(publicJwkToSec1(request.browserAgreePublicJwk))
          .bytes(publicJwkToSec1(deviceAgreeJwk))
          .u32(request.keyGeneration)
          .finish()
        const deviceSignature = b64(
          new Uint8Array(
            await crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, signer, bs(transcript)),
          ),
        )
        return jsonResponse({
          challengeId,
          serverNonce: b64(nonce),
          deviceAgreePublicJwk: deviceAgreeJwk,
          ...(mode === 'none' ? {} : { deviceSignature }),
        })
      }
      if (url.endsWith('/v1/connections/open')) {
        return jsonResponse({ sessionId: 'ses_8Tdjvus_SJ8G80rLWleiEA', deviceId: DEVICE_ID })
      }
      throw new Error(`unexpected loopback call: ${url}`)
    }) as unknown as typeof fetch,
    now: options.now ?? (() => Date.now()),
    sleep: async () => {},
  }

  return {
    deps,
    opened,
    loopbackCalls,
    finalized,
    revoked,
    asked,
    get enrolls() {
      return enrolls
    },
  }
}

/** The honest user: looks at both screens, says the codes match. */
function confirming(h: Harness) {
  return async (candidate: PairingCandidate) => {
    h.asked.push(candidate)
    return true
  }
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  })
}

describe('startPairing', () => {
  it('refuses a page that is not the deployment origin before any request', async () => {
    const identity = await browserIdentity()
    const key = await someDeviceKey()
    const h = await harness({
      identity,
      deviceKeyOnServer: key,
      deviceKeyOnLoopback: key,
      origin: 'https://issue.example-b.test',
    })
    const enroll = vi.spyOn(h.deps, 'enroll')

    await expect(
      startPairing(h.deps, { remember: false, confirm: confirming(h) }),
    ).rejects.toMatchObject({
      code: 'ORIGIN_MISMATCH',
      // Both values, because only the user can tell which of the two is the wrong one.
      detail: { origin: 'https://issue.example-b.test', deploymentOrigin: DEPLOYMENT },
    })
    expect(enroll).not.toHaveBeenCalled()
    expect(h.opened).toEqual([])
  })

  it('refuses a server with the relay switched off', async () => {
    const identity = await browserIdentity()
    const key = await someDeviceKey()
    const h = await harness({ identity, deviceKeyOnServer: key, deviceKeyOnLoopback: key })
    h.deps.manifest = async () => ({
      relay: { enabled: false, protocolVersions: [1], deploymentOrigin: DEPLOYMENT },
    })

    await expect(
      startPairing(h.deps, { remember: false, confirm: confirming(h) }),
    ).rejects.toMatchObject({ code: 'RELAY_DISABLED' })
  })

  it('puts only the registration id and the server in the deep link', async () => {
    const identity = await browserIdentity()
    const key = await someDeviceKey()
    const h = await harness({ identity, deviceKeyOnServer: key, deviceKeyOnLoopback: key })

    await startPairing(h.deps, { remember: false, confirm: confirming(h) })

    expect(h.opened).toHaveLength(1)
    const url = h.opened[0]!
    expect(url.startsWith('sitk://pair?')).toBe(true)

    const query = new URLSearchParams(url.slice('sitk://pair?'.length))
    expect([...query.keys()].sort()).toEqual(['deployment', 'pairingId'])
    expect(query.get('pairingId')).toBe(PAIRING_ID)
    expect(query.get('deployment')).toBe(DEPLOYMENT)

    // Design §6 step 2: no long-lived token, no command, and not the confirm code — the app reads
    // that from the server with its own login.
    expect(url).not.toContain('048213')
    expect(url.toLowerCase()).not.toContain('token')
    expect(url.toLowerCase()).not.toContain('code')
  })

  it('waits for a proposal, asks the user, then finalises, verifies and connects', async () => {
    const identity = await browserIdentity()
    const key = await someDeviceKey()
    const h = await harness({
      identity,
      deviceKeyOnServer: key,
      deviceKeyOnLoopback: key,
      pollsBeforeApproval: 2,
    })
    const steps: string[] = []

    const paired = await startPairing(h.deps, {
      remember: true,
      confirm: confirming(h),
      onStep: (step) => steps.push(step),
    })

    expect(paired).toMatchObject({
      deploymentId: DEPLOYMENT,
      deviceId: DEVICE_ID,
      loopbackPort: PORT,
      browserKeyId: BROWSER_KEY_ID,
    })
    expect(paired.devicePublicJwk).toEqual(key)
    expect(steps).toEqual([
      'checking',
      'enrolling',
      'confirming',
      'awaiting-confirm',
      'finalizing',
      'verifying',
      'connecting',
      'done',
    ])

    // The user was asked once, about the key that was proposed, with the code this browser derived
    // from it and its own signing key — never a code the server handed over (RLY-4-4, C3).
    expect(h.asked).toHaveLength(1)
    expect(h.asked[0]!.proposal.devicePublicKey).toEqual(key)
    expect(h.asked[0]!.confirmCode).toMatch(/^\d{6}$/)
    expect(h.asked[0]!.deviceFingerprint).toHaveLength(8)
    expect(h.asked[0]!.browserFingerprint).toHaveLength(8)
    // And the registration named the proposal the user confirmed, not "whichever was newest".
    expect(h.finalized).toEqual([h.asked[0]!.proposal.deviceKeyId])
    expect(h.revoked).toEqual([])
    // The out-of-band key check happens before the handshake, not after it.
    expect(h.loopbackCalls.map((url) => new URL(url).pathname)).toEqual([
      '/v1/pairings/complete',
      '/v1/connections/challenge',
      '/v1/connections/open',
    ])
  })

  // RLY-4-1 결함 4. `/v1/pairings/complete` says which key the machine *claims*; the challenge
  // signature is the machine *proving* it holds the private half. Without the second step the whole
  // local check is a value a compromised server could have chosen.
  it.each([
    ['a signature from another key', 'wrong' as const],
    ['no signature at all', 'none' as const],
  ])('refuses to open a session when the challenge carries %s', async (_label, signChallenge) => {
    const identity = await browserIdentity()
    const key = await someDeviceKey()
    const h = await harness({
      identity,
      deviceKeyOnServer: key,
      deviceKeyOnLoopback: key,
      signChallenge,
    })

    await expect(
      startPairing(h.deps, { remember: false, confirm: confirming(h) }),
    ).rejects.toMatchObject({ code: 'DEVICE_KEY_MISMATCH' })
    // It stops *before* `/open`: nothing about this browser was handed to whatever answered.
    expect(h.loopbackCalls.map((url) => new URL(url).pathname)).toEqual([
      '/v1/pairings/complete',
      '/v1/connections/challenge',
    ])
    // And the registration it had just created does not survive the refusal — before RLY-4-11 this
    // was the shape of 검토 D1's leftover: a live device with a live agent token nobody revoked.
    expect(h.revoked).toEqual([DEVICE_ID])
  })

  it('gives up when the enrolment expires before the app proposes a key', async () => {
    const identity = await browserIdentity()
    const key = await someDeviceKey()
    const h = await harness({
      identity,
      deviceKeyOnServer: key,
      deviceKeyOnLoopback: key,
      pollsBeforeApproval: 99,
      // Well past the five-minute ticket. A link left open in a tab is not a standing invitation.
      now: () => Date.now() + 10 * 60 * 1000,
    })

    await expect(
      startPairing(h.deps, { remember: false, confirm: confirming(h) }),
    ).rejects.toMatchObject({ code: 'EXPIRED' })
    expect(h.loopbackCalls).toEqual([])
    expect(h.asked).toEqual([])
    expect(h.finalized).toEqual([])
  })

  it('refuses a device whose key the local app does not hold, and revokes it', async () => {
    // The case design §2 rules out: the server says "this device is yours" and hands over a public
    // key, but the app on this machine holds a different one. Seeing the device on the list is not
    // evidence that it is this computer.
    const identity = await browserIdentity()
    const h = await harness({
      identity,
      deviceKeyOnServer: await someDeviceKey(),
      deviceKeyOnLoopback: await someDeviceKey(),
    })

    await expect(
      startPairing(h.deps, { remember: false, confirm: confirming(h) }),
    ).rejects.toBeInstanceOf(PairingFailure)
    await expect(
      startPairing(h.deps, { remember: false, confirm: confirming(h) }).catch(
        (e) => (e as PairingFailure).code,
      ),
    ).resolves.toBe('DEVICE_KEY_MISMATCH')

    // No session was opened with it.
    expect(h.loopbackCalls.every((url) => url.endsWith('/v1/pairings/complete'))).toBe(true)
    // RLY-4-11: detection now costs the registration its life. Twice, because the run above ran the
    // whole flow twice.
    expect(h.revoked).toEqual([DEVICE_ID, DEVICE_ID])
  })

  // RLY-4-11, and the browser's half of 검토 D1. The pairing id buys a proposal; **this** is what
  // buys a registration, and it is the one thing an attacker holding the id cannot supply.
  it('registers nothing when the user does not confirm the codes', async () => {
    const identity = await browserIdentity()
    const key = await someDeviceKey()
    const h = await harness({ identity, deviceKeyOnServer: key, deviceKeyOnLoopback: key })

    await expect(
      startPairing(h.deps, {
        remember: false,
        confirm: async (candidate) => {
          h.asked.push(candidate)
          // The two screens showed different numbers.
          return false
        },
      }),
    ).rejects.toMatchObject({ code: 'NOT_CONFIRMED' })

    expect(h.asked).toHaveLength(1)
    // Nothing was finalised, so there is nothing to revoke either: the refusal happens before a
    // device exists rather than after one does.
    expect(h.finalized).toEqual([])
    expect(h.revoked).toEqual([])
    expect(h.loopbackCalls).toEqual([])
  })

  it('refuses rather than finalising unasked when no confirmation is wired', async () => {
    // "Nobody was asked" must never read the same as "somebody said yes" — a caller that forgot the
    // question is a caller whose users never saw it.
    const identity = await browserIdentity()
    const key = await someDeviceKey()
    const h = await harness({ identity, deviceKeyOnServer: key, deviceKeyOnLoopback: key })

    await expect(startPairing(h.deps, { remember: false })).rejects.toMatchObject({
      code: 'NOT_CONFIRMED',
    })
    expect(h.finalized).toEqual([])
  })

  it('refuses and revokes when the server binds a key other than the one confirmed', async () => {
    // The substitution design §7.2 rules out, on the one call that creates something. The user
    // compared a code for one key; if the server answers with another, the comparison authorised a
    // registration that is not the one that exists.
    const identity = await browserIdentity()
    const proposed = await someDeviceKey()
    const h = await harness({
      identity,
      deviceKeyOnServer: proposed,
      deviceKeyOnLoopback: proposed,
      deviceKeyRegistered: await someDeviceKey(),
    })

    await expect(
      startPairing(h.deps, { remember: false, confirm: confirming(h) }),
    ).rejects.toMatchObject({ code: 'DEVICE_KEY_MISMATCH' })
    expect(h.revoked).toEqual([DEVICE_ID])
    // It never reached the machine: the swap is caught on the server's own answer.
    expect(h.loopbackCalls).toEqual([])
  })

  it('reports a loopback the browser could not reach rather than hiding it', async () => {
    const identity = await browserIdentity()
    const key = await someDeviceKey()
    const h = await harness({ identity, deviceKeyOnServer: key, deviceKeyOnLoopback: key })
    h.deps.fetch = (async () => {
      throw new TypeError('Failed to fetch')
    }) as unknown as typeof fetch

    await expect(
      startPairing(h.deps, { remember: false, confirm: confirming(h) }),
    ).rejects.toMatchObject({ code: 'LOOPBACK_UNREACHABLE' })
  })
})

describe('buildPairLink', () => {
  it('percent-encodes the origin so the scheme and slashes survive the query', () => {
    const url = buildPairLink(PAIRING_ID, 'http://localhost:5173')
    expect(url).toBe(
      `sitk://pair?pairingId=${PAIRING_ID}&deployment=http%3A%2F%2Flocalhost%3A5173`,
    )
    expect(new URLSearchParams(url.split('?')[1]).get('deployment')).toBe('http://localhost:5173')
  })
})

describe('browserLabel', () => {
  it('names the browser and the platform, and never guesses beyond them', () => {
    expect(browserLabel('Mozilla/5.0 (Macintosh) Chrome/141.0 Safari/537.36')).toBe('Chrome · macOS')
    expect(browserLabel('Mozilla/5.0 (Windows NT 10.0) Firefox/131.0')).toBe('Firefox · Windows')
    expect(browserLabel('something else entirely')).toBe('Browser')
  })
})

// RLY-4-1 결함 7. The app refuses a challenge whose `keyGeneration` is not ahead of the last one that
// opened a session for this browser key, so the browser cannot keep the number in a field: a reloaded
// tab would propose 0 again and be told 409 for the rest of the app's run.
describe('takeKeyGeneration', () => {
  const store = new Map<string, string>()

  beforeEach(() => {
    store.clear()
    vi.stubGlobal('localStorage', {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => void store.set(k, v),
      removeItem: (k: string) => void store.delete(k),
    })
  })

  afterEach(() => vi.unstubAllGlobals())

  it('hands out a higher number every time, across reloads and tabs', () => {
    expect(takeKeyGeneration(DEPLOYMENT)).toBe(0)
    expect(takeKeyGeneration(DEPLOYMENT)).toBe(1)
    expect(takeKeyGeneration(DEPLOYMENT)).toBe(2)
    // Written down, not held in memory — which is what survives the reload.
    expect(store.get(`${KEY_GENERATION_STORAGE_PREFIX}${DEPLOYMENT}`)).toBe('3')
  })

  it('counts per deployment (D8) and keeps counting when the pairing is forgotten', () => {
    takeKeyGeneration(DEPLOYMENT)
    takeKeyGeneration(DEPLOYMENT)
    expect(takeKeyGeneration('https://issue.example-b.test')).toBe(0)

    // A remembered browser key is reused by the next pairing, and the app still holds the last
    // generation that key opened a session under — starting over at 0 is refused with 409.
    forgetPairing(DEPLOYMENT)
    expect(takeKeyGeneration(DEPLOYMENT)).toBe(2)
    expect(takeKeyGeneration('https://issue.example-b.test')).toBe(1)
  })

  it('is 0 in a profile that allows no storage, rather than throwing', () => {
    vi.stubGlobal('localStorage', {
      getItem: () => {
        throw new Error('storage denied')
      },
      setItem: () => {
        throw new Error('storage denied')
      },
      removeItem: () => {},
    })
    expect(takeKeyGeneration(DEPLOYMENT)).toBe(0)
  })
})

describe('waiting for the app to record the approval (RLY-5-21)', () => {
  it('keeps asking while the loopback says "not yet" instead of ending the pairing', async () => {
    // Approving in the app and finalising in the browser happen at the same moment, but the app
    // still has to collect its credential and write the approval. Until it has, the loopback
    // answers 404 (not written) or 403 (first pairing, so the server is not known to it yet).
    // Both used to end the registration with "이 컴퓨터의 앱에 연결하지 못했습니다" while the app
    // logged `paired with …` a moment later.
    const identity = await browserIdentity()
    const key = await someDeviceKey()
    const h = await harness({
      identity,
      deviceKeyOnServer: key,
      deviceKeyOnLoopback: key,
      completeNotReadyTimes: 4,
    })

    const device = await startPairing(h.deps, { remember: true, confirm: confirming(h) })

    expect(device.deviceId).toBe(DEVICE_ID)
    const completes = h.loopbackCalls.filter((url) => url.endsWith('/v1/pairings/complete'))
    expect(completes).toHaveLength(5)
  })

  it('gives up once the wait is spent, rather than asking for ever', async () => {
    const identity = await browserIdentity()
    const key = await someDeviceKey()
    // Never ready: the app really is not there.
    const h = await harness({
      identity,
      deviceKeyOnServer: key,
      deviceKeyOnLoopback: key,
      completeNotReadyTimes: Number.MAX_SAFE_INTEGER,
    })
    // `now` runs past the deadline on the second look, so the loop ends without a real wait.
    let clock = 0
    h.deps.now = () => (clock += 40_000)

    await expect(
      startPairing(h.deps, { remember: true, confirm: confirming(h) }),
    ).rejects.toMatchObject({ code: 'LOOPBACK_UNREACHABLE' })
  })
})

describe('either screen may answer (RLY-5-23)', () => {
  it('finalises when the app reports the approval, without a second click here', async () => {
    // Both windows show the same code from the moment the proposal is filed. The person compared
    // them once, on the machine, and said yes there.
    const identity = await browserIdentity()
    const key = await someDeviceKey()
    const h = await harness({
      identity,
      deviceKeyOnServer: key,
      deviceKeyOnLoopback: key,
      // The app answers its window a moment later; this browser is never clicked.
      confirmedByAppAfterPolls: 2,
    })

    const device = await startPairing(h.deps, {
      remember: true,
      // Never resolves: nobody touches this dialog.
      confirm: () => new Promise<boolean>(() => {}),
    })

    expect(device.deviceId).toBe(DEVICE_ID)
    expect(h.finalized).toEqual([keyIdOf(key)])
  })

  it('still refuses a caller that asks nobody', async () => {
    // RLY-4-11's line, unchanged: with no one being asked here, the app's approval is not waited
    // for either, and an unattended caller finalises nothing.
    const identity = await browserIdentity()
    const key = await someDeviceKey()
    const h = await harness({
      identity,
      deviceKeyOnServer: key,
      deviceKeyOnLoopback: key,
      confirmedByAppAfterPolls: 1,
    })

    await expect(startPairing(h.deps, { remember: true })).rejects.toMatchObject({
      code: 'NOT_CONFIRMED',
    })
    expect(h.finalized).toEqual([])
  })
})

describe('a keyGeneration the app has already seen (RLY-5-38)', () => {
  it('proposes a higher one instead of ending the registration', async () => {
    // `session.rs` refuses a generation that is not ahead and says the browser answers with a
    // higher one. It did not: the handshake straight after pairing died at `connecting`, and the
    // user saw 연결 실패 for a registration that had actually succeeded — reloading showed it
    // connected, which is the tell.
    const identity = await browserIdentity()
    const key = await someDeviceKey()
    const h = await harness({
      identity,
      deviceKeyOnServer: key,
      deviceKeyOnLoopback: key,
      staleGenerations: 2,
    })

    const device = await startPairing(h.deps, { remember: true, confirm: confirming(h) })

    expect(device.deviceId).toBe(DEVICE_ID)
    const challenges = h.loopbackCalls.filter((url) => url.endsWith('/v1/connections/challenge'))
    expect(challenges).toHaveLength(3)
  })

  it('gives up if the app keeps refusing, rather than looping', async () => {
    const identity = await browserIdentity()
    const key = await someDeviceKey()
    const h = await harness({
      identity,
      deviceKeyOnServer: key,
      deviceKeyOnLoopback: key,
      staleGenerations: Number.MAX_SAFE_INTEGER,
    })

    await expect(
      startPairing(h.deps, { remember: true, confirm: confirming(h) }),
    ).rejects.toMatchObject({ code: 'SESSION_REFUSED' })
  })
})
