// A stand-in for the server relay plus the app behind it (RLY-4-5 tests).
//
// Like `deviceDouble.ts`, and for the same reason: it runs the **real** record crypto rather than
// stubbing it. The key material is not invented here either — it is
// `desktop/protocol/fixtures/records/{key-envelope,sealed-records}.json`, written by the Rust side with
// `RELAY_REGEN_FIXTURES=1 cargo test --test record_keys`. So a test that passes here is a test that
// passes against bytes the app actually produced, which is the only version of "the two agree" worth
// asserting.
//
// It plays two parts at once, which is what the relayed path is:
//
//   - **the server**: the four browser-half routes of `desktop/protocol/README.md` §6.1, including the
//     outer-field cross-checks (`RELAY_TARGET_MISMATCH` and friends) that the real service performs;
//   - **the app**: opening what the browser sealed, and sealing the `command.*` answer back onto the
//     event stream — which is where a relayed command's outcome actually reaches a browser, since the
//     enqueue response is only a delivery receipt (design §8).

import keyEnvelopeFixture from '../../../../protocol/fixtures/records/key-envelope.json'
import recordsFixture from '../../../../protocol/fixtures/records/sealed-records.json'
// The app's own feature table, as `deviceDouble.ts` imports it and for the same reason (defect D-2):
// a hand-written copy here would be a second place to disagree with the shipped app.
import capabilityFixture from '../../../../protocol/fixtures/capabilities/capabilities.json'

import { open as openAead, seal } from './crypto/envelope'
import {
  importOwnAgreementKey,
  importPeerAgreementKey,
  unb64,
  type PublicJwk,
  type PrivateJwk,
} from './crypto/keys'
import {
  deriveRecordCommandKeys,
  sealRecord,
  type KeyEnvelope,
  type RecordHeader,
} from './crypto/records'
import type { BrowserIdentity } from './crypto/identityStore'
import type { EnvelopeHeader } from './crypto/envelope'
import type { CommandBindingFrame, InnerCommand, InnerEvent, OuterEnvelope } from './protocol'
import type { RemoteDeviceTarget } from './remoteClient'

/** Everything below is pinned to the fixture's conversation, generation and deployment. */
export const FIXTURE_DEPLOYMENT = keyEnvelopeFixture.deploymentId
export const FIXTURE_CONVERSATION = keyEnvelopeFixture.envelope.conversationId
export const FIXTURE_GENERATION = keyEnvelopeFixture.envelope.keyGeneration
export const FIXTURE_BROWSER_KEY_ID = keyEnvelopeFixture.browserKeyId
export const FIXTURE_RECORD_KEY = unb64(keyEnvelopeFixture.recordKey)
export const FIXTURE_DEVICE_ID = 'dev_5BsJZSPshSbKBs11uZRzuQ'

/** One request the double saw, kept so a test can assert on what actually went over the wire. */
export interface SeenRequest {
  method: 'GET' | 'POST' | 'DELETE'
  path: string
  body?: unknown
}

/** One command the app opened, decrypted. */
export interface OpenedCommand {
  inner: InnerCommand
  envelope: OuterEnvelope
  /** README §2.2's four signed values that the envelope does not carry. */
  binding: CommandBindingFrame
}

export interface RemoteDoubleOptions {
  /** Shortens the wait for an app answer, for the "never answers" test. */
  commandTimeoutMs?: number
  /** Events the stream already holds, newest last. */
  seed?: InnerEvent[]
  /** Answer every command with this, instead of a `command.completed` with an empty result. */
  answer?: (inner: InnerCommand) => InnerEvent | null
  /** Serve no key envelopes at all — the "browser not approved for records yet" state. */
  withholdKeys?: boolean
  /** Key generations to publish envelopes for. Defaults to the fixture's one. */
  generations?: number[]
  /** Relabels every row's outer `kind`, to prove the reader compares it against the record's own. */
  mislabelKind?: 'event' | 'snapshot'
  /** Answer the command read route with no `resultEnvelope`, as an unacked command does. */
  withholdCommandResult?: boolean
}

export class RemoteDouble {
  readonly seen: SeenRequest[] = []
  readonly opened: OpenedCommand[] = []
  /** How many times `GET …/key-envelopes` was actually served. The "once per generation" assertion. */
  keyEnvelopeFetches = 0
  /** `commandId` → the sealed §2.1 result the app acked with. */
  private readonly results = new Map<string, string>()

  private readonly events: Array<{ seq: number; generation: number; kind: 'event' | 'snapshot'; envelope: string }> = []
  private nextSeq = 0
  private nextResultSeq = 0
  private readonly options: RemoteDoubleOptions

  browserIdentity!: BrowserIdentity
  nowMs = 1789000000000

  private constructor(options: RemoteDoubleOptions) {
    this.options = options
  }

  static async create(options: RemoteDoubleOptions = {}): Promise<RemoteDouble> {
    const double = new RemoteDouble(options)

    // The browser's record agreement pair **is** the fixture's, so the fixture's key envelope
    // unwraps for real rather than being re-wrapped with keys invented here.
    const privateJwk = keyEnvelopeFixture.browserAgreementPrivateJwk as PrivateJwk
    const publicJwk = keyEnvelopeFixture.browserAgreementPublicJwk as PublicJwk
    double.browserIdentity = {
      browserKeyId: FIXTURE_BROWSER_KEY_ID,
      // Never used by the relayed path's key handling; a command signature needs it, and the tests
      // that check a signature build their own.
      signKeys: await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, [
        'sign',
        'verify',
      ]),
      publicSignJwk: keyEnvelopeFixture.browserIdentityPublicJwk as PublicJwk,
      recordAgreeKeys: {
        privateKey: await importOwnAgreementKey(privateJwk),
        publicKey: await importPeerAgreementKey(publicJwk),
      },
      publicRecordAgreeJwk: publicJwk,
    }

    for (const event of options.seed ?? []) await double.emit(event)
    return double
  }

  /** The target a `RemoteRelayClient` is constructed with. */
  get target(): RemoteDeviceTarget {
    return {
      deploymentId: FIXTURE_DEPLOYMENT,
      deviceId: FIXTURE_DEVICE_ID,
      deviceName: '업무용 Mac',
      devicePublicJwk: keyEnvelopeFixture.appIdentityPublicJwk as PublicJwk,
    }
  }

  /** The dependency set for `new RemoteRelayClient(double.target, double.clientDeps())`. */
  clientDeps() {
    return {
      getJson: <T>(path: string): Promise<T> => this.route<T>('GET', path),
      postJson: <T>(path: string, body: unknown): Promise<T> => this.route<T>('POST', path, body),
      delJson: <T>(path: string): Promise<T> => this.route<T>('DELETE', path),
      now: () => this.nowMs,
      identity: async () => this.browserIdentity,
      commandTimeoutMs: this.options.commandTimeoutMs ?? 60_000,
      // A real timer, not an immediate resolve: the pump loop yields on it, and a test using
      // fake timers drives it with `advanceTimersByTimeAsync`.
      sleep: (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, Math.min(ms, 1))),
      randomBytes: (length: number) => {
        // Deterministic, so an id in a failure message is stable between runs.
        const out = new Uint8Array(length)
        for (let i = 0; i < length; i++) out[i] = (i * 7 + this.seen.length) & 0xff
        return out
      },
    }
  }

  // ── the app half ───────────────────────────────────────────────────────────

  /**
   * Seals one inner event under the record key and appends it to the stream, in the **record** wire
   * form the app actually writes (RLY-4-3b): six fields, not the nine of README §2.1.
   *
   * This double used to emit a full session envelope, which is what let `openRecord` check a
   * `direction` and an `expiresAtMs` that a record does not carry — the test agreed with the bug
   * because both sides were mine. The shape here is now the app's.
   */
  async emit(event: InnerEvent, generation = FIXTURE_GENERATION, kind: 'event' | 'snapshot' = 'event'): Promise<void> {
    const seq = this.nextSeq++
    const header: RecordHeader = {
      protocolVersion: 1,
      deploymentId: FIXTURE_DEPLOYMENT,
      conversationId: FIXTURE_CONVERSATION,
      keyGeneration: generation,
      seq: BigInt(seq),
      kind,
    }
    const ciphertext = await sealRecord(
      FIXTURE_RECORD_KEY,
      header,
      new TextEncoder().encode(JSON.stringify({ ...event, seq })),
    )
    const record = {
      protocolVersion: 1,
      deploymentId: FIXTURE_DEPLOYMENT,
      conversationId: FIXTURE_CONVERSATION,
      keyGeneration: generation,
      seq,
      kind,
      ciphertext: b64url(ciphertext),
    }
    // `generation` on the row is the **execution** generation and is deliberately a different number
    // from `keyGeneration` inside the record — a client that reads one for the other picks the wrong
    // key, and this double is where that has to be visible.
    this.events.push({ seq, generation: 1, kind, envelope: JSON.stringify(record) })
  }

  /**
   * Opens one relayed command the way the app does — the command key derived from the record key,
   * the nine AAD fields rebuilt from the envelope's own values.
   */
  private async openCommand(envelope: OuterEnvelope): Promise<InnerCommand> {
    const keys = await deriveRecordCommandKeys(FIXTURE_RECORD_KEY, {
      deploymentId: FIXTURE_DEPLOYMENT,
      conversationId: envelope.conversationId,
      keyGeneration: envelope.keyGeneration,
    })
    const header: EnvelopeHeader = {
      protocolVersion: envelope.protocolVersion,
      deploymentId: envelope.deploymentId,
      keyGeneration: envelope.keyGeneration,
      senderId: envelope.senderId,
      targetId: envelope.targetId,
      conversationId: envelope.conversationId,
      seq: BigInt(envelope.seq),
      expiresAtMs: BigInt(envelope.expiresAtMs),
      direction: 'browser-to-device',
    }
    const plaintext = await openAead(keys.browserToDevice, header, unb64(envelope.ciphertext))
    return JSON.parse(new TextDecoder().decode(plaintext)) as InnerCommand
  }

  /**
   * The `resultEnvelope` the device acks with: a §2.1 nine-field envelope, `device-to-browser`, no
   * signature — the direction key is the sender authentication (README §2.2).
   */
  private async sealResult(command: OuterEnvelope, answer: InnerEvent): Promise<string> {
    const keys = await deriveRecordCommandKeys(FIXTURE_RECORD_KEY, {
      deploymentId: FIXTURE_DEPLOYMENT,
      conversationId: command.conversationId,
      keyGeneration: command.keyGeneration,
    })
    const header: EnvelopeHeader = {
      protocolVersion: 1,
      deploymentId: FIXTURE_DEPLOYMENT,
      keyGeneration: command.keyGeneration,
      senderId: FIXTURE_DEVICE_ID,
      targetId: FIXTURE_BROWSER_KEY_ID,
      conversationId: command.conversationId,
      seq: BigInt(this.nextResultSeq++),
      expiresAtMs: BigInt(this.nowMs + 60_000),
      direction: 'device-to-browser',
    }
    const ciphertext = await seal(
      keys.deviceToBrowser,
      header,
      new TextEncoder().encode(JSON.stringify(answer)),
    )
    return JSON.stringify({
      protocolVersion: header.protocolVersion,
      deploymentId: header.deploymentId,
      keyGeneration: header.keyGeneration,
      senderId: header.senderId,
      targetId: header.targetId,
      conversationId: header.conversationId,
      seq: Number(header.seq),
      expiresAtMs: Number(header.expiresAtMs),
      direction: 'device-to-browser',
      ciphertext: b64url(ciphertext),
    })
  }

  // ── the server half (README §6.1) ──────────────────────────────────────────

  private async route<T>(method: SeenRequest['method'], path: string, body?: unknown): Promise<T> {
    this.seen.push({ method, path, body })
    const [pathname = '', search = ''] = path.split('?')
    const query = new URLSearchParams(search)

    if (method === 'POST' && pathname.endsWith('/commands')) {
      return (await this.enqueue(body)) as T
    }
    if (method === 'GET' && pathname.endsWith('/events')) {
      const after = Number(query.get('after') ?? -1)
      return {
        events: this.events
          .filter((row) => row.seq > after)
          .map((row) => ({
            conversationId: FIXTURE_CONVERSATION,
            seq: row.seq,
            generation: row.generation,
            kind: this.options.mislabelKind ?? row.kind,
            envelope: row.envelope,
          })),
        cursor: this.events.length ? this.events[this.events.length - 1]!.seq : -1,
        generation: FIXTURE_GENERATION,
      } as T
    }
    if (method === 'GET' && pathname.endsWith('/key-envelopes')) {
      this.keyEnvelopeFetches++
      if (this.options.withholdKeys) return { keyEnvelopes: [] } as T
      const generations = this.options.generations ?? [FIXTURE_GENERATION]
      return {
        keyEnvelopes: generations.map((keyGeneration) => ({
          ...(keyEnvelopeFixture.envelope as unknown as KeyEnvelope),
          keyGeneration,
        })),
      } as T
    }
    if (method === 'GET' && pathname.includes('/commands/')) {
      const commandId = decodeURIComponent(pathname.split('/commands/')[1] ?? '')
      // RLY-4-2 keys the row `(org, device, commandId)` and authorises through the device, which is
      // what makes the reserved `"-"` addressable. A missing `deviceId` is a client bug, not a 404.
      if (!query.get('deviceId')) throw httpError(400, 'RELAY_INVALID_DEVICE_ID', 'deviceId required')
      const result = this.results.get(commandId) ?? null
      return {
        commandId,
        state: result ? 'completed' : 'pending',
        ackedAt: result ? new Date(this.nowMs).toISOString() : null,
        resultEnvelope: this.options.withholdCommandResult ? null : result,
      } as T
    }
    if (method === 'DELETE') {
      return { events: this.events.length, keyEnvelopes: 1, conversations: 1, backupRetentionDays: 30 } as T
    }
    if (method === 'GET' && pathname.endsWith('/usage')) {
      // RLY-5-6 — `counters` is what the status chip reads on this road (the app's own numbers are
      // unreachable over the relay). Derived from what the double is actually holding, so a test
      // that queues a command sees the depth move.
      return {
        used: {},
        limits: {},
        counters: {
          devices: 1,
          queueDepth: this.opened.length,
          oldestPendingAgeMs: this.opened.length ? 1_500 : null,
          storedBytes: 0,
          requestsLastMinute: 3,
        },
      } as T
    }

    throw httpError(404, 'NOT_FOUND', `no route for ${method} ${pathname}`)
  }

  /**
   * The four outer-field cross-checks of README §6.1, then the app's answer onto the stream.
   *
   * The answer goes on the **event stream** rather than into this response on purpose: that is where
   * a relayed outcome reaches a browser, and a double that returned it inline would let a transport
   * that ignores the stream pass.
   */
  private async enqueue(body: unknown): Promise<unknown> {
    const request = body as {
      deviceId?: string
      commandId?: string
      browserKeyId?: string
      envelope?: { binding: CommandBindingFrame; envelope: OuterEnvelope }
      expiresAtMs?: number
    }
    // README §6.1.1: a command's `envelope` is the whole §2.2 frame `{ binding, envelope }`; the
    // routing fields are read from the outer envelope inside it, exactly as the real service does.
    const posted = request.envelope
    if (!posted) throw httpError(400, 'RELAY_INVALID_ENVELOPE', 'no envelope')
    if (!('binding' in posted)) throw httpError(400, 'RELAY_INVALID_ENVELOPE', 'a command must be a frame')
    const envelope = posted.envelope
    // RLY-4-2's `readOuter` is strict about the *shape*, and the double has to be too — this is
    // exactly the gap that let a browser post an envelope with no binding and still see green.
    if (typeof envelope !== 'object' || Array.isArray(envelope)) {
      throw httpError(400, 'RELAY_ENVELOPE_OBJECT_REQUIRED', 'envelope must be an object')
    }
    if (envelope.deploymentId !== FIXTURE_DEPLOYMENT) {
      throw httpError(400, 'RELAY_DEPLOYMENT_MISMATCH', 'another deployment')
    }
    if (envelope.targetId !== request.deviceId) {
      throw httpError(400, 'RELAY_TARGET_MISMATCH', 'targetId is not the body deviceId')
    }
    if (request.expiresAtMs != null && Number(request.expiresAtMs) !== Number(envelope.expiresAtMs)) {
      throw httpError(400, 'RELAY_EXPIRY_MISMATCH', 'expiry disagrees with the envelope')
    }
    if (request.browserKeyId !== FIXTURE_BROWSER_KEY_ID) {
      throw httpError(403, 'BROWSER_NOT_APPROVED', 'unknown browser key')
    }

    // The app verifies the signature **before** decrypting (README §5), and three of the eight
    // signed values live only in the binding. A command that arrives without one is unverifiable,
    // so the double refuses it here rather than helpfully decrypting anyway — which is what let a
    // browser that dropped the binding pass every test in this file.
    const binding = posted.binding as CommandBindingFrame | undefined
    for (const field of ['commandId', 'clientRequestId', 'targetDeviceId', 'generation'] as const) {
      if (binding?.[field] === undefined) {
        throw httpError(400, 'RELAY_BINDING_MISSING', `command frame has no binding.${field}`)
      }
    }
    if (binding!.commandId !== request.commandId) {
      // The body's `commandId` is the server's routing copy; the signed one is in the binding.
      throw httpError(400, 'RELAY_BINDING_MISMATCH', 'binding.commandId is not the posted commandId')
    }

    const inner = await this.openCommand(envelope)
    // §2.2: the four frame values are in the plaintext too, and the app compares them after
    // decrypting — a server that rewrote one would otherwise go unnoticed.
    if (
      binding!.clientRequestId !== inner.clientRequestId ||
      binding!.generation !== inner.generation ||
      binding!.commandId !== inner.commandId
    ) {
      throw httpError(400, 'RELAY_BINDING_MISMATCH', 'binding disagrees with the plaintext')
    }
    this.opened.push({ inner, envelope, binding: binding! })

    // `?? default` would be wrong here: an `answer` hook returning `null` means "the app never
    // replies", which is the switched-off-computer case, and `??` would turn it into the default.
    const answer = this.options.answer
      ? this.options.answer(inner)
      : ({
          type: 'command.completed',
          conversationId: inner.conversationId,
          generation: inner.generation,
          seq: 0,
          emittedAtMs: this.nowMs,
          commandId: inner.commandId,
          revision: 1,
          result:
            inner.type === 'capabilities.get'
              ? { protocolVersions: [1], appVersion: '0.1.0', features: capabilityFixture.features }
              : {},
        } as unknown as InnerEvent)
    if (answer) {
      // Two places on purpose, which is what the real app does: the ack carries the authoritative
      // `resultEnvelope` for *every* command, and a shared conversation additionally gets the
      // outcome as an ordinary event. A control command (`"-"`) only ever has the first.
      this.results.set(String(request.commandId), await this.sealResult(envelope, answer))
      if (envelope.conversationId === FIXTURE_CONVERSATION) await this.emit(answer)
    }

    return {
      commandId: request.commandId,
      created: true,
      state: 'pending',
      cursor: this.events.length,
      deviceId: request.deviceId,
    }
  }
}

/** The error shape `api/client.ts` throws, which is what `RemoteRelayClient.request` maps. */
export function httpError(statusCode: number, errorCode: string, message: string): Error {
  const error = new Error(message) as Error & { statusCode: number; errorCode: string }
  error.statusCode = statusCode
  error.errorCode = errorCode
  return error
}

function b64url(bytes: Uint8Array): string {
  let binary = ''
  for (const byte of bytes) binary += String.fromCharCode(byte)
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '')
}

/** The Rust-pinned command keys for the fixture's conversation and generation. */
export const FIXTURE_COMMAND_KEYS = recordsFixture.commandKeys
