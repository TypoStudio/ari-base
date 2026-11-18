// The server-relayed connection to a relay app on another computer (RLY-4-5).
//
// The loopback client (`client.ts`) and this one answer the same nine-member [`RelayChannel`], so
// `LocalRelayTransport`'s whole command engine runs over either. Everything that differs between the
// two paths is in this file, and it comes down to three things:
//
//  1. **There is no session, so there is no session key.** The loopback derives one per handshake
//     from an ECDH exchange over the port. Here the two ends never speak directly, and after the
//     RLY-4-4 browser approval the only shared secret is the conversation's **record key**, delivered
//     as a per-recipient key envelope the app signed. Commands therefore travel under a key derived
//     from it (`deriveRecordCommandKey`), which is what keeps the command nonce space (`u32(2)`) away
//     from the records' (`u32(3|4)`) — design §7.2, and RLY-4-1 결함 1 for why that separation is not
//     cosmetic.
//
//  2. **There are no read routes.** The relay surface is a queue: `POST …/commands`,
//     `GET …/events`, `GET …/key-envelopes`, `DELETE …`. The loopback's three sealed `GET`s
//     (`capabilities`, `conversations`, `conversations/:id`) have no relayed equivalent, so they are
//     answered here from a `capabilities.get` command and from the event log respectively.
//
//  3. **A POST is a delivery receipt, not an outcome.** The server answers
//     `{ commandId, created, state, cursor }` — it has not reached the app yet. The app's own
//     `command.accepted|rejected|completed` arrives later on the event stream, so `sendCommand`
//     enqueues and then *waits for that event*. Design §8: "브라우저의 전달 완료 표시는 실행 완료와
//     구분한다". A transport that resolved on the 200 would report every queued command as done,
//     including the ones sent to an app that is switched off.
//
// **Nothing in a request body here is plaintext business data.** The only body is `{ deviceId,
// commandId, browserKeyId, envelope, expiresAtMs }`, and `envelope.ciphertext` is the only place the
// command lives. `remoteClient.test.ts` asserts that with a canary planted in the inner message.

import {
  COMMAND_TTL_MS,
  PROTOCOL_VERSION,
  RelayError,
  RelayNoAnswerError,
  type CapabilitiesBody,
  type ConversationRead,
  type ConversationSummary,
  type EventPage,
} from './client'
import { getOrCreateIdentity, type BrowserIdentity } from './crypto/identityStore'
import { seal, open as openAead, type EnvelopeHeader } from './crypto/envelope'
import { signCommand, type CommandBinding } from './crypto/identity'
import { b64, unb64, type PublicJwk } from './crypto/keys'
import {
  RecordError,
  deriveRecordCommandKeys,
  openRecordEvent,
  unwrapRecordKey,
  type KeyEnvelope,
  type RecordHeader,
  type RecordKey,
} from './crypto/records'
import type {
  AttachmentContext,
  AttachmentPresign,
  AttachmentPresignRequest,
} from './remoteAttachments'
import {
  CONTROL_CONVERSATION_ID,
  isEventType,
  type OuterEnvelope,
  type CommandBindingFrame,
  type CommandFrame,
  type InnerCommand,
  type InnerEvent,
} from './protocol'

/** How long `sendCommand` waits for the app's own answer before giving up. */
export const REMOTE_COMMAND_TIMEOUT_MS = 60_000

/** The long-poll hold the events route is asked for, in seconds (README §8's 25 s, server-side). */
export const REMOTE_POLL_WAIT_SECONDS = 25

/** Gap between [`RemoteRelayClient.pump`] passes while a command is outstanding. */
export const PUMP_INTERVAL_MS = 250

/**
 * Hard ceiling on pump passes, as a number of iterations rather than a clock reading.
 *
 * The loop's real exit is the last pending command settling, and `awaitAnswer`'s timer guarantees
 * that happens. This is the belt to that braces: an injected `sleep` that resolves immediately, or a
 * clock that does not advance, would otherwise turn the loop into a spin. Sized to the command
 * timeout at the normal interval, so it never fires before the timeout does in production.
 */
export const MAX_PUMP_PASSES = Math.ceil(REMOTE_COMMAND_TIMEOUT_MS / PUMP_INTERVAL_MS)

/** `localStorage` prefix of the outbound command counter. See [`takeCommandSeq`]. */
export const COMMAND_SEQ_STORAGE_PREFIX = 'relay-cmd-seq:'

/** Which relay app on which deployment, as the target list names it. */
export interface RemoteDeviceTarget {
  /** This page's own origin. A target for any other deployment is not offered (D8). */
  deploymentId: string
  deviceId: string
  deviceName: string
  /** The device identity key, from `GET /devices`. What must have signed every key envelope. */
  devicePublicJwk: PublicJwk
}

/**
 * The outbound `seq` for one `(deployment, conversation, key generation)`, reserved before use.
 *
 * **This is a correctness requirement, not a convenience.** The AEAD nonce is
 * `u32(direction) ‖ u64(seq)` (`crypto/envelope.ts`), and the command key is derived from the record
 * key, which is per conversation *and generation* — so it survives a reload, a second tab and a
 * re-login. A counter held in memory would restart at 0 in all three cases and repeat a nonce under a
 * live key, which is a total loss of confidentiality for the two messages involved, not a glitch.
 *
 * The loopback client is safe with an in-memory counter for the opposite reason: its key changes with
 * every session, so resetting the counter is exactly what it must do.
 *
 * Reserved with a read-modify-write before the value is used, so two tabs interleave instead of
 * colliding, and a crash between reserving and sending wastes a number rather than reusing one. The
 * same pattern and the same reasoning as `pairing.ts::takeKeyGeneration`.
 *
 * The generation is part of the key, so a counter for a generation that has rolled over is dead and
 * its absence after a `localStorage` clear is harmless — the new generation starts its own at 0.
 */
export function takeCommandSeq(
  deploymentId: string,
  conversationId: string,
  keyGeneration: number,
): number {
  const key = `${COMMAND_SEQ_STORAGE_PREFIX}${deploymentId}|${conversationId}|${keyGeneration}`
  if (typeof localStorage === 'undefined') {
    throw new RelayError(
      'PROTOCOL',
      'no storage to reserve a command sequence number in; refusing to risk a nonce reuse',
    )
  }
  const stored = Number(localStorage.getItem(key))
  const next = Number.isSafeInteger(stored) && stored >= 0 ? stored : 0
  localStorage.setItem(key, String(next + 1))
  return next
}

/** Forgets the counters of one conversation — after a share-off deleted the server's copy. */
export function forgetCommandSeqs(deploymentId: string, conversationId: string): void {
  if (typeof localStorage === 'undefined') return
  const prefix = `${COMMAND_SEQ_STORAGE_PREFIX}${deploymentId}|${conversationId}|`
  const doomed: string[] = []
  for (let i = 0; i < localStorage.length; i++) {
    const key = localStorage.key(i)
    if (key && key.startsWith(prefix)) doomed.push(key)
  }
  for (const key of doomed) localStorage.removeItem(key)
}

/** One row of `GET /api/agent/relay/conversations/:id/events` (RLY-4-2). */
interface WireEventRow {
  conversationId: string
  seq: number
  /** The **execution** generation (README §4.3), not the record key generation. */
  generation: number
  /**
   * The server's copy of the record's `kind`, part of its key since RLY-4-2 made it
   * `(conversationId, generation, seq, kind)` so a snapshot and an event at one `seq` coexist.
   *
   * Routing metadata only — the authenticated one is inside the record, where it picks the nonce
   * tag. Compared against it below: a server that relabelled a snapshot as an event would otherwise
   * send this reader to nonce tag 3 and produce an opaque decrypt failure instead of a clear refusal.
   */
  kind?: 'event' | 'snapshot'
  /** The serialised record — a [`WireRecord`], verbatim as the device wrote it. */
  envelope: string
}

/** The shape `GET /api/agent/relay/conversations/:id/events` answers (RLY-4-2). */
interface WireEventPage {
  events: WireEventRow[]
  cursor: number
  generation: number
}

/**
 * A sealed record as the app writes it (RLY-4-3b).
 *
 * **Six fields, not the nine of README §2.1.** A record is not a session envelope: there is no
 * `senderId`/`targetId` (the record key names the audience), no `direction` (records only travel one
 * way) and no `expiresAtMs` (a record is storage, not a message with a TTL). These six are exactly
 * the `RecordHeader` of `crypto/records.ts`, and the AAD is rebuilt from the **fields** rather than
 * from this JSON text — README §2.1's rule, because two languages guarantee nothing about key order
 * or whitespace.
 */
interface WireRecord {
  protocolVersion: number
  deploymentId: string
  conversationId: string
  /** The **record key** generation. */
  keyGeneration: number
  seq: number
  kind: 'event' | 'snapshot'
  /** base64url of `ciphertext ‖ 16-byte tag`. */
  ciphertext: string
}

/** The shape `POST /api/agent/relay/conversations/:id/commands` answers (RLY-4-2). */
interface EnqueueReceipt {
  commandId: string
  created: boolean
  state: string
  cursor: number
  deviceId: string
}

/** `DELETE /api/agent/relay/conversations/:id` — share-off (README §6.1, design §7). */
export interface ConversationDeletion {
  events: number
  keyEnvelopes: number
  conversations: number
  /** How long a backup may still hold the ciphertext. Shown to the user verbatim. */
  backupRetentionDays: number
}

/** The parts of the world this client touches, injected so the tests can drive it in node. */
export interface RemoteRelayClientDeps {
  /** The authenticated tracker fetchers. Injected as a set so a test replaces all three at once. */
  getJson: <T>(path: string) => Promise<T>
  postJson: <T>(path: string, body: unknown) => Promise<T>
  delJson: <T>(path: string) => Promise<T>
  now: () => number
  identity: (deploymentId: string) => Promise<BrowserIdentity>
  randomBytes: (length: number) => Uint8Array
  /** Between pump passes. Injected so a test can drive the wait with fake timers. */
  sleep: (ms: number) => Promise<void>
  /** How long to wait for the app's answer. Injected only so a test need not wait a real minute. */
  commandTimeoutMs: number
}

/**
 * `@/api/client` is imported **lazily**, not at module scope.
 *
 * It pulls in `@/i18n`, whose module body reads `localStorage` — so a static import would make this
 * module, and everything that imports it, unloadable anywhere without a DOM. `agentTargetStore` and
 * `agent/relay/draft.ts` are both in that graph, and `draft.test.ts` runs under node. Deferring the
 * import to first use costs one microtask and keeps the graph importable.
 */
function defaultDeps(): RemoteRelayClientDeps {
  const tracker = () => import('@/api/client')
  return {
    getJson: async (path) => (await tracker()).get(path, { silent: true }),
    postJson: async (path, body) => (await tracker()).post(path, body, { silent: true }),
    delJson: async (path) => (await tracker()).del(path, { silent: true }),
    now: () => Date.now(),
    identity: (deploymentId) => getOrCreateIdentity(deploymentId, { remember: true }),
    randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
    sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
    commandTimeoutMs: REMOTE_COMMAND_TIMEOUT_MS,
  }
}

/**
 * One conversation's record key and the two command keys derived from it. Memory only (design §7.2).
 *
 * Both directions, because the relayed path needs both: `commandKey` seals what this browser sends,
 * `responseKey` opens the `resultEnvelope` the app acked with. Keyed by generation like everything
 * else here — the derivation binds the generation, so a rotation changes both.
 */
interface GenerationKeys {
  keyGeneration: number
  recordKey: RecordKey
  /** `browser-to-device`, for sealing. */
  commandKey: Uint8Array
  /** `device-to-browser`, for opening the app's command results. */
  responseKey: Uint8Array
}

/** A command waiting for the app's own `command.*` event to come back over the stream. */
interface PendingCommand {
  conversationId: string
  resolve: (event: InnerEvent) => void
  reject: (error: unknown) => void
  timer: ReturnType<typeof setTimeout>
}

/** `GET /api/agent/relay/conversations/:id/commands/:commandId` (RLY-4-2). */
interface WireCommandRow {
  commandId: string
  state: string
  ackedAt: string | null
  /** The sealed §2.1 answer the device acked with, or `null` while it is still unacked. */
  resultEnvelope: string | null
}

export class RemoteRelayClient {
  private readonly deps: RemoteRelayClientDeps
  /**
   * Record keys per `(conversation, generation)`, **in memory only**. Never persisted: design §7.2
   * keeps record keys out of anything that outlives the tab on the browser side, and a reload can
   * always ask for the envelope again.
   */
  private readonly keys = new Map<string, GenerationKeys>()
  /** In-flight `key-envelopes` fetches, so ten events of one generation cause one request. */
  private readonly fetching = new Map<string, Promise<GenerationKeys>>()
  private readonly pending = new Map<string, PendingCommand>()
  /**
   * Where [`pump`] has read to, per conversation. Deliberately **not** the `EventPoller`'s cursor:
   * the server's `after=` is a filter and not a queue, so two readers of one conversation each see
   * everything past their own position and neither steals from the other.
   */
  private readonly pumpCursors = new Map<string, number>()
  /** Conversations with a pump running, so N commands in flight share one loop. */
  private readonly pumping = new Set<string>()
  /** What the app answered `capabilities.get` with, cached for the life of the client. */
  private capabilityAnswer: CapabilitiesBody | null = null
  /** The newest snapshot seen per conversation, so `readConversation` has something to answer. */
  private readonly snapshots = new Map<string, ConversationRead>()
  private reauthRequired = false

  constructor(
    readonly target: RemoteDeviceTarget,
    deps: Partial<RemoteRelayClientDeps> = {},
  ) {
    this.deps = { ...defaultDeps(), ...deps }
  }

  get deploymentId(): string {
    return this.target.deploymentId
  }

  get deviceId(): string {
    return this.target.deviceId
  }

  get needsReauth(): boolean {
    return this.reauthRequired
  }

  /** `<prefix>` + 22 base64url characters — the id format of README §1. */
  newId(prefix: string): string {
    return prefix + b64(this.deps.randomBytes(16))
  }

  // -------------------------------------------------------------------------
  // Record keys
  // -------------------------------------------------------------------------

  /**
   * The record key for one `(conversation, generation)`, fetched once and cached.
   *
   * `GET …/key-envelopes?browserKeyId=` is asked **per conversation**, not per generation: the route
   * answers every generation this browser may read in one body, so a conversation whose generation
   * just rolled over costs one request rather than one per event. Every returned envelope is unwrapped
   * and cached, which is why `keyEnvelopes fetched once per generation` holds even when the app
   * rotates mid-stream.
   *
   * A generation with no envelope is **not** an error to paper over: it is either a revoked browser
   * (design §7.2 rotates the generation on revocation precisely so this happens) or a browser whose
   * record agreement claim never reached the app. Both are reported, never retried into a loop.
   */
  private async generationKeys(
    conversationId: string,
    keyGeneration: number,
  ): Promise<GenerationKeys> {
    const cacheKey = `${conversationId}|${keyGeneration}`
    const cached = this.keys.get(cacheKey)
    if (cached) return cached

    const inFlight = this.fetching.get(cacheKey)
    if (inFlight) return inFlight

    const load = this.loadKeyEnvelopes(conversationId, keyGeneration)
      .then((keys) => {
        if (!keys) throw new RelayError('PROTOCOL', `no readable record key for key generation ${keyGeneration}`)
        return keys
      })
      .finally(() => {
        this.fetching.delete(cacheKey)
      })
    this.fetching.set(cacheKey, load)
    return load
  }

  private async loadKeyEnvelopes(
    conversationId: string,
    keyGeneration: number | null,
  ): Promise<GenerationKeys | null> {
    const identity = await this.deps.identity(this.deploymentId)
    const path =
      `/agent/relay/conversations/${encodeURIComponent(conversationId)}/key-envelopes` +
      `?browserKeyId=${encodeURIComponent(identity.browserKeyId)}`

    const body = await this.request<{ keyEnvelopes?: KeyEnvelope[] }>(() =>
      this.deps.getJson(path),
    )
    const envelopes = Array.isArray(body?.keyEnvelopes) ? body.keyEnvelopes : []
    if (!envelopes.length) {
      // RLY-4-4's `plan_for_browser` returns an empty list rather than wrapping a record key to a
      // key the server nominated, so "no rows" is the honest answer for a browser the app has not
      // approved for records yet — not a transport failure to retry.
      throw new RelayError(
        'NEEDS_REAUTH',
        'the app has published no record keys for this browser; approve it on the target computer',
      )
    }

    let mine: GenerationKeys | null = null
    for (const envelope of envelopes) {
      let recordKey: RecordKey
      try {
        recordKey = await unwrapRecordKey(
          envelope,
          {
            deploymentId: this.deploymentId,
            browserKeyId: identity.browserKeyId,
            agreementKeys: identity.recordAgreeKeys,
            appIdentityPublicJwk: this.target.devicePublicJwk,
          },
          PROTOCOL_VERSION,
        )
      } catch (e) {
        // One unreadable envelope does not condemn the rest: a generation this browser was revoked
        // at sits in the same body as the one it may still read.
        if (e instanceof RecordError) continue
        throw e
      }
      const ctx = {
        deploymentId: this.deploymentId,
        conversationId,
        keyGeneration: envelope.keyGeneration,
      }
      const commandKeys = await deriveRecordCommandKeys(recordKey, ctx)
      const entry: GenerationKeys = {
        keyGeneration: envelope.keyGeneration,
        recordKey,
        commandKey: commandKeys.browserToDevice,
        responseKey: commandKeys.deviceToBrowser,
      }
      this.keys.set(`${conversationId}|${envelope.keyGeneration}`, entry)
      if (envelope.keyGeneration === keyGeneration) mine = entry
    }

    if (!mine && keyGeneration !== null) {
      // A generation this browser holds no key for is a revoked browser (design §7.2 rotates the
      // generation precisely so that happens) or a key envelope that has not been published yet.
      throw new RelayError(
        'PROTOCOL',
        `no readable record key for key generation ${keyGeneration}`,
      )
    }
    return mine
  }

  /**
   * The keys to **seal** with: the newest generation this browser holds for that conversation.
   *
   * Newest rather than the one an event named, because sealing is outbound — the app writes under
   * its current generation and will refuse a command sealed under a superseded one. Fetching first
   * when nothing is cached is what makes the first command of a session work without a prior event.
   */
  private async sealingKeys(conversationId: string): Promise<GenerationKeys> {
    let newest: GenerationKeys | null = null
    for (const [key, entry] of this.keys) {
      if (key.slice(0, key.lastIndexOf('|')) !== conversationId) continue
      if (!newest || entry.keyGeneration > newest.keyGeneration) newest = entry
    }
    if (newest) return newest
    // Nothing cached: one fetch brings every generation this browser may read, and the highest of
    // them is the one the app is writing under.
    await this.loadKeyEnvelopes(conversationId, null)
    for (const [key, entry] of this.keys) {
      if (key.slice(0, key.lastIndexOf('|')) !== conversationId) continue
      if (!newest || entry.keyGeneration > newest.keyGeneration) newest = entry
    }
    if (!newest) {
      throw new RelayError('NEEDS_REAUTH', 'no record key to seal a command under')
    }
    return newest
  }

  // -------------------------------------------------------------------------
  // Commands
  // -------------------------------------------------------------------------

  /**
   * Seals and signs one command exactly as the loopback does — same nine AAD fields, same signature
   * payload, same `CommandBinding`. The only difference is the key: derived from the record key
   * rather than agreed in a handshake.
   *
   * `seq` is reserved from storage, not from a field. See [`takeCommandSeq`].
   */
  async sealCommand(inner: InnerCommand, binding: CommandBindingFrame): Promise<CommandFrame> {
    const identity = await this.deps.identity(this.deploymentId)
    // Control commands (README §2.3's reserved `"-"`) are sealed under a record key published for
    // that reserved id, not under some other conversation's. Borrowing one would tie whether
    // `capabilities.get` works to whether any conversation happens to be shared, and would put two
    // conversations' traffic under one key.
    const keys = await this.sealingKeys(inner.conversationId)

    const seq = takeCommandSeq(this.deploymentId, inner.conversationId, keys.keyGeneration)
    const expiresAtMs = this.deps.now() + COMMAND_TTL_MS
    const header: EnvelopeHeader = {
      protocolVersion: PROTOCOL_VERSION,
      deploymentId: this.deploymentId,
      keyGeneration: keys.keyGeneration,
      senderId: identity.browserKeyId,
      targetId: this.deviceId,
      conversationId: inner.conversationId,
      seq: BigInt(seq),
      expiresAtMs: BigInt(expiresAtMs),
      direction: 'browser-to-device',
    }

    const plaintext = new TextEncoder().encode(JSON.stringify(inner))
    const ciphertext = await seal(keys.commandKey, header, plaintext)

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
   * Enqueues one command and waits for the app's own answer.
   *
   * The two halves are deliberately separate facts. The `POST` returning 200 means the server stored
   * an envelope; the `command.*` event means the app opened it, checked it and acted. Only the second
   * is an outcome (design §8), and only the second is what this resolves on.
   *
   * A command that is never answered is a **timeout**, not a refusal: with remote access switched
   * off on the target computer the app is not polling at all, so the envelope sits in the queue until
   * it expires. `RelayError('DISCONNECTED')` is what the target store renders as 응답 없음.
   */
  async sendCommand(inner: InnerCommand, binding: CommandBindingFrame): Promise<InnerEvent> {
    const frame = await this.sealCommand(inner, binding)
    const identity = await this.deps.identity(this.deploymentId)
    const answer = this.awaitAnswer(binding.commandId, inner.conversationId)

    try {
      await this.request<EnqueueReceipt>(() =>
        this.deps.postJson(
          `/agent/relay/conversations/${encodeURIComponent(inner.conversationId)}/commands`,
          {
            deviceId: this.deviceId,
            commandId: binding.commandId,
            browserKeyId: identity.browserKeyId,
            // **The whole frame travels, not just the envelope** (README §2.2).
            //
            // The signature covers eight values, and three — `clientRequestId`, `targetDeviceId`,
            // `generation` — exist only in `binding`. They are in the plaintext too, but the
            // signature is verified *before* the AEAD (§5), so an app handed only the envelope
            // cannot rebuild the transcript and cannot verify at all. Posting `frame.envelope` here
            // was exactly that bug.
            //
            // Re-serialising the frame is harmless: the AAD is rebuilt from the nine named field
            // values rather than from this JSON text (§2.1), which is also why the server is free to
            // store whatever it received verbatim.
            //
            // NOTE: RLY-4-2's `readOuter` currently reads the six routing fields off the *top level*
            // of this object, so it answers 400 `RELAY_DEPLOYMENT_MISMATCH` for a frame. That is the
            // one component that disagrees with §2.2 — tracked with rly-4-2; the device, the
            // protocol doc and this client all use the frame.
            envelope: frame,
            expiresAtMs: frame.envelope.expiresAtMs,
          },
        ),
      )
    } catch (e) {
      this.settle(binding.commandId, (entry) => entry.reject(e))
      throw e
    }
    // The answer is on the event stream, and nothing else is guaranteed to be reading it — a control
    // command has no conversation for the transport to have started a poller on, and the first
    // command of a conversation arrives before its poller exists. So the client reads for itself.
    void this.pump(inner.conversationId)
    return answer
  }

  /**
   * What happened to one `commandId`, or `null` (RLY-5-1).
   *
   * The relay has had this route since RLY-4-2 — it is how [`pump`] learns an outcome — and RLY-5-1
   * only names it on the channel so that the ack-loss rule is written once for both roads. The
   * difference from `pump`'s use is the wait: this is asked *because* an answer went missing, so it
   * takes the row as it stands rather than long-polling for one.
   *
   * `null` when the device has not acked, which covers both "never arrived" and "still running": the
   * caller is deciding whether to resend, and a command with no recorded result is one it may.
   */
  async commandStatus(conversationId: string, commandId: string): Promise<InnerEvent | null> {
    const row = await this.readCommandRow(conversationId, commandId, 0)
    if (!row.resultEnvelope) return null
    return this.openCommandResult(conversationId, row.resultEnvelope)
  }

  /** README §8 keeps attachments on their own route for a body cap; the relay has one queue. */
  async sendAttachment(inner: InnerCommand, binding: CommandBindingFrame): Promise<InnerEvent> {
    return this.sendCommand(inner, binding)
  }

  async respondPermission(
    inner: InnerCommand & { permissionId: string },
    binding: CommandBindingFrame,
  ): Promise<InnerEvent> {
    return this.sendCommand(inner, binding)
  }

  /**
   * Waits for the outcome of every command outstanding on one conversation.
   *
   * `GET …/commands/:commandId?deviceId=&wait=` (RLY-4-2) is the authoritative path and the only one
   * that works for **every** command: the event stream carries outcomes only for a *shared*
   * conversation, so a control command (`conversationId: "-"`, §2.3) and a command on a conversation
   * nobody has shared have no stream to appear on. The route long-polls while the command is unacked,
   * so this is one round trip rather than a spin.
   *
   * The stream still settles a command early when the transport's poller happens to see the outcome
   * first — `settle` is idempotent, and the fast path costs nothing.
   */
  private async pump(conversationId: string): Promise<void> {
    if (this.pumping.has(conversationId)) return
    this.pumping.add(conversationId)
    try {
      for (let pass = 0; pass < MAX_PUMP_PASSES; pass++) {
        const outstanding = [...this.pending.entries()].filter(
          ([, entry]) => entry.conversationId === conversationId,
        )
        if (!outstanding.length) return

        let progressed = false
        for (const [commandId] of outstanding) {
          let row: WireCommandRow
          try {
            row = await this.readCommandRow(conversationId, commandId)
          } catch (e) {
            // A read failure is not this command's refusal — the command's own timeout decides.
            // Reporting it here would turn one bad poll into a failed prompt.
            void e
            continue
          }
          if (!row.resultEnvelope) continue
          progressed = true
          try {
            const event = await this.openCommandResult(conversationId, row.resultEnvelope)
            this.settle(commandId, (entry) => entry.resolve(event))
          } catch (e) {
            this.settle(commandId, (entry) => entry.reject(e))
          }
        }
        if (!progressed) await this.deps.sleep(PUMP_INTERVAL_MS)
      }
    } finally {
      this.pumping.delete(conversationId)
    }
  }

  /**
   * One command's row. `deviceId` is a **required** query parameter: the row is keyed
   * `(org, device, commandId)` and authorisation runs through the device rather than the
   * conversation, which is what makes the reserved `"-"` addressable at all.
   */
  private async readCommandRow(
    conversationId: string,
    commandId: string,
    waitSeconds: number = REMOTE_POLL_WAIT_SECONDS,
  ): Promise<WireCommandRow> {
    const path =
      `/agent/relay/conversations/${encodeURIComponent(conversationId)}` +
      `/commands/${encodeURIComponent(commandId)}` +
      `?deviceId=${encodeURIComponent(this.deviceId)}&wait=${waitSeconds}`
    return this.request<WireCommandRow>(() => this.deps.getJson(path))
  }

  /**
   * Opens the `resultEnvelope` the app acked with — a §2.1 nine-field envelope, not a record.
   *
   * Sealed under the `device-to-browser` half of the same pair this browser seals commands with, so
   * it is authenticated by possession of the record key rather than by a signature (README §2.2:
   * events and results carry no signature; the direction key is the sender authentication).
   */
  private async openCommandResult(conversationId: string, serialised: string): Promise<InnerEvent> {
    let outer: OuterEnvelope
    try {
      outer = JSON.parse(serialised) as OuterEnvelope
    } catch {
      throw new RelayError('PROTOCOL', 'a command result envelope is not JSON')
    }
    if (outer.protocolVersion !== PROTOCOL_VERSION) {
      throw new RelayError('PROTOCOL', `unsupported protocolVersion ${String(outer.protocolVersion)}`)
    }
    // D8, and the same rebuild-from-our-own-value rule as a record.
    if (outer.deploymentId !== this.deploymentId) {
      throw new RelayError('PROTOCOL', 'command result belongs to another deployment')
    }
    if (outer.direction !== 'device-to-browser') {
      throw new RelayError('PROTOCOL', 'command result is not device-to-browser')
    }
    if (outer.conversationId !== conversationId) {
      throw new RelayError('PROTOCOL', 'command result belongs to another conversation')
    }

    const keys = await this.generationKeys(conversationId, outer.keyGeneration)
    const header: EnvelopeHeader = {
      protocolVersion: outer.protocolVersion,
      deploymentId: this.deploymentId,
      keyGeneration: outer.keyGeneration,
      senderId: outer.senderId,
      targetId: outer.targetId,
      conversationId,
      seq: BigInt(outer.seq),
      expiresAtMs: BigInt(outer.expiresAtMs),
      direction: 'device-to-browser',
    }
    let plaintext: Uint8Array
    try {
      plaintext = await openAead(keys.responseKey, header, unb64(outer.ciphertext))
    } catch (e) {
      throw new RelayError('PROTOCOL', `command result did not open: ${(e as Error)?.message ?? e}`)
    }
    return assertRelayedEvent(plaintext, conversationId, Number(outer.seq), { checkSeq: false })
  }

  /** Registers the wait before the POST, so an answer that arrives first is not missed. */
  private awaitAnswer(commandId: string, conversationId: string): Promise<InnerEvent> {
    return new Promise<InnerEvent>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(commandId)
        // Not a lost receipt: the enqueue already returned 200, so the envelope is on the server
        // and a resend would only add a second copy of it. See `RelayNoAnswerError`.
        reject(
          new RelayNoAnswerError(
            'the target computer did not answer this command; it may be switched off or remote access may be disabled',
          ),
        )
      }, this.deps.commandTimeoutMs)
      this.pending.set(commandId, { conversationId, resolve, reject, timer })
    })
  }

  /** Settles once. Both the command route and the event stream may reach the same command. */
  private settle(commandId: string, run: (entry: PendingCommand) => void): void {
    const entry = this.pending.get(commandId)
    if (!entry) return
    this.pending.delete(commandId)
    clearTimeout(entry.timer)
    run(entry)
  }

  /**
   * Hands a `command.*` event from the stream to whoever sent that command.
   *
   * The fast path only: for a shared conversation the outcome is an event like any other, so it can
   * arrive here before the command route is asked again. The route remains the authoritative path.
   */
  private routeAnswer(event: InnerEvent): void {
    if (event.type !== 'command.rejected' && event.type !== 'command.completed') return
    // `command.accepted` is deliberately not settled on: it is an acknowledgement, and the app will
    // answer again. Resolving on it would report a running turn as finished.
    this.settle(event.commandId, (entry) => entry.resolve(event))
  }

  // -------------------------------------------------------------------------
  // Events
  // -------------------------------------------------------------------------

  /**
   * `GET …/events?after=&generation=&wait=` — the long poll `EventPoller` drives.
   *
   * Every row's `envelope` is a **string** the device serialised (README §6.1: the server stores it
   * verbatim and the device sends it already serialised). It is parsed here and the AAD is rebuilt
   * from the nine parsed fields, never from the received text — §2.1 is explicit that the AAD comes
   * from the byte layout and not from the JSON, because two languages give no guarantee about key
   * order or whitespace.
   *
   * `generation` is *not* passed to the server as a filter. The body's own `generation` is what the
   * poller reconciles its cursor against (README §4.3), and asking the server to filter would hide a
   * generation rollover from the loop that exists to notice it.
   */
  async getEvents(conversationId: string, afterSeq: number): Promise<EventPage> {
    const path =
      `/agent/relay/conversations/${encodeURIComponent(conversationId)}/events` +
      `?after=${afterSeq}&wait=${REMOTE_POLL_WAIT_SECONDS}`
    const body = await this.request<WireEventPage>(() => this.deps.getJson(path))

    const rows = Array.isArray(body?.events) ? body.events : []
    const events: InnerEvent[] = []
    for (const row of rows) {
      const event = await this.openRecord(conversationId, row)
      events.push(event)
      this.routeAnswer(event)
      if (event.type === 'conversation.snapshot') {
        this.snapshots.set(conversationId, { snapshot: event, cursor: event.seq })
      }
    }
    return {
      events,
      cursor: typeof body?.cursor === 'number' ? body.cursor : -1,
      generation: typeof body?.generation === 'number' ? body.generation : 0,
    }
  }

  /**
   * Opens one record-sealed event, in README §5's order — version, deployment, expiry, then AEAD.
   *
   * The `keyGeneration` the envelope names decides which key is used, and `openRecordEvent` refuses a
   * header whose generation is not the one the key was unwrapped for. That is what makes a stale key
   * a named failure rather than an opaque decrypt error: a browser revoked at generation 2 fetches no
   * key for generation 3 and is told so.
   */
  private async openRecord(conversationId: string, row: WireEventRow): Promise<InnerEvent> {
    let wire: WireRecord
    try {
      wire = JSON.parse(row.envelope) as WireRecord
    } catch {
      throw new RelayError('PROTOCOL', 'a relayed record is not JSON')
    }

    if (wire.protocolVersion !== PROTOCOL_VERSION) {
      throw new RelayError('PROTOCOL', `unsupported protocolVersion ${String(wire.protocolVersion)}`)
    }
    // D8: an envelope minted for another deployment must not open here even if the bytes would.
    // Checked *and* rebuilt from our own value below — the check is the readable error, the rebuild
    // is what actually makes a swapped deployment fail to decrypt.
    if (wire.deploymentId !== this.deploymentId) {
      throw new RelayError('PROTOCOL', 'record belongs to another deployment')
    }
    if (wire.conversationId !== conversationId) {
      throw new RelayError('PROTOCOL', 'record belongs to another conversation')
    }
    if (wire.kind !== 'event' && wire.kind !== 'snapshot') {
      throw new RelayError('PROTOCOL', `unknown record kind "${String(wire.kind)}"`)
    }
    if (row.kind != null && row.kind !== wire.kind) {
      throw new RelayError('PROTOCOL', 'the record kind beside the envelope is not the one inside it')
    }

    // `keyGeneration` is the **record key** generation. The `generation` sitting beside the envelope
    // in the events array is the **execution** generation (README §4.3) — a different number, and
    // reading one for the other silently picks the wrong key.
    const keys = await this.generationKeys(conversationId, wire.keyGeneration)
    const header: RecordHeader = {
      protocolVersion: wire.protocolVersion,
      // Ours, not the wire's — the field the relay is not allowed to choose (D8).
      deploymentId: this.deploymentId,
      conversationId,
      keyGeneration: wire.keyGeneration,
      seq: BigInt(wire.seq),
      // From the wire, not assumed: `kind` is part of the nonce (`event` = 3, `snapshot` = 4), so
      // hard-coding it opens one of the two and fails the other for no stated reason.
      kind: wire.kind,
    }

    let plaintext: Uint8Array
    try {
      plaintext = await openRecordEvent(keys.recordKey, keys.keyGeneration, header, wire.ciphertext)
    } catch (e) {
      if (e instanceof RecordError) throw new RelayError('PROTOCOL', e.message)
      throw new RelayError('PROTOCOL', `record opening failed: ${(e as Error)?.message ?? e}`)
    }

    // The header's `conversationId` and `seq` are the server's routing copy. They are bound into the
    // AAD, so a mismatch here cannot be a forgery that decrypted — but the app is free to put a
    // different `seq` inside, and acting on the outside copy would be trusting the wrong one.
    return assertRelayedEvent(plaintext, conversationId, wire.seq)
  }

  // -------------------------------------------------------------------------
  // The three reads with no relayed route
  // -------------------------------------------------------------------------

  /**
   * `capabilities.get` over the relay, cached (README §7's feature list).
   *
   * There is no feature table on the device record and deliberately so — RLY-4-3's answer, and the
   * right one: a copy of the app's table on a server row goes stale the moment the app updates, which
   * is the defect RLY-3-10 found in `deviceDouble.ts` (D-2). One round trip, one truth.
   */
  async capabilities(): Promise<CapabilitiesBody> {
    if (this.capabilityAnswer) return this.capabilityAnswer
    const inner = {
      type: 'capabilities.get' as const,
      commandId: this.newId('cmd_'),
      clientRequestId: this.newId('req_'),
      conversationId: CONTROL_CONVERSATION_ID,
      generation: 0,
      issuedAtMs: this.deps.now(),
      expectedRevision: null,
    }
    const event = await this.sendCommand(inner, {
      commandId: inner.commandId,
      clientRequestId: inner.clientRequestId,
      targetDeviceId: this.deviceId,
      generation: 0,
    })
    if (event.type !== 'command.completed') {
      throw new RelayError('REFUSED', 'the app did not answer capabilities.get')
    }
    const result = (event.result ?? {}) as Record<string, unknown>
    const features = result['features']
    if (!features || typeof features !== 'object' || Array.isArray(features)) {
      throw new RelayError('PROTOCOL', 'capabilities answered no feature table')
    }
    const versions = result['protocolVersions']
    this.capabilityAnswer = {
      protocolVersions: Array.isArray(versions) ? (versions as number[]) : [PROTOCOL_VERSION],
      appVersion: typeof result['appVersion'] === 'string' ? result['appVersion'] : undefined,
      features: features as Record<string, string>,
      deploymentId: this.deploymentId,
      deviceId: this.deviceId,
    }
    return this.capabilityAnswer
  }

  /**
   * The conversations this browser can see over the relay: **the shared ones**, and only those.
   *
   * There is no relayed equivalent of `GET /v1/conversations`, and there should not be — design §7 is
   * that sharing is explicit per conversation and nothing is uploaded before it. So the list is the
   * conversations whose snapshots have actually arrived on the stream, which is exactly the set the
   * user shared. An unshared conversation is invisible here **because the server has nothing about
   * it**, not because it was filtered out.
   */
  async listConversations(): Promise<ConversationSummary[]> {
    const rows: ConversationSummary[] = []
    for (const [conversationId, read] of this.snapshots) {
      const snapshot = read.snapshot
      rows.push({
        conversationId,
        kind: snapshot.kind,
        projectId: snapshot.projectId,
        issueCode: snapshot.issueCode,
        revision: snapshot.revision,
        generation: snapshot.generation,
        updatedAt: snapshot.emittedAtMs,
        orgId: snapshot.orgId,
        workspaceId: snapshot.workspaceId,
        runnerId: snapshot.runnerId,
        model: snapshot.model,
        mode: snapshot.mode,
        title: snapshot.title,
        state: snapshot.state,
      })
    }
    return rows
  }

  /**
   * The newest `conversation.snapshot` the stream has carried, with the cursor it sat at.
   *
   * The loopback reads snapshot and cursor together from one route so that nothing is lost between
   * reading and subscribing (README §4.3). Here the snapshot *is* a stream event, so the two come from
   * the same place by construction. A conversation with no snapshot yet has not been shared, or its
   * backlog has not arrived — either way there is nothing to show and saying so is the honest answer.
   */
  async readConversation(conversationId: string): Promise<ConversationRead> {
    const known = this.snapshots.get(conversationId)
    if (known) return known
    // One read of the log from the start; the app uploads the snapshot first when sharing is turned
    // on, so this is where a freshly shared conversation is picked up.
    await this.getEvents(conversationId, -1)
    const found = this.snapshots.get(conversationId)
    if (!found) {
      throw new RelayError(
        'REFUSED',
        'this conversation has not been shared to the server, so there is nothing to read remotely',
      )
    }
    return found
  }

  // -------------------------------------------------------------------------
  // Sharing
  // -------------------------------------------------------------------------

  /**
   * `DELETE /api/agent/relay/conversations/:id` — the server's copy, gone (design §7).
   *
   * Only ever called **after** the app has confirmed it stopped uploading, or the next outbox drain
   * re-uploads what this just deleted. That ordering is why the `conversation.share { enabled: false }`
   * command carries `backupRetentionDays` in its own result and this method is the fallback rather
   * than the normal path.
   */
  async deleteConversation(conversationId: string): Promise<ConversationDeletion> {
    const body = await this.request<ConversationDeletion>(() =>
      this.deps.delJson(`/agent/relay/conversations/${encodeURIComponent(conversationId)}`),
    )
    this.snapshots.delete(conversationId)
    for (const key of [...this.keys.keys()]) {
      if (key.startsWith(`${conversationId}|`)) this.keys.delete(key)
    }
    forgetCommandSeqs(this.deploymentId, conversationId)
    return body
  }

  /** `GET /api/agent/relay/usage` — quota and retention, for the sharing panel. */
  async usage(): Promise<unknown> {
    return this.request(() => this.deps.getJson('/agent/relay/usage'))
  }

  // -------------------------------------------------------------------------
  // Attachments (RLY-4-6)
  // -------------------------------------------------------------------------

  /**
   * The key a sealed attachment travels under, and the context that binds it.
   *
   * The **newest** generation this browser holds, for the same reason `sealCommand` uses it: sealing
   * is outbound, the app writes under its current generation, and a chunk sealed under a superseded
   * one will not open over there. That is also what makes a revoked browser unable to upload — its
   * generation was retired when it was revoked (설계서 §7.2).
   */
  async attachmentContext(conversationId: string): Promise<{
    recordKey: RecordKey
    context: AttachmentContext
  }> {
    const keys = await this.sealingKeys(conversationId)
    return {
      recordKey: keys.recordKey,
      context: {
        protocolVersion: PROTOCOL_VERSION,
        // Ours, never the wire's — the field the relay is not allowed to choose (D8).
        deploymentId: this.deploymentId,
        conversationId,
        keyGeneration: keys.keyGeneration,
      },
    }
  }

  /**
   * `POST /api/agent/relay/conversations/:id/attachments/presign`.
   *
   * The one tracker call an attachment makes. Its body is `{attachmentId, direction, sizeBytes,
   * sha256OfCiphertext}` and **nothing else** — no name, no media type, both of which are inside the
   * sealed manifest the object carries as chunk 0 (설계서 §7.1). `remoteAttachments.test.ts` asserts
   * that against the bodies this method produces.
   */
  async presignAttachment(
    conversationId: string,
    request: AttachmentPresignRequest,
  ): Promise<AttachmentPresign> {
    const body: Record<string, unknown> = {
      attachmentId: request.attachmentId,
      direction: request.direction,
    }
    if (request.direction === 'put') {
      body.sizeBytes = request.sizeBytes
      body.sha256OfCiphertext = request.sha256OfCiphertext
    }
    return this.request(() =>
      this.deps.postJson<AttachmentPresign>(
        `/agent/relay/conversations/${encodeURIComponent(conversationId)}/attachments/presign`,
        body,
      ),
    )
  }

  /** Drops the waits and the keys. Nothing here outlives the client. */
  async dispose(): Promise<void> {
    for (const commandId of [...this.pending.keys()]) {
      this.settle(commandId, (entry) =>
        // The client is going away, not the receipt: whatever was queued stays queued.
        entry.reject(new RelayNoAnswerError('the remote target was closed')),
      )
    }
    this.keys.clear()
    this.snapshots.clear()
  }

  // -------------------------------------------------------------------------
  // HTTP
  // -------------------------------------------------------------------------

  /**
   * Turns the tracker client's errors into the four codes design §2's status table distinguishes.
   *
   * `api/client.ts` throws a plain `Error` carrying `statusCode`/`errorCode`, and the mapping matters:
   * a 404 on a relay route means this browser does not own the conversation or the device is gone
   * (design §7.4 — a membership is not an access right), which is `다시 인증 필요` and not something a
   * retry fixes.
   */
  private async request<T>(run: () => Promise<T>): Promise<T> {
    try {
      return await run()
    } catch (e) {
      if (e instanceof RelayError) throw e
      const status = (e as { statusCode?: number })?.statusCode
      const code = (e as { errorCode?: string })?.errorCode
      const message = (e as Error)?.message ?? String(e)
      if (status === 401 || status === 403 || status === 404) {
        this.reauthRequired = status !== 404
        throw new RelayError('NEEDS_REAUTH', message, status)
      }
      if (code === 'RELAY_DEPLOYMENT_MISMATCH') {
        throw new RelayError('BLOCKED_ORIGIN', message, status)
      }
      if (status === undefined || status >= 500 || status === 429) {
        throw new RelayError('DISCONNECTED', message, status)
      }
      throw new RelayError('REFUSED', message, status)
    }
  }
}

/** README §5 step 7: an inner message this build cannot name is not handled as if it were. */
function assertRelayedEvent(
  plaintext: Uint8Array,
  conversationId: string,
  wireSeq: number,
  options: { checkSeq?: boolean } = {},
): InnerEvent {
  let parsed: unknown
  try {
    parsed = JSON.parse(new TextDecoder().decode(plaintext)) as unknown
  } catch {
    throw new RelayError('PROTOCOL', 'inner message is not JSON')
  }
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    throw new RelayError('PROTOCOL', 'inner message is not an object')
  }
  const record = parsed as Record<string, unknown>
  const type = record['type']
  if (typeof type !== 'string' || !isEventType(type)) {
    throw new RelayError('PROTOCOL', `unknown inner event type "${String(type)}"`)
  }
  if (record['conversationId'] !== conversationId) {
    throw new RelayError('PROTOCOL', 'inner.conversationId does not match the record header')
  }
  if (options.checkSeq !== false && typeof record['seq'] === 'number' && record['seq'] !== wireSeq) {
    throw new RelayError('PROTOCOL', 'inner.seq does not match the record header')
  }
  return record as unknown as InnerEvent
}
