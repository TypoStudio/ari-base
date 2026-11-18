// The loopback event socket: `GET /v1/ws` (desktop/protocol/README.md §8).
//
// One WebSocket per client carries every conversation's event feed, so following a conversation no
// longer costs an HTTP connection. The browser opens at most six of those to the app, and before
// this each followed conversation either held one (RLY-5-125 rationed them) or asked again with
// `wait=0` on a backoff — a tab with a handful of quiet conversations sent a steady stream of
// requests for nothing.
//
// The contract is the long poll's, moved onto one connection: `{type:"pull", conversationId, after}`
// is answered by exactly one `{type:"events", conversationId, envelope}` whose envelope is the same
// sealed `{ events, cursor, generation }` the HTTP route answers — at once when there is anything
// after the cursor, otherwise after the app's hold with `events: []`. So `EventPoller` keeps its
// cursor, gap and generation rules unchanged; only where the page comes from moved.
//
// **The socket is an optimisation, never a requirement.** `pull` answers `null` whenever the socket
// cannot answer — not connected yet and the last attempt failed recently, closed mid-pull, the app
// refusing the upgrade, a browser that blocks it — and the caller then asks over HTTP exactly as it
// did before this existed. Reconnecting is lazy: the next pull after a close tries again, with a
// growing cool-down so an app that is gone is not dialled in a tight loop.
//
// The session id rides in `Sec-WebSocket-Protocol` as `relay-session.<id>`, because a browser cannot
// put a header on a WebSocket and the URL would put it in logs. A pull made under a different
// session than the socket was opened with closes the socket and opens a new one: the app sealed
// that socket's pages under the old session's keys.

/** The socket's path on the loopback. */
export const SOCKET_PATH = '/v1/ws'
/** The subprotocol the app answers with. */
export const SOCKET_PROTOCOL = 'relay.v1'
/** Prefix of the subprotocol that carries the session id. */
export const SESSION_PROTOCOL_PREFIX = 'relay-session.'

/**
 * How long a pull may go unanswered before the socket is presumed dead. The app answers every pull
 * within its 25 s hold, so silence past this is a connection that died without a close — a laptop
 * that slept, say — and waiting on it would stall the feed with no error to show for it.
 */
export const PULL_DEADLINE_MS = 40_000
/** An empty page answered sooner than this was not held, so asking again at once could spin. */
export const MIN_HELD_MS = 1_000
/** Cool-down after a failed connect, doubling up to the ceiling. */
export const RETRY_BASE_MS = 1_000
export const RETRY_MAX_MS = 60_000

/** The members of `WebSocket` this uses, so a test can stand one in. */
export interface SocketLike {
  readonly readyState: number
  readonly protocol: string
  send(data: string): void
  close(code?: number, reason?: string): void
  onopen: ((event: unknown) => void) | null
  onmessage: ((event: { data: unknown }) => void) | null
  onclose: ((event: { code: number; reason?: string }) => void) | null
  onerror: ((event: unknown) => void) | null
}

export type SocketFactory = (url: string, protocols: string[]) => SocketLike

/** An `error` frame: the app answered this pull, and the answer was "no". */
export class SocketRefusal extends Error {
  constructor(
    readonly status: number,
    readonly reason: string,
  ) {
    super(`the app refused the pull: ${status} ${reason}`)
    this.name = 'SocketRefusal'
  }
}

/**
 * One answered pull: the sealed page, and whether the app held the pull before answering.
 * `envelope: null` is a pull cut short by [`RelaySocket.close`] — nothing to read and nothing to
 * retry, because whoever closed the socket has stopped listening.
 */
export interface SocketPage {
  envelope: unknown
  /** True for an empty page that came after a real hold; see `EventPage.held`. */
  held: boolean
}

export interface RelaySocketDeps {
  /** `ws://127.0.0.1:<port>/v1/ws`. */
  url: string
  create: SocketFactory
  /** The current session id, opening a session if there is none. */
  sessionId: () => Promise<string>
  now?: () => number
}

interface Pending {
  resolve: (page: SocketPage | null) => void
  reject: (error: SocketRefusal) => void
  sentAt: number
  timer: ReturnType<typeof setTimeout>
}

const OPEN = 1

export class RelaySocket {
  private socket: SocketLike | null = null
  /** The session the open socket was authenticated with. */
  private socketSession: string | null = null
  private connecting: Promise<SocketLike | null> | null = null
  private readonly pending = new Map<string, Pending>()
  private failures = 0
  private retryAt = 0
  private readonly now: () => number

  constructor(private readonly deps: RelaySocketDeps) {
    this.now = deps.now ?? (() => Date.now())
  }

  /** True while a socket is open. For tests and diagnostics; `pull` does not need it. */
  get open(): boolean {
    return this.socket?.readyState === OPEN
  }

  /**
   * One page of `conversationId` after `after`, or `null` when the socket cannot answer and the
   * caller should ask over HTTP. Throws [`SocketRefusal`] when the app answered with an error.
   */
  async pull(conversationId: string, after: number): Promise<SocketPage | null> {
    const socket = await this.connection()
    if (!socket) return null

    // One pull per conversation, as the app keeps it. A new one replaces the old on the app's side,
    // so the old one would never be answered; it is settled here as "ask over HTTP".
    this.settle(conversationId, null)

    return new Promise<SocketPage | null>((resolve, reject) => {
      const timer = setTimeout(() => this.drop(socket), PULL_DEADLINE_MS)
      this.pending.set(conversationId, { resolve, reject, sentAt: this.now(), timer })
      try {
        socket.send(JSON.stringify({ type: 'pull', conversationId, after }))
      } catch {
        this.drop(socket)
      }
    })
  }

  /** Closes the socket. Pulls in flight answer an empty [`SocketPage`]; the next pull reopens. */
  close(): void {
    for (const id of [...this.pending.keys()]) this.settle(id, { envelope: null, held: false })
    if (this.socket) this.drop(this.socket)
  }

  /** The open socket for the current session, opening one if the cool-down allows. */
  private async connection(): Promise<SocketLike | null> {
    let session: string
    try {
      session = await this.deps.sessionId()
    } catch {
      return null
    }
    if (this.socket && (this.socketSession !== session || this.socket.readyState !== OPEN)) {
      this.drop(this.socket)
    }
    if (this.socket) return this.socket
    if (this.connecting) return this.connecting
    if (this.now() < this.retryAt) return null
    this.connecting = this.connect(session).finally(() => {
      this.connecting = null
    })
    return this.connecting
  }

  private connect(session: string): Promise<SocketLike | null> {
    return new Promise((resolve) => {
      let socket: SocketLike
      try {
        socket = this.deps.create(this.deps.url, [SOCKET_PROTOCOL, SESSION_PROTOCOL_PREFIX + session])
      } catch {
        this.failed()
        resolve(null)
        return
      }
      let opened = false
      socket.onopen = () => {
        // An app that did not pick our protocol is not this contract.
        if (socket.protocol !== SOCKET_PROTOCOL) {
          socket.onclose = null
          socket.close()
          this.failed()
          resolve(null)
          return
        }
        opened = true
        this.failures = 0
        this.socket = socket
        this.socketSession = session
        resolve(socket)
      }
      socket.onmessage = (event) => this.receive(event.data)
      socket.onerror = () => {}
      socket.onclose = () => {
        if (!opened) {
          // Refused at the upgrade (a stale session, a paused connection) or not reachable. The
          // HTTP path sorts the session out; this waits before trying again.
          this.failed()
          resolve(null)
          return
        }
        this.drop(socket)
      }
    })
  }

  private failed(): void {
    this.failures += 1
    this.retryAt = this.now() + Math.min(RETRY_BASE_MS * 2 ** (this.failures - 1), RETRY_MAX_MS)
  }

  /** Forgets `socket` and hands every pull in flight back to HTTP. */
  private drop(socket: SocketLike): void {
    if (this.socket === socket) {
      this.socket = null
      this.socketSession = null
    }
    socket.onclose = null
    socket.onmessage = null
    try {
      socket.close()
    } catch {
      // Already closed.
    }
    for (const id of [...this.pending.keys()]) this.settle(id, null)
  }

  private settle(conversationId: string, page: SocketPage | null, error?: SocketRefusal): void {
    const pending = this.pending.get(conversationId)
    if (!pending) return
    this.pending.delete(conversationId)
    clearTimeout(pending.timer)
    if (error) pending.reject(error)
    else pending.resolve(page)
  }

  private receive(data: unknown): void {
    let message: Record<string, unknown>
    try {
      message = JSON.parse(String(data)) as Record<string, unknown>
    } catch {
      return
    }
    const conversationId = typeof message['conversationId'] === 'string' ? message['conversationId'] : ''
    const pending = this.pending.get(conversationId)
    if (!pending) return

    if (message['type'] === 'events') {
      this.settle(conversationId, {
        envelope: message['envelope'],
        held: this.now() - pending.sentAt >= MIN_HELD_MS,
      })
      return
    }
    if (message['type'] === 'error') {
      const status = typeof message['status'] === 'number' ? message['status'] : 0
      // 429: the app has too many pulls open on this socket. Not a refusal of the conversation;
      // HTTP can still answer it.
      if (status === 429) {
        this.settle(conversationId, null)
        return
      }
      const reason = typeof message['reason'] === 'string' ? message['reason'] : ''
      this.settle(conversationId, null, new SocketRefusal(status, reason))
    }
  }
}
