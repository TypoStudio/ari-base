// The conversations this page can see, their timelines, and what they are waiting on
// (design §6.1 `sessionStore`, ported from the source app's `agentSessionStore`).
//
// Kept as they were: the list and its live updates; timelines rebuilt from the transcript once per
// session and paged backwards (IST-26); the optimistic user bubble taken back when the prompt does
// not land, with the reason left in its place (RLY-5-65, RLY-5-121); `awaitingReply` between a
// send and the first sign of the turn (RLY-5-127); permission prompts that close on the app's
// decision, not on delivery (RLY-4-7); subscriptions moved to a transport rebuilt underneath
// (IST-58); one window per conversation, with a front-order counter where the original asked the
// issue view store to raise it.
//
// Dropped with their features: the site widget (IST-87), the issue-history reports (IST-50), the
// per-server filter (every event comes from this page's own transport now), the issue lookups
// (`sessionsFor`, `activeFor`, `latestFor`) and the "seen" marks of the IST-115 board.
//
// Added: a conversation the app no longer has — its history read answers 404, or a command is
// refused with `scope` / `no_conversation` — is marked `lost`, ended, and never revived by a prompt,
// so the screen says so instead of offering a composer that cannot work. The source app's
// answer (start a new conversation and resend, RLY-5-100) belonged to the quick chat, which is gone.

import { RelayError } from '../relay/client'
import { RelayCommandRejectedError } from '../relay/transportShared'
import type {
  AgentSession,
  AgentTransport,
  CliSession,
  PermissionRequest,
  Runner,
  SessionProtocol,
  SessionRunner,
  StartSessionArgs,
} from '../transport/AgentTransport'
import { AgentTransportUnavailableError } from '../transport/index'
import { AgentFeatureUnsupportedError } from '../relay/transportShared'
import type { AgentTarget } from './targetStore'
import { Store, withEntry, withMember } from './store'
import { findTool, fold, HEAD_ITEMS, itemsOf, MAX_ITEMS, normalizeEvent, trimMiddle, type SentAttachment, type SessionItem } from './timeline'

export { normalizeEvent, itemsOf, type SessionItem, type SentAttachment } from './timeline'

/** Protocols where the agent asks for approval mid-turn instead of being told up front. */
export function asksDuringRun(protocol: SessionProtocol | null | undefined): boolean {
  return protocol === 'acp' || protocol === 'app-server'
}

/** A dead session whose CLI-side history can be reattached with --resume. */
export function isResumable(s: AgentSession): boolean {
  return (s.status === 'exited' || s.status === 'failed') && !!s.nativeSessionId
}

/** Refusal codes that mean "the app does not have this conversation". */
const LOST_CODES = new Set(['scope', 'no_conversation'])

export type OlderState = 'more' | 'loading' | 'done'

/** A tool call that finished during a conversation (F5: agent → app). */
export interface ToolFinished {
  sessionId: string
  name: string
  /** `host`: the app's tool host answered, and `name` is the host's own (P4). Absent for a runner's own tool. */
  source?: 'host'
  ok: boolean
  /** The result text, as far as the tool event carries it. */
  result?: string
}

export interface SessionState {
  sessions: ReadonlyMap<string, AgentSession>
  /** Newest first — what every list shows. */
  list: readonly AgentSession[]
  timelines: ReadonlyMap<string, readonly SessionItem[]>
  /** Epoch ms the current turn started, for the elapsed-time readout. */
  turnStartedAt: ReadonlyMap<string, number>
  /** A prompt sent from this window whose turn has not visibly started yet (RLY-5-127). */
  awaitingReply: ReadonlySet<string>
  /** Whether a restored timeline has older turns to page in (IST-26). Absent = nothing older. */
  olderState: ReadonlyMap<string, OlderState>
  permissions: ReadonlyMap<string, readonly PermissionRequest[]>
  /** `<sessionId>::<requestId>` → what happened to an answer this window sent (RLY-4-7). */
  permissionSendStates: ReadonlyMap<string, 'sent' | 'pending'>
  /** Conversations the app no longer has. */
  lost: ReadonlySet<string>
  initialized: boolean
  /** Conversation windows, oldest first — one per session (IST-57). `win` is the window's own key. */
  openWindows: readonly { win: number; id: string }[]
  /** The window last asked to come forward, and a counter so asking twice still counts. */
  front: { readonly id: string | null; readonly seq: number }
  /** Runners that support a resident session, with the protocol each speaks. */
  sessionRunners: readonly SessionRunner[]
  /** Every registered runner — names and models for pickers and list rows. */
  runners: readonly Runner[]
}

export class SessionStore extends Store<SessionState> {
  /** Sessions whose transcript has already been replayed into the timeline. */
  private readonly restored = new Set<string>()
  /** Rows `loadOlder` put in front of each timeline: the cap leaves them alone (see `push`). */
  private readonly olderRows = new Map<string, number>()
  private keySeq = 0
  private windowSeq = 0
  private attachedTo: AgentTransport | null = null
  private stops: Array<() => void> = []
  private initPromise: Promise<void> | null = null
  private readonly stopTarget: () => void
  private readonly toolListeners = new Set<(event: ToolFinished) => void>()
  private disposed = false
  private readonly nextKey = () => `r${++this.keySeq}`

  constructor(private readonly target: AgentTarget) {
    super({
      sessions: new Map(),
      list: [],
      timelines: new Map(),
      turnStartedAt: new Map(),
      awaitingReply: new Set(),
      olderState: new Map(),
      permissions: new Map(),
      permissionSendStates: new Map(),
      lost: new Set(),
      initialized: false,
      openWindows: [],
      front: { id: null, seq: 0 },
      sessionRunners: [],
      runners: [],
    })
    // Boot runs `init` before the app has answered for its feature table, and a reattach builds a
    // fresh transport with nobody listening — so whenever sessions are possible, make sure the live
    // handlers sit on the current transport (IST-58). A no-op while nothing changed.
    let could = target.supports('session') !== 'unsupported'
    this.stopTarget = target.subscribe(() => {
      const can = target.supports('session') !== 'unsupported'
      const opened = can && !could
      could = can
      if (opened || (can && this.getSnapshot().initialized && target.transport() !== this.attachedTo)) {
        void this.ensureLive().catch(() => {})
      }
    })
  }

  // ── reading ───────────────────────────────────────────────────────────────────────────────

  timelineOf(sessionId: string): readonly SessionItem[] {
    return this.getSnapshot().timelines.get(sessionId) ?? []
  }

  /** Epoch ms the in-flight turn started, or null when the session is not running. */
  turnStartOf(sessionId: string): number | null {
    const state = this.getSnapshot()
    if (state.sessions.get(sessionId)?.status !== 'running') return null
    return state.turnStartedAt.get(sessionId) ?? null
  }

  /** `true` while older turns can still be asked for; `'loading'` while a page is in flight. */
  olderOf(sessionId: string): boolean | 'loading' {
    const state = this.getSnapshot().olderState.get(sessionId)
    return state === 'loading' ? 'loading' : state === 'more'
  }

  permissionsOf(sessionId: string): readonly PermissionRequest[] {
    return this.getSnapshot().permissions.get(sessionId) ?? []
  }

  /** `''` when this window has not answered the prompt (or the answer has been decided). */
  permissionSendState(sessionId: string, requestId: unknown): 'sent' | 'pending' | '' {
    return this.getSnapshot().permissionSendStates.get(permissionStateKey(sessionId, requestId)) ?? ''
  }

  isOpen(sessionId: string): boolean {
    return this.getSnapshot().openWindows.some((w) => w.id === sessionId)
  }

  /** Protocol a runner speaks, or null when it has no resident-session mode. */
  protocolOf(runnerId: string): SessionProtocol | null {
    return this.getSnapshot().sessionRunners.find((r) => r.runnerId === runnerId)?.protocol ?? null
  }

  supportsStreaming(runnerId: string): boolean {
    return this.getSnapshot().sessionRunners.some((r) => r.runnerId === runnerId)
  }

  // ── lifecycle ─────────────────────────────────────────────────────────────────────────────

  init(): Promise<void> {
    if (this.initPromise) return this.initPromise
    if (this.getSnapshot().initialized || !this.can()) return Promise.resolve()
    this.set({ initialized: true })
    this.initPromise = this.load()
    return this.initPromise
  }

  /**
   * Picks up conversations started somewhere this window was not told about. Known sessions are
   * left alone: their live state is newer than a list row.
   */
  async refreshList(): Promise<void> {
    if (!this.getSnapshot().initialized || !this.can()) return
    try {
      for (const s of await this.need().listSessions()) {
        if (!this.getSnapshot().sessions.has(s.id)) this.upsert(s)
      }
    } catch {
      // The list is asked again on the next refresh; a failed one is not an empty one.
    }
  }

  async refreshRunners(): Promise<void> {
    if (this.target.supports('runners') === 'unsupported') return
    const transport = this.need()
    const [sessionRunners, runners] = await Promise.all([
      transport.listSessionRunners().catch(() => this.getSnapshot().sessionRunners),
      transport.listRunners().catch(() => this.getSnapshot().runners),
    ])
    this.set({ sessionRunners, runners })
  }

  /**
   * Called when a tool call finishes in any conversation, live — never for rows a transcript replay
   * rebuilds (design §5.3 F5: the screen reloads what the agent changed). Returns the unsubscribe.
   */
  onToolFinished(listener: (event: ToolFinished) => void): () => void {
    this.toolListeners.add(listener)
    return () => void this.toolListeners.delete(listener)
  }

  /** Lets go of the transport's handlers and the target. */
  dispose(): void {
    this.disposed = true
    this.detach()
    this.stopTarget()
    this.initPromise = null
  }

  // ── conversation commands ─────────────────────────────────────────────────────────────────

  async start(args: StartSessionArgs): Promise<AgentSession> {
    const transport = this.need()
    await this.ensureLive()
    const s = await transport.startSession(args)
    // An id that was lost (removed elsewhere) and is started again is a conversation again — a new
    // one: what was shown of the removed one (its rows, the failed send that found it gone) goes.
    const state = this.getSnapshot()
    if (state.lost.has(s.id)) {
      this.restored.delete(s.id)
      this.olderRows.delete(s.id)
      this.set({
        lost: withMember(state.lost, s.id, false),
        timelines: withEntry(state.timelines, s.id, undefined),
        olderState: withEntry(state.olderState, s.id, undefined),
        permissions: withEntry(state.permissions, s.id, undefined),
      })
    }
    this.upsert(s)
    return s
  }

  /**
   * Sends a prompt. The bubble is drawn before the round trip so the conversation reacts to the
   * key press, and taken back if the prompt never lands (RLY-5-65) — with the reason left in its
   * place (RLY-5-121), since the caller may be somewhere the user cannot see.
   *
   * `attachmentIds` are the handles the composer collected; `shown` is what the bubble draws (IST-7).
   */
  async send(sessionId: string, prompt: string, attachmentIds?: string[], shown?: SentAttachment[]): Promise<void> {
    // Thrown rather than returned: silence here is a session waiting on a brief that never went.
    const transport = this.need()
    await this.ensureLive()
    this.push(sessionId, [{ kind: 'user', text: prompt, ...(shown?.length ? { attachments: shown } : {}) }])
    const bubble = this.timelineOf(sessionId).at(-1)?.key
    this.setAwaiting(sessionId, true)
    try {
      await transport.sendPrompt(sessionId, prompt, attachmentIds)
    } catch (e) {
      this.setAwaiting(sessionId, false)
      const kept = this.timelineOf(sessionId)
      // Only the row this call added, and only when nothing else arrived since — found by its key,
      // so a timeline trimmed at its cap is rolled back too.
      if (bubble && kept.at(-1)?.key === bubble) this.setTimeline(sessionId, kept.slice(0, -1))
      const code = rejectionCodeOf(e)
      this.push(sessionId, [{ kind: 'error', reason: 'sendFailed', text: errorText(e), ...(code ? { code } : {}) }])
      this.markLost(sessionId, e)
      throw e
    }
  }

  /** Aborts the running turn. The process stays alive and accepts the next prompt. */
  async interrupt(sessionId: string): Promise<void> {
    await this.command(sessionId, (t) => t.interruptSession(sessionId))
  }

  async stop(sessionId: string): Promise<void> {
    await this.command(sessionId, (t) => t.stopSession(sessionId))
  }

  async remove(sessionId: string): Promise<void> {
    await this.command(sessionId, (t) => t.removeSession(sessionId))
    const state = this.getSnapshot()
    this.restored.delete(sessionId)
    this.olderRows.delete(sessionId)
    this.set({
      sessions: withEntry(state.sessions, sessionId, undefined),
      list: state.list.filter((s) => s.id !== sessionId),
      timelines: withEntry(state.timelines, sessionId, undefined),
      olderState: withEntry(state.olderState, sessionId, undefined),
      turnStartedAt: withEntry(state.turnStartedAt, sessionId, undefined),
      permissions: withEntry(state.permissions, sessionId, undefined),
      awaitingReply: withMember(state.awaitingReply, sessionId, false),
    })
    this.close(sessionId)
  }

  /** Restarts an ended session, optionally under another permission mode; the timeline continues. */
  async resume(sessionId: string, permissionMode?: string): Promise<AgentSession> {
    const s = await this.need().resumeSession(sessionId, permissionMode)
    this.upsert(s)
    return s
  }

  async setModel(sessionId: string, model: string): Promise<void> {
    await this.command(sessionId, (t) => t.setSessionModel(sessionId, model))
    // A conversation with no live session (an HTTP agent, a one-shot CLI) reports no change of its
    // own: the app stored the model for its next turn, so the session says so here.
    const s = this.getSnapshot().sessions.get(sessionId)
    if (s && s.model !== model) this.upsert({ ...s, model })
  }

  /** Thinking effort for the next turns (IST-111). `''` is the runner's default. */
  async setEffort(sessionId: string, effort: string): Promise<void> {
    await this.command(sessionId, (t) => t.setSessionEffort(sessionId, effort))
  }

  /** Switches the permission mode in place (ACP); the launch-flag protocols resume instead. */
  async setMode(sessionId: string, modeId: string): Promise<void> {
    await this.command(sessionId, (t) => t.setSessionMode(sessionId, modeId))
  }

  async authenticate(sessionId: string, methodId: string): Promise<void> {
    await this.command(sessionId, (t) => t.authenticateSession(sessionId, methodId))
  }

  /** Conversations the CLI already has for a workspace. Throws rather than answering `[]` (RLY-3-11). */
  listCliSessions(workspaceId: string, limit = 30): Promise<CliSession[]> {
    return this.need().listCliSessions(workspaceId, limit)
  }

  // ── timelines ─────────────────────────────────────────────────────────────────────────────

  /**
   * Rebuilds the timeline from the app's transcript — the in-memory one is gone after a reload even
   * though the session survived. At most once per session: a second replay would duplicate entries.
   */
  async restoreTimeline(sessionId: string): Promise<void> {
    if (!this.can() || this.restored.has(sessionId)) return
    const transport = this.need()
    this.restored.add(sessionId)
    // Rows that were on screen before the read: the transcript replaces them. Anything added while
    // it was in flight (a bubble sent meanwhile, live output) is kept, after it — as `loadOlder` does.
    const before = new Set(this.timelineOf(sessionId).map((i) => i.key))
    let text: string
    try {
      text = await transport.readSessionTranscript(sessionId, 4_000_000)
    } catch (e) {
      // A failed read can be tried again (the app restarting, a reattach in progress) — unless the
      // app said it does not have the conversation at all.
      if (!this.markLost(sessionId, e)) this.restored.delete(sessionId)
      throw e
    }
    // Removed while the read was out: its timeline is not brought back.
    if (!this.restored.has(sessionId)) return
    if (transport.readOlderTranscript) this.setOlderState(sessionId, 'more')
    if (!text) return
    const live = this.timelineOf(sessionId).filter((i) => !before.has(i.key))
    this.setTimeline(sessionId, fold([], [...itemsOf(text), ...live], this.nextKey))
  }

  /**
   * Puts the page of turns before the oldest one in front of the timeline (IST-26). Live entries that
   * arrived meanwhile are kept, after it; the whole timeline is re-folded so a turn cut by the page
   * boundary joins as it does live. Resolves `true` when a page was read.
   */
  async loadOlder(sessionId: string): Promise<boolean> {
    const transport = this.target.transport()
    if (this.getSnapshot().olderState.get(sessionId) !== 'more' || !transport?.readOlderTranscript) return false
    this.setOlderState(sessionId, 'loading')
    let more = true
    try {
      const page = await transport.readOlderTranscript(sessionId)
      more = page.more
      if (!this.restored.has(sessionId)) return false // removed meanwhile
      const older = itemsOf(page.text)
      if (older.length) {
        const current = this.timelineOf(sessionId)
        const next = fold([], [...older, ...current], this.nextKey)
        this.olderRows.set(sessionId, (this.olderRows.get(sessionId) ?? 0) + Math.max(0, next.length - current.length))
        this.setTimeline(sessionId, next)
      }
      return true
    } catch {
      return false
    } finally {
      if (this.restored.has(sessionId)) this.setOlderState(sessionId, more ? 'more' : 'done')
    }
  }

  // ── permissions ───────────────────────────────────────────────────────────────────────────

  /**
   * Re-reads outstanding prompts. The events that carried them do not survive a reload, and the
   * agent stays blocked until answered.
   */
  async refreshPermissions(sessionId: string): Promise<boolean> {
    if (!this.can()) return false
    try {
      const list = await this.need().listPendingPermissions(sessionId)
      this.set({ permissions: withEntry(this.getSnapshot().permissions, sessionId, list) })
      return true
    } catch {
      // Not an error to show: the caller asks again (the agent side does once the app is back).
      return false
    }
  }

  /**
   * Answers one blocked request. On a transport that decides on its event stream the box stays up,
   * marked `sent`, until `permission.decided` closes it (RLY-4-7); a target that has not fetched the
   * answer yet is `pending` and the box stays answerable.
   */
  async respondPermission(req: PermissionRequest, optionId: string, answers?: Record<string, string>): Promise<void> {
    const transport = this.need()
    const onStream = transport.decidesPermissionsOnStream === true
    if (onStream) this.setPermissionSendState(req.sessionId, req.requestId, 'sent')
    try {
      await transport.respondPermission({ sessionId: req.sessionId, requestId: req.requestId, optionId, answers: answers ?? null })
    } catch (e) {
      if (onStream && (e as { code?: string })?.code === 'DISCONNECTED') {
        this.setPermissionSendState(req.sessionId, req.requestId, 'pending')
        return
      }
      if (onStream) this.setPermissionSendState(req.sessionId, req.requestId, null)
      throw e
    }
    if (!onStream) this.dropPermission(req.sessionId, req.requestId)
  }

  // ── windows ───────────────────────────────────────────────────────────────────────────────

  /**
   * Opens the session's window, or brings it forward when it is already open. `replace` hands an
   * open window over to this session (a runner switch starts a new session for the same conversation).
   */
  open(sessionId: string, opts?: { replace?: string }): void {
    const state = this.getSnapshot()
    let openWindows = state.openWindows
    if (!openWindows.some((w) => w.id === sessionId)) {
      const at = opts?.replace ? openWindows.findIndex((w) => w.id === opts.replace) : -1
      openWindows =
        at >= 0
          ? openWindows.map((w, i) => (i === at ? { win: w.win, id: sessionId } : w))
          : [...openWindows, { win: ++this.windowSeq, id: sessionId }]
    }
    // Re-opening an open window must still raise it, or the click looks like it did nothing.
    this.set({ openWindows, front: { id: sessionId, seq: state.front.seq + 1 } })
  }

  close(sessionId: string): void {
    const state = this.getSnapshot()
    if (!state.openWindows.some((w) => w.id === sessionId)) return
    this.set({ openWindows: state.openWindows.filter((w) => w.id !== sessionId) })
  }

  // ── internals ─────────────────────────────────────────────────────────────────────────────

  private can(): boolean {
    return this.target.supports('session') !== 'unsupported'
  }

  /** The transport, or a typed refusal — never a silent no-op (RLY-5-121). */
  private need(): AgentTransport {
    if (!this.can()) throw new AgentFeatureUnsupportedError('session', 'unsupported')
    const transport = this.target.transport()
    if (!transport) throw new AgentTransportUnavailableError()
    return transport
  }

  private async command(sessionId: string, run: (t: AgentTransport) => Promise<void>): Promise<void> {
    try {
      await run(this.need())
    } catch (e) {
      this.markLost(sessionId, e)
      throw e
    }
  }

  private async load(): Promise<void> {
    const transport = this.target.transport()
    if (!transport) return
    try {
      for (const s of await transport.listSessions()) this.upsert(s)
    } catch {
      // The list is read again by `refreshList`.
    }
    await this.refreshRunners().catch(() => {})
    if (this.disposed) return
    // Replay live sessions before subscribing: a working session emits at once, and those entries
    // would otherwise be mistaken for a timeline that needs no restore. Ended ones replay on open.
    for (const s of this.getSnapshot().sessions.values()) {
      if (s.status === 'exited' || s.status === 'failed') continue
      await this.restoreTimeline(s.id).catch(() => {})
    }
    await this.attach()
  }

  /** Makes sure live events reach this store: initializes late, and re-attaches after a rebuild. */
  private async ensureLive(): Promise<void> {
    if (!this.getSnapshot().initialized) await this.init()
    else if (this.initPromise) await this.initPromise
    await this.attach()
  }

  /** Registers the live handlers on the current transport (IST-58). A no-op while it is the same. */
  private async attach(): Promise<void> {
    const transport = this.target.transport()
    if (this.disposed || !transport || transport === this.attachedTo) return
    this.detach()
    this.attachedTo = transport
    const on = async (run: () => Promise<() => void>) => {
      try {
        const stop = await run()
        // Disposed, or moved to another transport, while this subscription was being made: it is
        // not this store's any more, and left in place it would deliver every event twice.
        if (this.disposed || this.attachedTo !== transport) stop()
        else this.stops.push(stop)
      } catch {
        // One channel failing to subscribe does not take the others with it.
      }
    }
    await on(() =>
      transport.subscribe('session/update', null, (payload) => {
        if (payload && typeof payload === 'object' && typeof payload.id === 'string') this.upsert(payload)
      }),
    )
    await on(() =>
      transport.subscribe('session/permission', null, (payload) => {
        if (payload?.sessionId) this.addPermission(payload)
      }),
    )
    // Answered somewhere — this window, another one, or the same request seen twice.
    await on(() =>
      transport.subscribe('session/permission-resolved', null, (payload) => {
        if (payload?.sessionId) this.dropPermission(payload.sessionId, payload.requestId)
      }),
    )
    await on(() =>
      transport.subscribe('session/event', null, (payload) => {
        if (!payload?.sessionId || !payload.event) return
        const items = normalizeEvent(payload.event)
        // Anything the agent said back, an error included, ends the wait. The prompt's echo does not.
        if (items.some((item) => item.kind !== 'user')) this.setAwaiting(payload.sessionId, false)
        this.push(payload.sessionId, items)
        for (const item of items) if (item.kind === 'toolResult') this.toolFinished(payload.sessionId, item)
      }),
    )
  }

  private toolFinished(sessionId: string, result: SessionItem): void {
    if (!this.toolListeners.size) return
    // A call a sub-agent made is nested in its row's `children`; it is a tool the app answered all the same.
    const call = result.toolUseId ? findTool(this.timelineOf(sessionId), result.toolUseId) : undefined
    if (!call) return
    const event: ToolFinished = {
      sessionId,
      name: call.toolName ?? 'tool',
      ...(call.source ? { source: call.source } : {}),
      ok: result.ok !== false,
      result: result.text,
    }
    for (const listener of [...this.toolListeners]) {
      try {
        listener(event)
      } catch {
        // One bad listener does not stop the others.
      }
    }
  }

  private detach(): void {
    for (const stop of this.stops) stop()
    this.stops = []
    this.attachedTo = null
  }

  private upsert(s: AgentSession): void {
    const state = this.getSnapshot()
    const prev = state.sessions.get(s.id)
    let turnStartedAt = state.turnStartedAt
    // The start of a turn, stamped on the idle→running edge so the elapsed time survives a reopen.
    // On the first sight of a session the turn is already in flight: dated from its last activity.
    if (s.status === 'running' && prev?.status !== 'running') {
      turnStartedAt = withEntry(turnStartedAt, s.id, prev ? Date.now() : s.lastActivityAt || Date.now())
    }
    const awaitingReply =
      s.status === 'running' || s.status === 'exited' || s.status === 'failed'
        ? withMember(state.awaitingReply, s.id, false)
        : state.awaitingReply
    // A lost conversation stays ended whatever a late update says.
    const session: AgentSession = state.lost.has(s.id) ? { ...s, status: 'exited', revivesOnPrompt: false, nativeSessionId: undefined } : s
    const sessions = withEntry(state.sessions, s.id, session)
    this.set({ sessions, list: sortNewest(sessions), turnStartedAt, awaitingReply })
  }

  private push(sessionId: string, items: SessionItem[]): void {
    if (!items.length) return
    const next = fold(this.timelineOf(sessionId), items, this.nextKey)
    // Pages read by `loadOlder` sit in front of the head and are not trimmed: the history cursor has
    // moved past them, so a cut row could not be read again.
    const older = this.olderRows.get(sessionId) ?? 0
    this.setTimeline(sessionId, next.length > MAX_ITEMS + older ? trimMiddle(next, this.nextKey, HEAD_ITEMS + older) : next)
  }

  private setTimeline(sessionId: string, items: readonly SessionItem[]): void {
    this.set({ timelines: withEntry(this.getSnapshot().timelines, sessionId, items) })
  }

  private setAwaiting(sessionId: string, on: boolean): void {
    const awaitingReply = withMember(this.getSnapshot().awaitingReply, sessionId, on)
    if (awaitingReply !== this.getSnapshot().awaitingReply) this.set({ awaitingReply })
  }

  private setOlderState(sessionId: string, state: OlderState): void {
    this.set({ olderState: withEntry(this.getSnapshot().olderState, sessionId, state) })
  }

  private addPermission(req: PermissionRequest): void {
    const permissions = this.getSnapshot().permissions
    const list = permissions.get(req.sessionId) ?? []
    // The same prompt arrives again on a replay; one box per request.
    if (list.some((p) => sameId(p.requestId, req.requestId))) return
    this.set({ permissions: withEntry(permissions, req.sessionId, [...list, req]) })
  }

  private dropPermission(sessionId: string, requestId: unknown): void {
    this.setPermissionSendState(sessionId, requestId, null)
    const permissions = this.getSnapshot().permissions
    const list = permissions.get(sessionId)
    if (!list) return
    this.set({ permissions: withEntry(permissions, sessionId, list.filter((p) => !sameId(p.requestId, requestId))) })
  }

  private setPermissionSendState(sessionId: string, requestId: unknown, state: 'sent' | 'pending' | null): void {
    const key = permissionStateKey(sessionId, requestId)
    if ((this.getSnapshot().permissionSendStates.get(key) ?? null) === state) return
    this.set({
      permissionSendStates: withEntry(this.getSnapshot().permissionSendStates, permissionStateKey(sessionId, requestId), state ?? undefined),
    })
  }

  /** The app answered that it does not have this conversation: it is over, and says so. */
  private markLost(sessionId: string, error: unknown): boolean {
    if (!isConversationGone(error)) return false
    const state = this.getSnapshot()
    this.set({ lost: withMember(state.lost, sessionId, true) })
    const s = state.sessions.get(sessionId)
    if (s) this.upsert(s)
    return true
  }
}

export function createSessionStore(target: AgentTarget): SessionStore {
  return new SessionStore(target)
}

function sortNewest(sessions: ReadonlyMap<string, AgentSession>): AgentSession[] {
  return [...sessions.values()].sort((a, b) => b.createdAt - a.createdAt)
}

function permissionStateKey(sessionId: string, requestId: unknown): string {
  return `${sessionId}::${JSON.stringify(requestId)}`
}

function sameId(a: unknown, b: unknown): boolean {
  return JSON.stringify(a) === JSON.stringify(b)
}

/**
 * The app does not have the conversation a command named: refused with `scope` / `no_conversation`,
 * or its history read answered 404. The store marks it lost; a screen may start it again.
 */
export function isConversationGone(error: unknown): boolean {
  const code = rejectionCodeOf(error)
  return (!!code && LOST_CODES.has(code)) || (error instanceof RelayError && error.status === 404)
}

/** The app's refusal code, when the error carries one. */
export function rejectionCodeOf(error: unknown): string | undefined {
  if (error instanceof RelayCommandRejectedError) return error.rejectionCode
  const code = (error as { rejectionCode?: unknown } | null)?.rejectionCode
  return typeof code === 'string' ? code : undefined
}

function errorText(error: unknown): string {
  if (error instanceof RelayCommandRejectedError) return error.detail || error.rejectionCode
  if (error instanceof Error) return error.message
  return String(error)
}
