// The loopback connection: one session, one outbound counter, sealed frames (RLY-2-9).
//
// Everything a browser sends to the relay app on this machine goes through here, and the reason
// this is one class rather than a set of functions is that three pieces of state have to move
// together or the protocol breaks:
//
//   - the **session** (`X-Relay-Session`), which is what the app resolves the AEAD keys from;
//   - the **outbound `seq`**, one counter per session shared by every conversation. README §3.1 is
//     explicit that splitting it per conversation repeats an AEAD nonce under one key;
//   - the **`keyGeneration`**, which is what makes resetting that counter to 0 legal after a
//     renegotiation (a different key, so not a reuse).
//
// Two rules this file exists to keep:
//
//  1. **No plaintext command, ever.** There is no code path that POSTs an inner message; the only
//     body builder is `sealCommand`. Design §7.3: no downgrade to plaintext for any reason.
//  2. **`Origin` is the browser's to set.** It is the header the app authenticates the deployment
//     with (D8), so a value this code could choose would be a value an attacker could choose.
//     `fetch` sets it from the page and forbids overriding it — nothing here goes near it.
//
// Routes used (the loopback surface of RLY-2-5/2-7). **Every answer is one envelope.** A `GET`
// seals a *result object*, not an event; a `POST` seals the recorded `command.*` event itself.
// The bodies are fixed by desktop/protocol/README.md §8 and are named here rather than at the call
// sites, so a route that changes shape breaks in one place:
//
//   GET  /v1/health                             plaintext liveness, no session
//   GET  /v1/capabilities                       { protocolVersions, appVersion, features,
//                                                 deploymentId, deviceId }
//   POST /v1/connections/challenge · open       the handshake, no session yet
//   GET  /v1/conversations                      { conversations: [summary…] }
//   GET  /v1/conversations/:id                  { snapshot, cursor }   cursor -1 = nothing recorded
//   GET  /v1/conversations/:id/events?after=n   { events, cursor, generation }   after -1 = start
//   POST /v1/conversations/:id/commands         sealed frame in, sealed command.* event out
//   POST /v1/conversations/:id/permissions/:permissionId/respond  same

import { open as openAead, seal, type EnvelopeHeader } from './crypto/envelope'
import { signCommand, type CommandBinding } from './crypto/identity'
import {
  b64,
  exportPublicJwk,
  generateAgreementKey,
  importPeerAgreementKey,
  importVerifyKey,
  publicJwkToSec1,
  unb64,
  type PublicJwk,
} from './crypto/keys'
import { deriveSessionKeys, keyForDirection, type SessionKeys } from './crypto/session'
import { claimAgreementKey } from './crypto/records'
import { Writer, bs } from './crypto/wire'
import { getOrCreateIdentity, type BrowserIdentity } from './crypto/identityStore'
import { takeKeyGeneration, type PairedDevice } from './pairing'
import {
  RelaySocket,
  SOCKET_PATH,
  SocketRefusal,
  type SocketFactory,
  type SocketLike,
  type SocketPage,
} from './socket'
import {
  CONTROL_CONVERSATION_ID,
  ProtocolError,
  isEventType,
  type CommandBindingFrame,
  type CommandFrame,
  type ConversationTurn,
  type HistoryCursor,
  type InnerCommand,
  type InnerEvent,
  type OuterEnvelope,
} from './protocol'

/**
 * Mirrors `transport::session::CONNECT_LABEL` + `ConnectRole::suffix`; also in pairing.ts, which
 * opens the first one.
 *
 * The role suffix is R-4: the device and this browser sign the *same* transcript over one challenge,
 * so without it the two produce byte-identical bytes. Confusion did not arise from that — each side
 * verifies with the other's key — but with the role in the label the bytes say so themselves.
 */
const CONNECT_LABEL_DEVICE = 'SITKRELAY-CONNECT-v1:device'
const CONNECT_LABEL_BROWSER = 'SITKRELAY-CONNECT-v1:browser'

export const PROTOCOL_VERSION = 1

/** README §1: "명령은 발급 후 짧게(제안 30초)". */
export const COMMAND_TTL_MS = 30_000

/**
 * Tolerance when judging an inbound envelope's `expiresAtMs`. The app's clock and this tab's clock
 * are two different clocks; without leeway a machine a few seconds ahead would have every event
 * it sends rejected as expired, which reads as "the app is broken" rather than "set your clock".
 */
export const INBOUND_EXPIRY_LEEWAY_MS = 30_000

/**
 * Why a call did not happen, in the shapes the UI has to tell apart (design §2's status
 * table). Anything else — a 400, a 409, a refusal from the app — is `REFUSED`, which is a failure
 * of one command and not of the connection.
 */
export type RelayFailureCode =
  /** The app no longer accepts this session and re-opening it did not help. Re-pair. */
  | 'NEEDS_REAUTH'
  /** The app refused this origin (D8: the session is bound to one deployment). */
  | 'BLOCKED_ORIGIN'
  /** The app is not running, or the browser blocked the loopback request. */
  | 'DISCONNECTED'
  /** A frame that did not verify, or an answer this build cannot interpret. */
  | 'PROTOCOL'
  /** The app answered, and the answer was "no". */
  | 'REFUSED'
  /**
   * This browser cannot do the cryptography the protocol requires — no `crypto.subtle`, which is an
   * insecure context or an engine without WebCrypto (RLY-5-7, 결함 B-1). Not a connection state and
   * not retryable. There is no plaintext path behind it (design §7.3); it exists so the refusal can
   * be shown with a reason, and the `message` of a `RelayError` carrying it is an i18n key.
   */
  | 'UNSUPPORTED_ENVIRONMENT'

export class RelayError extends Error {
  constructor(
    readonly code: RelayFailureCode,
    message: string,
    readonly status?: number,
  ) {
    super(message)
    this.name = 'RelayError'
  }
}

/**
 * The command was **delivered** and its answer never came (RLY-5-1).
 *
 * Still a `DISCONNECTED`, and still rendered as 응답 없음 — from the user's side nothing distinguishes
 * it. What it tells the ack-loss rule (`sendWithAckRecovery`) is that there is nothing to recover: on
 * the relayed path the enqueue `POST` already returned 200, so the sealed envelope is sitting on the
 * server and the app will open it whenever it comes back. Resending would queue a second copy of a
 * command §3.4 de-duplicates anyway, at the price of a second full timeout in front of someone who is
 * already waiting.
 *
 * The `name` stays `'RelayError'` on purpose: every `instanceof RelayError` and every `error.code`
 * switch downstream keeps working unchanged, and no screen has to learn a second class for a state it
 * already has a sentence for.
 */
export class RelayNoAnswerError extends RelayError {
  constructor(message: string) {
    super('DISCONNECTED', message)
    this.name = 'RelayError'
  }
}

// ── The result bodies of the sealed read routes (README §8) ─────────────────
// One envelope per answer, and the plaintext is one of the three objects below. They are declared
// here because this file is what opens them; nothing downstream should be re-deriving the shape
// of a route from the fields it happens to need.

/** `GET /v1/capabilities`. `features` is keyed by `AgentFeature`; unknown keys are the caller's. */
export interface CapabilitiesBody {
  protocolVersions: number[]
  appVersion?: string
  features: Record<string, string>
  deploymentId?: string
  deviceId?: string
}

/** One row of `GET /v1/conversations` — a summary, not a snapshot. */
export interface ConversationSummary {
  conversationId: string
  kind?: string
  projectId?: string | null
  issueCode?: string | null
  revision?: number
  generation?: number
  /** Epoch ms, or an ISO string. Both are accepted; the app has sent both shapes. */
  updatedAt?: number | string
  orgId?: string
  workspaceId?: string
  runnerId?: string
  model?: string
  mode?: string
  effort?: string | null
  title?: string
  state?: string
  /** The last event `state` reflects (RLY-5-120); `-1` for none. Absent from an older app. */
  lastSeq?: number
}

/** `GET /v1/conversations/:id`. `cursor: -1` means the conversation has recorded no events yet. */
export interface ConversationRead {
  snapshot: InnerEvent & { type: 'conversation.snapshot' }
  cursor: number
}

/**
 * `GET /v1/conversations/:id/history` (IST-26) — the turns before a cursor, and the cursor of the
 * page before them. `before: null` is "this page reaches the start".
 */
export interface HistoryPage {
  turns: ConversationTurn[]
  before: HistoryCursor | null
}

/**
 * `GET /v1/conversations/:id/events`. `cursor` and `generation` come from the body rather than
 * from the last event: an empty page (the 25 s long poll timing out) still has to say where the
 * next `after` goes, and an event's own `seq` cannot answer that when there are no events.
 */
export interface EventPage {
  events: InnerEvent[]
  cursor: number
  generation: number
  /**
   * An empty page the source held for its full wait before answering. Asking again at once is then
   * not a busy loop, so the poller skips its backoff — which matters on the event socket, where a
   * backoff is time with no pull open and an event arriving in it waits for the next ask.
   */
  held?: boolean
}

/** The parts of the world this client touches, injected so the tests can stand it up in node. */
export interface RelayClientDeps {
  fetch: typeof fetch
  now: () => number
  /** The browser identity for this deployment. Defaults to the remembered one. */
  identity: (deploymentId: string) => Promise<BrowserIdentity>
  /**
   * One ECDH pair per handshake, non-extractable and never stored (결함 6). Injected only so a test
   * can pin the pair; production calls it once per `negotiate`.
   */
  agreementKeys: () => Promise<CryptoKeyPair>
  /** 16 random bytes, the body of every generated id. */
  randomBytes: (length: number) => Uint8Array
  /**
   * Opens the event socket (`GET /v1/ws`), or `null` to follow conversations over HTTP only. The
   * default is the browser's `WebSocket` in a page and `null` elsewhere, so a test that injects
   * `fetch` never dials a real socket.
   */
  webSocket: SocketFactory | null
}

function defaultDeps(): RelayClientDeps {
  return {
    fetch: (...args) => fetch(...args),
    now: () => Date.now(),
    identity: (deploymentId) => getOrCreateIdentity(deploymentId, { remember: true }),
    agreementKeys: () => generateAgreementKey(),
    randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
    webSocket:
      typeof document !== 'undefined' && typeof WebSocket === 'function'
        ? (url, protocols) => new WebSocket(url, protocols) as unknown as SocketLike
        : null,
  }
}

/**
 * The device half of the handshake (결함 4). Throws `RelayError('PROTOCOL')` unless the signature is
 * present, 64 bytes, and made by the key this browser recorded for the device it paired with.
 *
 * A missing signature is as fatal as a wrong one: an app that cannot sign the transcript cannot
 * prove it is the paired device, and there is no unauthenticated handshake to fall back to.
 */
async function verifyDeviceSignature(
  devicePublicJwk: PublicJwk | undefined,
  payload: Uint8Array,
  signature: string | undefined,
): Promise<void> {
  if (!devicePublicJwk) {
    throw new RelayError('PROTOCOL', 'this registration recorded no device key to check against')
  }
  if (!signature) {
    throw new RelayError('PROTOCOL', 'the app answered the challenge without signing it')
  }
  let raw: Uint8Array
  try {
    raw = unb64(signature)
  } catch {
    throw new RelayError('PROTOCOL', 'the device signature is not base64url')
  }
  if (raw.length !== 64) {
    throw new RelayError('PROTOCOL', 'the device signature is not 64 bytes of r‖s')
  }
  const key = await importVerifyKey(devicePublicJwk)
  const ok = await crypto.subtle.verify(
    { name: 'ECDSA', hash: 'SHA-256' },
    key,
    bs(raw),
    bs(payload),
  )
  if (!ok) {
    throw new RelayError('PROTOCOL', 'the challenge was not signed by the paired device')
  }
}

/** An open loopback session. Dropped whole on re-negotiation — the counter goes with the keys. */
interface OpenSession {
  id: string
  deviceId: string
  keyGeneration: number
  keys: SessionKeys
  browserKeyId: string
  /**
   * The outbound `seq` under these keys, shared by every conversation (README §3.1). On the session
   * rather than the client so a frame always takes its `seq` from the session whose key seals it: a
   * re-negotiation landing mid-seal must not reset a counter an old-key frame is about to read (S-19).
   */
  outboundSeq: number
}

interface ChallengeResponse {
  challengeId: string
  serverNonce: string
  deviceAgreePublicJwk: PublicJwk
  expiresAtMs: number
  /** base64url `r ‖ s` over the connect transcript, made with the device's identity key. */
  deviceSignature?: string
}

interface OpenResponse {
  sessionId: string
  deploymentId: string
  deviceId: string
  keyGeneration: number
  idleTimeoutMs: number
}

export class RelayClient {
  private readonly deps: RelayClientDeps
  private session: OpenSession | null = null
  /** In flight `session()` call, so ten parallel commands open one session and not ten. */
  private opening: Promise<OpenSession> | null = null
  /**
   * The session id this browser's record agreement key was last published on (RLY-4-4). Keyed by
   * session rather than by a boolean: a re-negotiation is a new session, and the app's approval may
   * have been revoked and re-granted in between.
   */
  private agreementPublishedFor: string | null = null
  /** Set once the app has refused a re-opened session. The store shows `다시 인증 필요`. */
  private reauthRequired = false
  /** The event socket, when the deps can open one. `getEvents` falls back to HTTP without it. */
  private readonly socket: RelaySocket | null

  constructor(
    readonly pairing: PairedDevice,
    deps: Partial<RelayClientDeps> = {},
  ) {
    this.deps = { ...defaultDeps(), ...deps }
    const create = this.deps.webSocket
    this.socket = create
      ? new RelaySocket({
          url: `ws://127.0.0.1:${this.pairing.loopbackPort}${SOCKET_PATH}`,
          create,
          sessionId: async () => (await this.currentSession()).id,
          now: () => this.deps.now(),
        })
      : null
  }

  /** Closes the event socket. The next `getEvents` opens a new one. */
  closeSocket(): void {
    this.socket?.close()
  }

  get deploymentId(): string {
    return this.pairing.deploymentId
  }

  get deviceId(): string {
    return this.pairing.deviceId
  }

  get needsReauth(): boolean {
    return this.reauthRequired
  }

  /** True once a session has been opened and not yet refused. */
  get connected(): boolean {
    return this.session !== null
  }

  private url(path: string): string {
    return `http://127.0.0.1:${this.pairing.loopbackPort}${path}`
  }

  /** `<prefix>` + 22 base64url characters — the id format of README §1. */
  newId(prefix: string): string {
    return prefix + b64(this.deps.randomBytes(16))
  }

  // -------------------------------------------------------------------------
  // The session
  // -------------------------------------------------------------------------

  /**
   * The current session, opening one if there is none.
   *
   * Also publishes this browser's record agreement key (RLY-4-4). Here rather than inside
   * `negotiate` on purpose: `negotiate` must stay the handshake and nothing else — it is called from
   * `withSession`'s retry path, and a command sent from inside it would recurse through
   * `currentSession`. `ensureSession` is the call a caller makes when it is *about to use* the
   * connection, which is exactly when the app should know where to send record keys.
   */
  async ensureSession(): Promise<void> {
    await this.currentSession()
    await this.publishAgreementKey()
  }

  private async currentSession(): Promise<OpenSession> {
    if (this.session) return this.session
    if (!this.opening) {
      this.opening = this.negotiate().finally(() => {
        this.opening = null
      })
    }
    return this.opening
  }

  /** Drops the session and negotiates a new one. Used by the 401 path and by "reconnect". */
  async reopen(): Promise<void> {
    this.session = null
    await this.currentSession()
  }

  /**
   * Design §6 step 4: challenge, check the device's signature, sign the transcript with the
   * identity key, open.
   *
   * Three things make the session what it is:
   *
   *  - **A fresh agreement key per handshake** (RLY-4-1 결함 6). Never stored: a profile
   *    compromised later must not be able to recompute a session key from the device's agreement
   *    public key, which travelled in the clear.
   *  - **`deviceSignature`** (결함 4). The app signs the same transcript with the identity key this
   *    browser recorded when it paired, and it is checked *before* `/open` — otherwise the
   *    handshake is one-directional and anything that can answer on the port (a relay, once the
   *    exchange is server-mediated) is handed this browser's command plaintexts.
   *  - **A `keyGeneration` that only goes up** (결함 7). Proposed here, enforced by the app. Read
   *    from storage rather than from a field, so a reloaded tab does not propose one the app has
   *    already used.
   */
  private async negotiate(): Promise<OpenSession> {
    const identity = await this.deps.identity(this.deploymentId)
    const keyGeneration = takeKeyGeneration(this.deploymentId)
    const agreeKeys = await this.deps.agreementKeys()
    const publicAgreeJwk = await exportPublicJwk(agreeKeys.publicKey)

    const challenge = await this.postJson<ChallengeResponse>('/v1/connections/challenge', {
      deploymentId: this.deploymentId,
      browserKeyId: identity.browserKeyId,
      browserAgreePublicJwk: publicAgreeJwk,
      keyGeneration,
    })

    // One transcript per role (R-4). Everything after the label is identical, so the builder is
    // written once and the label is the parameter.
    const transcript = (label: string) =>
      new Writer()
        .label(label)
        .str(this.deploymentId)
        .str(challenge.challengeId)
        .str(identity.browserKeyId)
        .bytes(unb64(challenge.serverNonce))
        .bytes(publicJwkToSec1(publicAgreeJwk))
        .bytes(publicJwkToSec1(challenge.deviceAgreePublicJwk))
        .u32(keyGeneration)
        .finish()

    // The device's half, before this browser commits to anything. A challenge nobody could sign
    // for is a challenge from something that is not the paired device.
    await verifyDeviceSignature(
      this.pairing.devicePublicJwk,
      transcript(CONNECT_LABEL_DEVICE),
      challenge.deviceSignature,
    )

    const signature = new Uint8Array(
      await crypto.subtle.sign(
        { name: 'ECDSA', hash: 'SHA-256' },
        identity.signKeys.privateKey,
        bs(transcript(CONNECT_LABEL_BROWSER)),
      ),
    )

    const opened = await this.postJson<OpenResponse>('/v1/connections/open', {
      challengeId: challenge.challengeId,
      browserSignature: b64(signature),
    })

    const keys = await deriveSessionKeys(
      agreeKeys.privateKey,
      await importPeerAgreementKey(challenge.deviceAgreePublicJwk),
      {
        deploymentId: this.deploymentId,
        devicePublic: challenge.deviceAgreePublicJwk,
        browserPublic: publicAgreeJwk,
        pairingId: this.pairing.pairingId,
        keyGeneration,
      },
    )

    this.reauthRequired = false
    this.session = {
      id: opened.sessionId,
      deviceId: opened.deviceId || this.pairing.deviceId,
      keyGeneration: opened.keyGeneration ?? keyGeneration,
      keys,
      browserKeyId: identity.browserKeyId,
      // A new key, so the counter starts over — README §3.1: "바깥은 세션(키 세대)마다 0 부터".
      outboundSeq: 0,
    }
    return this.session
  }

  // -------------------------------------------------------------------------
  // Sealing and opening
  // -------------------------------------------------------------------------

  /**
   * One command, sealed and signed: the only body this client ever POSTs.
   *
   * The four values of `binding` also sit inside the plaintext, and the app compares them after
   * decrypting (README §2.2). They are passed in rather than derived here because a resend after a
   * re-negotiation has to keep the same `commandId` — §3.4 — even though the ciphertext changes.
   */
  async sealCommand(inner: InnerCommand, binding: CommandBindingFrame): Promise<CommandFrame> {
    const session = await this.currentSession()
    const identity = await this.deps.identity(this.deploymentId)

    const seq = session.outboundSeq++
    const expiresAtMs = this.deps.now() + COMMAND_TTL_MS
    const header: EnvelopeHeader = {
      protocolVersion: PROTOCOL_VERSION,
      deploymentId: this.deploymentId,
      keyGeneration: session.keyGeneration,
      senderId: session.browserKeyId,
      targetId: session.deviceId,
      conversationId: inner.conversationId,
      seq: BigInt(seq),
      expiresAtMs: BigInt(expiresAtMs),
      direction: 'browser-to-device',
    }

    const plaintext = new TextEncoder().encode(JSON.stringify(inner))
    const ciphertext = await seal(
      keyForDirection(session.keys, 'browser-to-device'),
      header,
      plaintext,
    )

    const signed: CommandBinding = {
      deploymentId: this.deploymentId,
      commandId: binding.commandId,
      clientRequestId: binding.clientRequestId,
      conversationId: inner.conversationId,
      targetDeviceId: binding.targetDeviceId,
      generation: binding.generation,
      seq: header.seq,
      expiresAtMs: header.expiresAtMs,
    }
    const signature = await signCommand(identity.signKeys.privateKey, signed, ciphertext)

    return {
      binding,
      envelope: {
        protocolVersion: header.protocolVersion,
        deploymentId: header.deploymentId,
        keyGeneration: header.keyGeneration,
        senderId: header.senderId,
        targetId: header.targetId,
        conversationId: header.conversationId,
        seq,
        expiresAtMs,
        direction: 'browser-to-device',
        ciphertext: b64(ciphertext),
        signature: b64(signature),
      },
    }
  }


  /**
   * Opens one `device-to-browser` envelope and asserts the plaintext is an event of §4.2.
   *
   * Command answers and the event stream go through here. Read routes that answer a plain result
   * object (`GET /v1/capabilities`, `GET /v1/conversations`) use [`openInner`] instead — they are
   * sealed the same way but their plaintext is not an event and must not be typed as one.
   */
  async openEvent(frame: OuterEnvelope | { envelope: OuterEnvelope }): Promise<InnerEvent> {
    const envelope = 'envelope' in frame ? frame.envelope : frame
    return assertEvent(await this.openInner(envelope), envelope.conversationId)
  }

  /**
   * Opens one `device-to-browser` envelope, in the order of README §5 — version, deployment,
   * expiry, AEAD, then JSON. Events carry no signature: the direction key is the sender
   * authentication, and only the paired device holds it.
   */
  async openInner(frame: OuterEnvelope | { envelope: OuterEnvelope }): Promise<unknown> {
    const envelope = 'envelope' in frame ? frame.envelope : frame
    const session = this.session
    if (!session) throw new RelayError('NEEDS_REAUTH', 'no open session to decrypt with')

    if (envelope.protocolVersion !== PROTOCOL_VERSION) {
      throw new RelayError(
        'PROTOCOL',
        `unsupported protocolVersion ${String(envelope.protocolVersion)}`,
      )
    }
    // D8. The same check the app makes in the other direction: an envelope minted for another
    // deployment must not open here even if it would decrypt.
    if (envelope.deploymentId !== this.deploymentId) {
      throw new RelayError('PROTOCOL', 'envelope belongs to another deployment')
    }
    if (envelope.direction !== 'device-to-browser') {
      throw new RelayError('PROTOCOL', 'inbound envelope is not device-to-browser')
    }
    if (Number(envelope.expiresAtMs) + INBOUND_EXPIRY_LEEWAY_MS < this.deps.now()) {
      throw new RelayError('PROTOCOL', 'envelope expired')
    }

    const header: EnvelopeHeader = {
      protocolVersion: envelope.protocolVersion,
      deploymentId: envelope.deploymentId,
      keyGeneration: envelope.keyGeneration,
      senderId: envelope.senderId,
      targetId: envelope.targetId,
      conversationId: envelope.conversationId,
      seq: BigInt(envelope.seq),
      expiresAtMs: BigInt(envelope.expiresAtMs),
      direction: 'device-to-browser',
    }

    let plaintext: Uint8Array
    try {
      plaintext = await openAead(
        keyForDirection(session.keys, 'device-to-browser'),
        header,
        unb64(envelope.ciphertext),
      )
    } catch (e) {
      // A generation mismatch and a forgery look the same from here; the caller re-opens once and
      // finds out which it was.
      throw new RelayError('PROTOCOL', `AEAD opening failed: ${(e as Error)?.message ?? e}`)
    }

    try {
      return JSON.parse(new TextDecoder().decode(plaintext)) as unknown
    } catch {
      throw new RelayError('PROTOCOL', 'inner message is not JSON')
    }
  }

  // -------------------------------------------------------------------------
  // Routes
  // -------------------------------------------------------------------------

  /** `GET /v1/health` — the one plaintext answer, and the one that needs no session. */
  async health(): Promise<boolean> {
    try {
      const response = await this.deps.fetch(this.url('/v1/health'), { method: 'GET' })
      return response.ok
    } catch {
      return false
    }
  }

  /** `GET /v1/capabilities` (README §8) — sealed, so it needs a session like everything else. */
  async capabilities(): Promise<CapabilitiesBody> {
    const body = asObject(await this.getSealed('/v1/capabilities'), 'capabilities')
    const features = body['features']
    if (!features || typeof features !== 'object' || Array.isArray(features)) {
      throw new RelayError('PROTOCOL', 'capabilities answered no feature table')
    }
    const versions = body['protocolVersions']
    return {
      protocolVersions: Array.isArray(versions) ? (versions as number[]) : [PROTOCOL_VERSION],
      appVersion: typeof body['appVersion'] === 'string' ? body['appVersion'] : undefined,
      features: features as Record<string, string>,
      deploymentId: typeof body['deploymentId'] === 'string' ? body['deploymentId'] : undefined,
      deviceId: typeof body['deviceId'] === 'string' ? body['deviceId'] : undefined,
    }
  }

  /** `GET /v1/conversations` (README §8) — the conversations this session may see (D8). */
  async listConversations(): Promise<ConversationSummary[]> {
    const body = asObject(await this.getSealed('/v1/conversations'), 'conversations')
    const rows = body['conversations']
    if (!Array.isArray(rows)) {
      throw new RelayError('PROTOCOL', 'the conversations route did not answer a list')
    }
    return rows.filter(
      (row): row is ConversationSummary =>
        !!row && typeof row === 'object' && typeof (row as ConversationSummary).conversationId === 'string',
    )
  }

  /**
   * `GET /v1/conversations/:id` (README §8) — the snapshot *and* the event cursor it was taken at.
   *
   * The two travel together on purpose: §4.3 says reading the snapshot and subscribing separately
   * loses whatever happened in between, so the poll loop starts from the cursor this body carries
   * rather than from anything inside the snapshot.
   */
  async readConversation(conversationId: string): Promise<ConversationRead> {
    const body = asObject(
      await this.getSealed(`/v1/conversations/${encodeURIComponent(conversationId)}`),
      'conversation',
    )
    const snapshot = assertEvent(body['snapshot'], conversationId)
    if (snapshot.type !== 'conversation.snapshot') {
      throw new RelayError('PROTOCOL', 'the conversation route did not answer a snapshot')
    }
    return { snapshot, cursor: asCursor(body['cursor']) }
  }

  /**
   * `GET /v1/conversations/:id/history?generation=&seq=` (IST-26) — one page of the turns recorded
   * before `before`, read backwards from the snapshot's `historyBefore`.
   */
  async readHistory(conversationId: string, before: HistoryCursor): Promise<HistoryPage> {
    const body = asObject(
      await this.getSealed(
        `/v1/conversations/${encodeURIComponent(conversationId)}/history` +
          `?generation=${before.generation}&seq=${before.seq}`,
      ),
      'history',
    )
    const turns = body['turns']
    if (!Array.isArray(turns)) {
      throw new RelayError('PROTOCOL', 'the history route did not answer a list')
    }
    const next = body['before'] as Partial<HistoryCursor> | null | undefined
    return {
      turns: turns as ConversationTurn[],
      before:
        next && typeof next.generation === 'number' && typeof next.seq === 'number'
          ? { generation: next.generation, seq: next.seq }
          : null,
    }
  }

  /**
   * Tells the app which long-term key to wrap this browser's **record keys** to (RLY-4-4).
   *
   * Sent once per session, right after one opens, because that is the moment three things are
   * simultaneously true: the app has agreed to talk to this browser key, the loopback is reachable,
   * and the identity key that has to sign the claim is loaded. A browser that never opens a session
   * never needs record keys either — it cannot read anything.
   *
   * **Idempotent and best-effort.** Re-registering the same key is a no-op for the app (it rewrites
   * the same two columns), and a failure is swallowed: without it this browser simply receives no
   * key envelopes and 원격 기록 stays unreadable, which is a degraded state the UI already renders.
   * Failing the session over it would take away the direct connection too, which works fine.
   *
   * Returns whether the app accepted it, so a caller that wants to report the degraded state can.
   */
  async publishAgreementKey(): Promise<boolean> {
    const session = await this.currentSession()
    if (this.agreementPublishedFor === session.id) return true

    try {
      const identity = await this.deps.identity(this.deploymentId)
      const claim = await claimAgreementKey(
        identity.signKeys.privateKey,
        this.deploymentId,
        identity.browserKeyId,
        identity.publicRecordAgreeJwk,
      )
      const commandId = this.newId('cmd_')
      const inner: InnerCommand = {
        type: 'browser.register-agreement',
        commandId,
        clientRequestId: this.newId('req_'),
        // The control conversation (§2.3): this is about the browser, not about one conversation.
        conversationId: CONTROL_CONVERSATION_ID,
        generation: 0,
        issuedAtMs: this.deps.now(),
        expectedRevision: null,
        agreePublicJwk: claim.agreementPublicKey,
        claim: claim.signature,
      }
      // `browserKeyId` is deliberately absent from the payload — the app takes the subject from the
      // key that signed this frame. See README §3.2 기록 키 수신자 등록.
      await this.sendCommand(inner, {
        commandId,
        clientRequestId: inner.clientRequestId,
        targetDeviceId: session.deviceId,
        generation: 0,
      })
      this.agreementPublishedFor = session.id
      return true
    } catch {
      return false
    }
  }

  /** A sealed GET, opened into whatever the route put inside. */
  async getSealed(path: string): Promise<unknown> {
    const envelope = await this.withSession<OuterEnvelope>((session) =>
      this.deps.fetch(this.url(path), { method: 'GET', headers: sessionHeaders(session) }),
    )
    return this.openInner(envelope)
  }

  /**
   * `GET /v1/conversations/:id/events?after=<seq>` (README §8) — **one** sealed envelope whose
   * plaintext is `{ events, cursor, generation }`, held for up to 25 s.
   *
   * `events: []` is that long poll timing out, not an error — and it still carries a cursor, which
   * is why the page rather than the last event is what moves the loop forward. `after: -1` (or
   * omitted) reads from the start.
   *
   * `wait` shortens the hold, `0` being "answer now" (RLY-5-125); absent is the app's full hold.
   *
   * Asked over the event socket when one can be had, where every pull is held — a held pull there
   * costs no connection, so `wait` is ignored. Over HTTP otherwise, including when the socket
   * closed while this was waiting on it.
   */
  async getEvents(
    conversationId: string,
    afterSeq: number,
    options: { wait?: number } = {},
  ): Promise<EventPage> {
    if (this.socket) {
      let answer: SocketPage | null
      try {
        answer = await this.socket.pull(conversationId, afterSeq)
      } catch (e) {
        const status = e instanceof SocketRefusal ? e.status : 0
        throw new RelayError('REFUSED', `the app answered ${status}`, status)
      }
      // Closed on purpose (the transport was disposed): the loop asking has stopped, and a page
      // from a generation below any real one is read by it as nothing new.
      if (answer?.envelope === null) return { events: [], cursor: afterSeq, generation: -1 }
      if (answer) {
        const page = await this.pageFrom(answer.envelope as OuterEnvelope, conversationId)
        return page.events.length === 0 && answer.held ? { ...page, held: true } : page
      }
    }
    const wait = options.wait === undefined ? '' : `&wait=${options.wait}`
    const path = `/v1/conversations/${encodeURIComponent(conversationId)}/events?after=${afterSeq}${wait}`
    const envelope = await this.withSession<OuterEnvelope>((session) =>
      this.deps.fetch(this.url(path), { method: 'GET', headers: sessionHeaders(session) }),
    )
    return this.pageFrom(envelope, conversationId)
  }

  /** The `{ events, cursor, generation }` inside one events envelope, checked row by row. */
  private async pageFrom(envelope: OuterEnvelope, conversationId: string): Promise<EventPage> {
    const body = asObject(await this.openInner(envelope), 'events')
    const rows = body['events']
    if (!Array.isArray(rows)) {
      throw new RelayError('PROTOCOL', 'the events route did not answer a list')
    }
    // Checked one by one against the conversation the request named: the envelope no longer binds
    // an event to a conversation, so this is the only place that pairing is still verified.
    const events = rows.map((row) => assertEvent(row, conversationId))
    const generation = typeof body['generation'] === 'number' ? (body['generation'] as number) : 0
    return { events, cursor: asCursor(body['cursor']), generation }
  }

  /**
   * `POST /v1/conversations/:id/commands`. Resealed rather than replayed on a re-negotiation: the
   * keys changed, so the ciphertext must, but `commandId` stays put and the app's de-duplication
   * key is `(deploymentId, commandId)` — §3.4. That is the whole reason this takes the inner
   * message instead of a body.
   */
  async sendCommand(inner: InnerCommand, binding: CommandBindingFrame): Promise<InnerEvent> {
    return this.postCommand(
      `/v1/conversations/${encodeURIComponent(inner.conversationId)}/commands`,
      inner,
      binding,
    )
  }

  /**
   * `GET /v1/commands/:commandId` — what happened to one command (RLY-5-1).
   *
   * Asked after a receipt was lost, and only then: the answer decides whether resending is the right
   * thing to do. See `sendWithAckRecovery` in `transportShared.ts` for the rule; this is only the
   * loopback's half of the question the relay has answered since RLY-4-2.
   *
   * `null` for both "no record of it" and "accepted, still running" — the two states that have no
   * outcome yet. The route distinguishes them (`unknown` / `accepted`) and this deliberately does
   * not: a caller must not report a running turn as finished, and the only thing it does with the
   * answer is decide whether it has one.
   */
  async commandStatus(conversationId: string, commandId: string): Promise<InnerEvent | null> {
    const body = asObject(
      await this.getSealed(`/v1/commands/${encodeURIComponent(commandId)}`),
      'command status',
    )
    const event = body['event']
    if (!event) return null
    // Checked against the conversation the *caller* named, not against the one the route reported:
    // the answer is about a command this browser sent, and it knows where it sent it.
    return assertEvent(event, conversationId)
  }

  /**
   * `POST /v1/conversations/:id/attachments` — same frame, own route (RLY-3-5).
   *
   * Separate from `sendCommand` because this is the only route whose body may pass the app's
   * 64 KiB cap, and the app refuses anything but an `attachment.put` on it. A file chunk sent to
   * `/commands` is refused for its size; any other command sent here is refused for its type.
   */
  async sendAttachment(inner: InnerCommand, binding: CommandBindingFrame): Promise<InnerEvent> {
    return this.postCommand(
      `/v1/conversations/${encodeURIComponent(inner.conversationId)}/attachments`,
      inner,
      binding,
    )
  }

  /** `POST /v1/conversations/:id/permissions/:permissionId/respond` — same frame, own route. */
  async respondPermission(
    inner: InnerCommand & { permissionId: string },
    binding: CommandBindingFrame,
  ): Promise<InnerEvent> {
    const path =
      `/v1/conversations/${encodeURIComponent(inner.conversationId)}` +
      `/permissions/${encodeURIComponent(inner.permissionId)}/respond`
    return this.postCommand(path, inner, binding)
  }

  private async postCommand(
    path: string,
    inner: InnerCommand,
    binding: CommandBindingFrame,
  ): Promise<InnerEvent> {
    const envelope = await this.withSession<OuterEnvelope>(async () => {
      // Sealed and handed to `fetch` one at a time, so frames leave in `seq` order. Sealing and
      // signing finish unevenly, and the app refuses a `seq` below one it already accepted
      // (`frame-seq-replay`, read here as a blocked origin) — commands sent together at page load
      // were failing that way (IST-86-8). Only the sealing waits; the requests still overlap.
      let sent!: Promise<Response>
      const turn = this.sendTurn.then(async () => {
        const frame = await this.sealCommand(inner, binding)
        sent = this.deps.fetch(this.url(path), {
          method: 'POST',
          headers: {
            'content-type': 'application/json',
            ...sessionHeaders(await this.currentSession()),
          },
          body: JSON.stringify(frame),
        })
      })
      this.sendTurn = turn.catch(() => {})
      await turn
      return sent
    })
    return this.openEvent(envelope)
  }

  /** The tail of the sealing queue `postCommand` runs through. */
  private sendTurn: Promise<void> = Promise.resolve()

  // -------------------------------------------------------------------------
  // HTTP
  // -------------------------------------------------------------------------

  /**
   * Runs a session-bound request, and runs it a second time under a fresh session if the app
   * answered 401. Exactly once: a second 401 means the approval itself is gone (the browser key
   * was revoked, the device was un-enrolled) and retrying forever would hide that behind a
   * spinner. Design §2's `다시 인증 필요` is that state.
   */
  private async withSession<T>(run: (session: OpenSession) => Promise<Response>): Promise<T> {
    let session = await this.currentSession()
    let response = await this.fetchGuarded(() => run(session))

    if (response.status === 401) {
      this.session = null
      session = await this.currentSession()
      response = await this.fetchGuarded(() => run(session))
      if (response.status === 401) {
        this.session = null
        this.reauthRequired = true
        throw new RelayError('NEEDS_REAUTH', 'the app refused the re-opened session', 401)
      }
    }
    return this.readJson<T>(response)
  }

  /** The handshake's own POST: no session header, and a 401 here is not retried. */
  private async postJson<T>(path: string, body: unknown): Promise<T> {
    const response = await this.fetchGuarded(() =>
      this.deps.fetch(this.url(path), {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(body),
      }),
    )
    if (response.status === 401 || response.status === 409) {
      this.reauthRequired = true
      throw new RelayError('NEEDS_REAUTH', `the app refused ${path}`, response.status)
    }
    return this.readJson<T>(response)
  }

  /** Turns the transport-level failures into the two codes the UI distinguishes. */
  private async fetchGuarded(run: () => Promise<Response>): Promise<Response> {
    let response: Response
    try {
      response = await run()
    } catch (e) {
      // The app is not running, or the browser blocked it (local network permission, mixed
      // content, CSP `connect-src`). design §6 asks that this be shown, not swallowed.
      throw new RelayError('DISCONNECTED', String((e as Error)?.message ?? e))
    }
    if (response.status === 403) {
      // D8: the session is bound to one deployment and the app checks `Origin` against it.
      throw new RelayError('BLOCKED_ORIGIN', 'the app refused this origin', 403)
    }
    return response
  }

  private async readJson<T>(response: Response): Promise<T> {
    if (!response.ok) {
      throw new RelayError('REFUSED', `the app answered ${response.status}`, response.status)
    }
    try {
      return (await response.json()) as T
    } catch {
      throw new RelayError('PROTOCOL', 'the app answered with something that is not JSON')
    }
  }
}

function sessionHeaders(session: OpenSession): Record<string, string> {
  // The one credential a loopback request carries. `Origin` is set by the browser and is
  // deliberately absent here (see the file header).
  return { 'X-Relay-Session': session.id }
}

/** README §5 step 7: an inner message this build cannot name is not handled as if it were. */
/** A sealed read route's plaintext, which README §8 says is always an object. */
function asObject(inner: unknown, route: string): Record<string, unknown> {
  if (!inner || typeof inner !== 'object' || Array.isArray(inner)) {
    throw new RelayError('PROTOCOL', `the ${route} route did not answer an object`)
  }
  return inner as Record<string, unknown>
}

/** `-1` is "nothing recorded", and so is anything that is not a number. */
function asCursor(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : -1
}

function assertEvent(inner: unknown, conversationId: string): InnerEvent {
  if (!inner || typeof inner !== 'object' || Array.isArray(inner)) {
    throw new RelayError('PROTOCOL', 'inner message is not an object')
  }
  const record = inner as Record<string, unknown>
  const type = record['type']
  if (typeof type !== 'string' || !isEventType(type)) {
    throw new RelayError('PROTOCOL', `unknown inner event type "${String(type)}"`)
  }
  if (record['conversationId'] !== conversationId) {
    throw new RelayError('PROTOCOL', 'inner.conversationId does not match the envelope')
  }
  return record as unknown as InnerEvent
}

export { CONTROL_CONVERSATION_ID, ProtocolError }
