// A stand-in for the relay app, on the other side of `fetch` (RLY-2-9 tests).
//
// Not a mock of the client's own calls: it runs the *real* handshake and the *real* AEAD, with the
// same modules the Rust side is checked against (app/spike/crypto/vectors*.json). That is the
// point — a test that stubbed `seal` would pass while the browser sent something the app cannot
// open, which is exactly the failure the protocol contract exists to catch.
//
// Lives outside a `.test.ts` file because two test files need it. Nothing imports it from app
// code, so it is never bundled.

import { seal, open as openAead, type EnvelopeHeader } from './crypto/envelope'
import { verifyCommand, type CommandBinding } from './crypto/identity'
import {
  b64,
  exportPublicJwk,
  generateAgreementKey,
  generateIdentity,
  importPeerAgreementKey,
  importVerifyKey,
  publicJwkToSec1,
  unb64,
  type PublicJwk,
} from './crypto/keys'
import { deriveSessionKeys, keyForDirection, type SessionKeys } from './crypto/session'
import { Writer, bs } from './crypto/wire'
import type { BrowserIdentity } from './crypto/identityStore'
import type { PairedDevice } from './pairing'
import { PROTOCOL_VERSION, type CommandFrame, type InnerCommand, type OuterEnvelope } from './protocol'
// The app's own feature table, written by `app/src-tauri/src/base/capabilities.rs` (RLY-3-11).
//
// This used to be a hand-written object below, and RLY-3-10 found it disagreeing with the app on six
// keys — `runnerDiscovery`, `settings` and `quickChat` were simply absent, and `attachments`,
// `triggers` and `projects` had the opposite value. So the double answered `projects: unsupported`
// while the app answered `direct`, and `LocalRelayTransport.test.ts` asserted the double's answer —
// which is how a false capability shipped with a passing test (defect D-2). The table is imported,
// not copied: there is no second place left to be wrong.
//
// Outside `web/` because the app is where the answer is decided. This module is test-only and never
// bundled (see the header), so reaching across the repo costs the app nothing.
import capabilityFixture from '../../../../protocol/fixtures/capabilities/capabilities.json'

const CONNECT_LABEL_DEVICE = 'SITKRELAY-CONNECT-v1:device'
const CONNECT_LABEL_BROWSER = 'SITKRELAY-CONNECT-v1:browser'

/**
 * What `GET /v1/capabilities` answers, feature for feature, as the shipped app answers it.
 *
 * Exported so a test can assert against it by name rather than re-reading the file.
 */
export const RELAY_LOCAL_CAPABILITIES: Readonly<Record<string, string>> = Object.freeze({
  ...capabilityFixture.features,
})

export interface StubRoute {
  /** Matched against `method + ' ' + pathname` (query stripped), by prefix. */
  match: string
  run: (request: { path: string; query: URLSearchParams; body: unknown }) => Promise<{
    status?: number
    /** Returned as-is. Use `device.sealEvent(...)` to build a sealed body. */
    body?: unknown
  }>
}

export interface DeviceDoubleOptions {
  deploymentId?: string
  deviceId?: string
  loopbackPort?: number
  pairingId?: string
  nowMs?: number
}

export class DeviceDouble {
  readonly deploymentId: string
  readonly deviceId: string
  readonly pairingId: string
  readonly loopbackPort: number
  nowMs: number

  identity!: BrowserIdentity
  pairing!: PairedDevice
  /**
   * The device's own long-term identity key — the one `pairing.devicePublicJwk` names.
   *
   * It exists because the app now signs the challenge transcript with it and the browser refuses a
   * handshake that is not signed (RLY-4-1 결함 4). Before that this double had no device key at all
   * and `pairing.devicePublicJwk` was, misleadingly, the *browser's* signing key.
   */
  deviceSignKeys!: CryptoKeyPair

  /** Command frames the browser posted, in order, with the plaintext already opened. */
  readonly received: { path: string; frame: CommandFrame; inner: InnerCommand }[] = []
  /** How many times the handshake ran. The 401 test counts it. */
  openCount = 0
  /** Set by a test to make every session-bound route answer 401. */
  refuseSession = false

  private agree!: CryptoKeyPair
  private deviceAgreePublicJwk!: PublicJwk
  /** The browser's agreement key for the current handshake, taken from the challenge request body:
   *  it is ephemeral now (결함 6) and no longer part of the browser identity. */
  private browserAgreePublicJwk!: PublicJwk
  private challengeNonce = new Uint8Array(16)
  private challengeId = 'chl_test'
  private keys: SessionKeys | null = null
  private keyGeneration = 0
  private sessionId = ''
  private outboundSeq = 0
  private readonly stubs: StubRoute[] = []

  constructor(options: DeviceDoubleOptions = {}) {
    this.deploymentId = options.deploymentId ?? 'https://issue.example-a.test'
    this.deviceId = options.deviceId ?? 'dev_5BsJZSPshSbKBs11uZRzuQ'
    this.pairingId = options.pairingId ?? 'pair_eBDSuDrJ2V6vMAmsykyHJg'
    this.loopbackPort = options.loopbackPort ?? 27411
    this.nowMs = options.nowMs ?? 1_789_000_000_000
  }

  static async create(options: DeviceDoubleOptions = {}): Promise<DeviceDouble> {
    const device = new DeviceDouble(options)
    const signKeys = await generateIdentity()
    // The long-term record agreement pair (RLY-4-4). Not used by the loopback handshake — that one
    // makes a fresh pair per negotiation — but part of `BrowserIdentity`, because the browser holds
    // one key envelopes are wrapped to. See `crypto/identityStore.ts` on why this one is persisted
    // where the session pair is not.
    const recordAgreeKeys = await generateAgreementKey()
    device.identity = {
      browserKeyId: 'brw_19CAqY3_VUp3r-nz-R9mxA',
      signKeys,
      publicSignJwk: await exportPublicJwk(signKeys.publicKey),
      recordAgreeKeys,
      publicRecordAgreeJwk: await exportPublicJwk(recordAgreeKeys.publicKey),
    }
    device.deviceSignKeys = await generateIdentity()
    device.pairing = {
      deploymentId: device.deploymentId,
      deviceId: device.deviceId,
      loopbackPort: device.loopbackPort,
      devicePublicJwk: await exportPublicJwk(device.deviceSignKeys.publicKey),
      browserKeyId: device.identity.browserKeyId,
      pairingId: device.pairingId,
    }
    return device
  }

  /** The deps a `RelayClient` is built with in a test. */
  clientDeps() {
    let counter = 0
    return {
      fetch: this.fetch,
      now: () => this.nowMs,
      identity: async () => this.identity,
      // Deterministic ids: a test that asserts on a commandId needs to know what it will be.
      randomBytes: (length: number) => {
        const out = new Uint8Array(length)
        out[0] = ++counter
        return out
      },
    }
  }

  /**
   * What `agent_window_attach` does in the app (`shell/agent_window.rs`): approves the key the
   * calling document made, for as long as it lives, and answers what the page connects with.
   */
  async approveWindowKey(browserKeyId: string, publicSignJwk: PublicJwk): Promise<PairedDevice> {
    this.identity = {
      ...this.identity,
      browserKeyId,
      publicSignJwk,
      signKeys: { publicKey: await importVerifyKey(publicSignJwk), privateKey: this.identity.signKeys.privateKey },
    }
    this.pairing = { ...this.pairing, browserKeyId }
    return this.pairing
  }

  /**
   * The app's IPC as a window of it sees it: `agent_window_status`, `agent_window_attach` and
   * `agent_loopback_frame`, the last served by this double's own routes. `status` is what the first
   * answers; `calls` records every command name, in order.
   */
  appInvoke(status: { state: 'ready' | 'unavailable'; reason?: string } = { state: 'ready' }) {
    const calls: string[] = []
    const invoke = async <T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> => {
      calls.push(cmd)
      if (cmd === 'agent_window_status') return status as T
      if (cmd === 'agent_window_attach') {
        if (status.state !== 'ready') throw new Error(status.reason ?? 'unavailable')
        return (await this.approveWindowKey(String(args.browserKeyId), args.browserPublicKey as PublicJwk)) as T
      }
      if (cmd === 'agent_loopback_frame') {
        const headers = Object.fromEntries(args.headers as Array<[string, string]>)
        const response = await this.fetch(`http://127.0.0.1:${this.loopbackPort}${String(args.path)}`, {
          method: String(args.method),
          headers,
          ...(typeof args.body === 'string' ? { body: args.body } : {}),
        })
        return { status: response.status, contentType: response.headers.get('content-type'), body: await response.text() } as T
      }
      throw new Error(`no such command: ${cmd}`)
    }
    return { invoke, calls }
  }

  /** Registers a route, newest first. `match` is `"GET /v1/conversations"` and friends. */
  stub(match: string, run: StubRoute['run']): void {
    this.stubs.unshift({ match, run })
  }

  readonly fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const url = new URL(String(input))
    const method = (init?.method ?? 'GET').toUpperCase()
    const key = `${method} ${url.pathname}`
    const body = init?.body ? (JSON.parse(String(init.body)) as unknown) : undefined

    const stub = this.stubs.find((route) => key.startsWith(route.match))
    if (stub) {
      const answer = await stub.run({ path: url.pathname, query: url.searchParams, body })
      return json(answer.status ?? 200, answer.body)
    }

    if (key === 'GET /v1/health') return json(200, { ok: true })
    if (key === 'POST /v1/connections/challenge') return this.challenge(body)
    if (key === 'POST /v1/connections/open') return this.open(body)

    // Everything below is session-bound.
    if (this.refuseSession || init?.headers === undefined) return json(401, {})
    // Header names are case-insensitive on the wire; the IPC road hands them over lowercased.
    const session = Object.entries(init.headers as Record<string, string>).find(
      ([name]) => name.toLowerCase() === 'x-agent-session',
    )?.[1]
    if (!session || session !== this.sessionId) return json(401, {})

    if (key === 'GET /v1/capabilities') {
      return json(200, await this.sealBody('-', this.capabilitiesBody()))
    }
    if (key === 'GET /v1/conversations') {
      return json(200, await this.sealBody('-', { conversations: this.conversations }))
    }
    // `/commands` and `/attachments` are the same frame on two paths (RLY-3-5): the upload route
    // exists so that its body cap can be raised without raising the command surface's.
    if (method === 'POST' && (url.pathname.includes('/commands') || url.pathname.endsWith('/attachments'))) {
      const inner = await this.openCommand(body as CommandFrame)
      this.received.push({ path: url.pathname, frame: body as CommandFrame, inner })
      return json(
        200,
        await this.sealBody(inner.conversationId, {
          type: 'command.accepted',
          conversationId: inner.conversationId,
          generation: inner.generation,
          seq: 0,
          emittedAtMs: this.nowMs,
          commandId: inner.commandId,
          clientRequestId: inner.clientRequestId,
          revision: 1,
          duplicate: false,
        }),
      )
    }
    // README §8: one envelope, and the plaintext is `{ events, cursor, generation }` — an empty
    // page still carries a cursor, which is what the poll loop takes its next `after` from.
    if (method === 'GET' && url.pathname.includes('/events')) {
      const conversationId = decodeURIComponent(url.pathname.split('/')[3] ?? '-')
      // Which conversations were actually polled. The real app answers 404 for one it has no row
      // for, so "who is being asked" is a question a test needs to be able to put (RLY-5-76).
      this.eventPolls.push(conversationId)
      // RLY-5-125 — the real app holds an empty poll unless it is asked `wait=0`, and a browser has
      // only six connections to spend on that. `eventHoldMs` makes this double hold the same way so
      // a test can count how many polls a page keeps open at once.
      const wait = url.searchParams.get('wait')
      this.eventWaits.push({ conversationId, wait })
      if (this.eventHoldMs > 0 && wait !== '0') {
        this.heldNow++
        this.maxHeldAtOnce = Math.max(this.maxHeldAtOnce, this.heldNow)
        await new Promise((resolve) => setTimeout(resolve, this.eventHoldMs))
        this.heldNow--
      }
      // A conversation the app has no row for. The real one answers `404 unknown-conversation`
      // here, and a browser that keeps asking gets it forever (RLY-5-100).
      if (this.unknownConversations.has(conversationId)) return json(404, {})
      return json(
        200,
        await this.sealBody(conversationId, { events: [], cursor: -1, generation: 0 }),
      )
    }
    return json(404, {})
  }

  /** Rows `GET /v1/conversations` answers with. A test fills this before listing. */
  conversations: Record<string, unknown>[] = []

  /** Every conversation id an events page was asked for, in order. */
  readonly eventPolls: string[] = []
  /** RLY-5-125. Each events request's `wait` query value, `null` when it sent none. */
  readonly eventWaits: { conversationId: string; wait: string | null }[] = []
  /** RLY-5-125. How long an events request without `wait=0` is held; `0` answers at once. */
  eventHoldMs = 0
  private heldNow = 0
  /** RLY-5-125. The most events requests held open at the same time. */
  maxHeldAtOnce = 0

  /** Conversations this device has no row for — their events pages answer 404 (RLY-5-100). */
  readonly unknownConversations = new Set<string>()

  /** The `{ events, cursor, generation }` body of one events page, sealed as the route seals it. */
  async sealEventPage(
    conversationId: string,
    events: unknown[],
    cursor: number,
    generation: number,
  ): Promise<OuterEnvelope> {
    return this.sealBody(conversationId, { events, cursor, generation })
  }

  /** The `{ snapshot, cursor }` body of `GET /v1/conversations/:id`. */
  async sealSnapshot(
    conversationId: string,
    snapshot: unknown,
    cursor: number,
  ): Promise<OuterEnvelope> {
    return this.sealBody(conversationId, { snapshot, cursor })
  }

  /**
   * The feature table override for one test.
   *
   * Left `null` on purpose: the default is the **app's** table (`RELAY_LOCAL_CAPABILITIES`), so a
   * test that does not care gets the truth. A test that wants to see what a browser does when a
   * capability is missing or `native` sets this and says so at the call site.
   */
  features: Record<string, string> | null = null

  capabilitiesBody(): Record<string, unknown> {
    return {
      protocolVersions: [PROTOCOL_VERSION],
      appVersion: '0.0.0-test',
      deploymentId: this.deploymentId,
      deviceId: this.deviceId,
      features: this.features ?? RELAY_LOCAL_CAPABILITIES,
    }
  }

  // ── the handshake ──────────────────────────────────────────────────────────

  /** Set by a test to break the device's own signature: `'wrong'` signs with another key, `'none'`
   *  omits it. Both must abort the handshake before `/open` (결함 4). */
  signChallengeAs: 'device' | 'wrong' | 'none' = 'device'

  private async challenge(body: unknown): Promise<Response> {
    const request = body as { keyGeneration: number; browserAgreePublicJwk: PublicJwk }
    this.agree = await generateAgreementKey()
    this.deviceAgreePublicJwk = await exportPublicJwk(this.agree.publicKey)
    this.browserAgreePublicJwk = request.browserAgreePublicJwk
    this.challengeNonce = Uint8Array.from({ length: 16 }, (_, i) => i + 1)
    this.challengeId = `chl_${++this.openCount}`
    this.keyGeneration = request.keyGeneration

    // The device's half of the mutual authentication, over the same transcript `/open` verifies the
    // browser against.
    const signer =
      this.signChallengeAs === 'wrong'
        ? (await generateIdentity()).privateKey
        : this.deviceSignKeys.privateKey
    const deviceSignature = b64(
      new Uint8Array(
        await crypto.subtle.sign(
          { name: 'ECDSA', hash: 'SHA-256' },
          signer,
          bs(this.connectTranscript(CONNECT_LABEL_DEVICE)),
        ),
      ),
    )

    return json(200, {
      challengeId: this.challengeId,
      serverNonce: b64(this.challengeNonce),
      deviceAgreePublicJwk: this.deviceAgreePublicJwk,
      expiresAtMs: this.nowMs + 60_000,
      ...(this.signChallengeAs === 'none' ? {} : { deviceSignature }),
    })
  }

  /** `SITKRELAY-CONNECT-v1:<role> ‖ …` — the bytes one side signs. One builder, so the double
   *  cannot drift from the client it is standing in for. The role suffix is R-4: the app signs the
   *  challenge under `:device` and the browser signs `/open` under `:browser`, so the double has to
   *  build both. */
  private connectTranscript(label: string): Uint8Array {
    return new Writer()
      .label(label)
      .str(this.deploymentId)
      .str(this.challengeId)
      .str(this.identity.browserKeyId)
      .bytes(this.challengeNonce)
      .bytes(publicJwkToSec1(this.browserAgreePublicJwk))
      .bytes(publicJwkToSec1(this.deviceAgreePublicJwk))
      .u32(this.keyGeneration)
      .finish()
  }

  private async open(body: unknown): Promise<Response> {
    const request = body as { challengeId: string; browserSignature: string }
    if (request.challengeId !== this.challengeId) return json(409, {})

    // The browser's half of the transcript, byte for byte. A browser that built it differently —
    // or that signed the device's `:browser`/`:device` variant by mistake — fails here rather than
    // three calls later with "AEAD opening failed".
    const payload = this.connectTranscript(CONNECT_LABEL_BROWSER)
    const ok = await crypto.subtle.verify(
      { name: 'ECDSA', hash: 'SHA-256' },
      this.identity.signKeys.publicKey,
      bs(unb64(request.browserSignature)),
      bs(payload),
    )
    if (!ok) return json(401, {})

    this.keys = await deriveSessionKeys(
      this.agree.privateKey,
      await importPeerAgreementKey(this.browserAgreePublicJwk),
      {
        deploymentId: this.deploymentId,
        devicePublic: this.deviceAgreePublicJwk,
        browserPublic: this.browserAgreePublicJwk,
        pairingId: this.pairingId,
        keyGeneration: this.keyGeneration,
      },
    )
    this.outboundSeq = 0
    this.sessionId = `ses_${this.openCount}`
    return json(200, {
      sessionId: this.sessionId,
      deploymentId: this.deploymentId,
      deviceId: this.deviceId,
      keyGeneration: this.keyGeneration,
      idleTimeoutMs: 300_000,
    })
  }

  // ── crypto in both directions ──────────────────────────────────────────────

  /** Verifies the signature and opens one command frame, the way §5 orders it. */
  async openCommand(frame: CommandFrame): Promise<InnerCommand> {
    if (!this.keys) throw new Error('no session')
    const envelope = frame.envelope
    const ciphertext = unb64(envelope.ciphertext)

    const binding: CommandBinding = {
      deploymentId: envelope.deploymentId,
      commandId: frame.binding.commandId,
      clientRequestId: frame.binding.clientRequestId,
      conversationId: envelope.conversationId,
      targetDeviceId: frame.binding.targetDeviceId,
      generation: frame.binding.generation,
      seq: BigInt(envelope.seq),
      expiresAtMs: BigInt(envelope.expiresAtMs),
    }
    await verifyCommand(
      this.identity.signKeys.publicKey,
      binding,
      ciphertext,
      unb64(envelope.signature ?? ''),
    )

    const plaintext = await openAead(
      keyForDirection(this.keys, 'browser-to-device'),
      headerOf(envelope),
      ciphertext,
    )
    return JSON.parse(new TextDecoder().decode(plaintext)) as InnerCommand
  }

  /**
   * One sealed `device-to-browser` envelope carrying a bare inner message.
   *
   * This is the shape a **`POST`** answers with — the recorded `command.*` event itself. The three
   * `GET` routes wrap their payload in a result object instead (README §8); use `sealEventPage`,
   * `sealSnapshot` or `sealBody` for those.
   */
  async sealEvent(conversationId: string, inner: unknown): Promise<OuterEnvelope> {
    return this.sealBody(conversationId, inner)
  }

  /** Any result body, sealed the way every route seals one. */
  async seal(conversationId: string, body: unknown): Promise<OuterEnvelope> {
    return this.sealBody(conversationId, body)
  }

  private async sealBody(conversationId: string, inner: unknown): Promise<OuterEnvelope> {
    if (!this.keys) throw new Error('no session')
    const seq = this.outboundSeq++
    const expiresAtMs = this.nowMs + 60_000
    const header: EnvelopeHeader = {
      protocolVersion: PROTOCOL_VERSION,
      deploymentId: this.deploymentId,
      keyGeneration: this.keyGeneration,
      senderId: this.deviceId,
      targetId: this.identity.browserKeyId,
      conversationId,
      seq: BigInt(seq),
      expiresAtMs: BigInt(expiresAtMs),
      direction: 'device-to-browser',
    }
    const ciphertext = await seal(
      keyForDirection(this.keys, 'device-to-browser'),
      header,
      new TextEncoder().encode(JSON.stringify(inner)),
    )
    return {
      protocolVersion: PROTOCOL_VERSION,
      deploymentId: this.deploymentId,
      keyGeneration: this.keyGeneration,
      senderId: this.deviceId,
      targetId: this.identity.browserKeyId,
      conversationId,
      seq,
      expiresAtMs,
      direction: 'device-to-browser',
      ciphertext: b64(ciphertext),
    }
  }
}

function headerOf(envelope: OuterEnvelope): EnvelopeHeader {
  return {
    protocolVersion: envelope.protocolVersion,
    deploymentId: envelope.deploymentId,
    keyGeneration: envelope.keyGeneration,
    senderId: envelope.senderId,
    targetId: envelope.targetId,
    conversationId: envelope.conversationId,
    seq: BigInt(envelope.seq),
    expiresAtMs: BigInt(envelope.expiresAtMs),
    direction: envelope.direction,
  }
}

function json(status: number, body: unknown): Response {
  return new Response(body === undefined ? '' : JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  })
}
