// Whether this page has the agent, and what the agent can do (design §6.1 `targetStore`).
//
// Ported from the source app's `agentTargetStore`. That store chose between five targets — the
// old desktop shell, a browser pairing on this computer, another computer through the server, this
// computer through the server, and the server's own model — and kept a device list for the last
// three. This app has exactly one: **this computer's app, reached from one of its own windows**
// (T1 the bundled screen, T2 the running standalone's pages, design §5.1). Pairing, remote access
// and the server model are gone (Q9), so what is left is the app-window half of the original:
//
//   - ask the app once whether this window may have the agent (`agent_window_status`);
//   - attach with a key this document makes and never stores (`agent_window_attach`);
//   - build the loopback transport over IPC and read its feature table;
//   - notice the connection going away, and attach again — at most every 10 s, put off rather than
//     dropped (IST-86-8), and only the newest attempt may write its result;
//   - the status chip's state and its three diagnostic numbers.
//
// An ordinary browser has no IPC and is `appWindow: 'no'` at once: no transport, every feature
// `unsupported`, and the screens say "open this in the app".

import { AppWindowError, appWindowFetch, asReason, connectAppWindow, probeAppWindow } from '../relay/appWindow'
import type { AppWindowReason, AppWindowStatus, Invoke } from '../relay/appWindow'
import { RelayClient } from '../relay/client'
import { createEphemeralIdentity, type BrowserIdentity } from '../relay/crypto/identityStore'
import type { PairedDevice } from '../relay/pairing'
import type { RelayChannel } from '../relay/transportShared'
import type { AgentCapabilities, AgentFeature, AgentFeatureSupport, AgentTransport } from '../transport/AgentTransport'
import { LocalRelayTransport } from '../transport/LocalRelayTransport'
import { Store } from './store'

/**
 * The states the status chip shows. The original's `remote`, `viaServer` and `server` were roads
 * and targets that no longer exist. `connecting` is the window before the first answer, which the
 * original drew as `disconnected` for the length of a round trip.
 */
export type TargetStatus = 'direct' | 'connecting' | 'disconnected' | 'needsReauth'

/** What the status chip's tooltip shows (RLY-5-6) — the app's own counters, over `metrics.get`. */
export interface TargetMetrics {
  /** `null` when nothing has been measured yet. Never `0` for "unmeasured". */
  firstEventP95Ms: number | null
  pollsPerMinute: number
  /** Work that has not reached the other end: outbox rows plus results waiting for an ack. */
  pending: number
}

export interface TargetState {
  /** `pending` until the app has answered; `no` in an ordinary browser. */
  appWindow: 'pending' | 'yes' | 'no'
  /**
   * Why the window has no agent, in the app's words — null when it has one. `needs_enrollment`: a T3
   * window whose account this computer is not connected to yet (`enrollAppWindow`).
   */
  appWindowReason: AppWindowReason | 'needs_enrollment' | 'unknown' | null
  /** This document's approval, in memory only. */
  pairing: PairedDevice | null
  /** The app's feature table, once it has answered for it. */
  capabilities: AgentCapabilities | null
  reachable: boolean
  needsReauth: boolean
  /** The app has been asked at least once (RLY-5-45) — "not asked" and "refused" are different facts. */
  checked: boolean
  status: TargetStatus
  metrics: TargetMetrics | null
}

/** The part of a target the session and ask stores read. */
export interface AgentTarget {
  subscribe(onChange: () => void): () => void
  supports(feature: AgentFeature): AgentFeatureSupport
  transport(): AgentTransport | null
}

export interface TargetStoreDeps {
  /** The app's IPC (`window.__TAURI__.core.invoke`), or null in an ordinary browser. */
  invoke: Invoke | null
  /** Whether this is an app window. Defaults to asking the app. Injected so a test stands in for it. */
  prober?: () => Promise<AppWindowStatus | null>
  /** How this document is approved. Defaults to `agent_window_attach` with an ephemeral key. */
  connector?: (identity: () => Promise<BrowserIdentity>) => Promise<PairedDevice>
  /** How the loopback client is built — the IPC road by default. A test puts `DeviceDouble` behind it. */
  clientFactory?: (paired: PairedDevice) => RelayChannel
  /** Listen for the window coming back to the front and recover then. Default: when there is a document. */
  watchFocus?: boolean
  now?: () => number
}

const REATTACH_INTERVAL_MS = 10_000

/**
 * Refusals that can end by themselves — the app still starting, the window's document being
 * replaced, an IPC hiccup — and so are tried again. The others (`not_trusted`, `insecure_origin`,
 * `not_server_window`, `bad_key`) are the app's decision about this window and stay as they are.
 */
const RETRYABLE: ReadonlySet<string> = new Set(['unavailable', 'not_attached', 'document_changed', 'unknown'])

export class TargetStore extends Store<TargetState> implements AgentTarget {
  private readonly prober: () => Promise<AppWindowStatus | null>
  private readonly connector: (identity: () => Promise<BrowserIdentity>) => Promise<PairedDevice>
  private readonly clientFactory: (paired: PairedDevice) => RelayChannel
  private readonly now: () => number
  /** Kept out of the snapshot: it holds crypto keys and in-flight poll loops. */
  private relayTransport: LocalRelayTransport | null = null
  /** The key this document connects with: made once, kept in memory, gone with the document. */
  private identity: Promise<BrowserIdentity> | null = null
  private probe: Promise<void> | null = null
  private attaching: Promise<void> | null = null
  private lastReattachAt = -Infinity
  private reattachTimer: ReturnType<typeof setTimeout> | null = null
  /** Bumped by every `refresh`, so one that a newer one overtook does not write its result. */
  private refreshSeq = 0
  private stopWatching: (() => void) | null = null
  /** Refreshes in flight — a focus during one is not a reason to start over. */
  private refreshing = 0
  private disposed = false

  constructor(deps: TargetStoreDeps) {
    super({
      appWindow: deps.invoke ? 'pending' : 'no',
      appWindowReason: null,
      pairing: null,
      capabilities: null,
      reachable: false,
      needsReauth: false,
      checked: false,
      status: deps.invoke ? 'connecting' : 'disconnected',
      metrics: null,
    })
    const invoke = deps.invoke
    this.now = deps.now ?? (() => Date.now())
    this.prober = deps.prober ?? (() => (invoke ? probeAppWindow(invoke) : Promise.resolve(null)))
    this.connector =
      deps.connector ??
      ((identity) => {
        if (!invoke) return Promise.reject(new AppWindowError('unavailable'))
        return connectAppWindow({ invoke, identity })
      })
    this.clientFactory =
      deps.clientFactory ??
      ((paired) => {
        if (!invoke) throw new AppWindowError('unavailable')
        // The loopback is reached over IPC with this document's own key, and there is no socket —
        // the long poll goes over IPC too (IST-86-4).
        return new RelayClient(paired, { fetch: appWindowFetch(invoke), identity: () => this.windowIdentity() })
      })
    if ((deps.watchFocus ?? typeof document !== 'undefined') && typeof document !== 'undefined') {
      // The likeliest moment for the app to have restarted is while this window was in the back.
      const onReturn = () => {
        if (document.visibilityState === 'visible') void this.recoverIfOffline()
      }
      document.addEventListener('visibilitychange', onReturn)
      globalThis.addEventListener?.('focus', onReturn)
      this.stopWatching = () => {
        document.removeEventListener('visibilitychange', onReturn)
        globalThis.removeEventListener?.('focus', onReturn)
      }
    }
  }

  /** In an app window and attached, or about to be. */
  get isAppWindow(): boolean {
    return this.getSnapshot().appWindow === 'yes'
  }

  /** Chosen but not reachable — what every agent control reads to decide whether it may be pressed. */
  get offline(): boolean {
    const status = this.getSnapshot().status
    return status === 'disconnected' || status === 'needsReauth'
  }

  /**
   * What the agent can do with one feature. Synchronous on purpose — called from render. Until the
   * app has answered, everything reads `unsupported`: a control that appears late is better than one
   * that fails on click.
   */
  supports(feature: AgentFeature): AgentFeatureSupport {
    return this.getSnapshot().capabilities?.features[feature] ?? 'unsupported'
  }

  /** "Can it do this at all" — `native` counts, it only has to be confirmed on this computer. */
  can(feature: AgentFeature): boolean {
    return this.supports(feature) !== 'unsupported'
  }

  /** The loopback transport, or null when this window has no approval to build one on. */
  transport(): LocalRelayTransport | null {
    const paired = this.getSnapshot().pairing
    if (!paired) return null
    if (!this.relayTransport) {
      const built = new LocalRelayTransport(this.clientFactory(paired))
      // The transport is the first to know the app went away — the poll loop keeps asking long after
      // the last command. Only while it is the current one: a replaced transport fails on its way
      // out, and that failure is not the new connection's (IST-86-8).
      built.onConnectionTrouble = (error) => {
        if (this.relayTransport === built) this.reportTrouble(error)
      }
      this.relayTransport = built
    }
    return this.relayTransport
  }

  /**
   * A failure about the connection rather than one command. An app window's approval ends with a
   * reload elsewhere, the app restarting, or the window's document changing — none of them the
   * person's to fix — so it attaches again.
   */
  reportTrouble(error: unknown): void {
    const code = (error as { code?: string } | null)?.code
    if (code === 'NEEDS_REAUTH' || code === 'BLOCKED_ORIGIN' || code === 'DISCONNECTED') {
      this.patch({ reachable: false })
      void this.reattach()
    }
  }

  /**
   * Asks the app whether this is an app window, attaches if it is, and loads the feature table.
   * Cheap to call again: the probe runs once per document and the attach once per approval.
   */
  async refresh(): Promise<void> {
    if (this.disposed) return
    this.refreshing++
    try {
      await this.refreshOnce()
    } finally {
      this.refreshing--
    }
  }

  private async refreshOnce(): Promise<void> {
    const seq = ++this.refreshSeq
    await this.resolveAppWindow()
    if (this.disposed) return
    if (this.getSnapshot().appWindow !== 'yes') {
      this.patch({ checked: true })
      return
    }
    if (!this.getSnapshot().pairing) await this.attach()
    if (this.disposed || seq !== this.refreshSeq) return

    const relay = this.transport()
    if (!relay) {
      this.patch({ capabilities: null, reachable: false, checked: true })
      // The attach failed. Only the app's own "no" stays; anything that can pass is tried again —
      // otherwise the window sat offline until it next gained focus (IST-86-8).
      if (RETRYABLE.has(this.getSnapshot().appWindowReason ?? 'unknown')) void this.reattach()
      return
    }
    try {
      const capabilities = await relay.capabilities()
      // A newer refresh (a reattach, say) owns the state now (IST-86-8).
      if (this.disposed || seq !== this.refreshSeq) return
      this.patch({ capabilities, reachable: true, needsReauth: relay.client.needsReauth, checked: true })
    } catch (e) {
      // Usually the transport a newer refresh replaced: its failure is not this window's state.
      if (this.disposed || seq !== this.refreshSeq) return
      const needsReauth = relay.client.needsReauth || (e as { code?: string } | null)?.code === 'NEEDS_REAUTH'
      this.patch({ capabilities: null, reachable: false, needsReauth, checked: true })
      // The app's port was never this page's to probe; the approval is what to renew.
      void this.reattach()
    }
  }

  /**
   * Brings the agent back after the app restarted under this window (RLY-5-57). Nothing else re-asks:
   * `refresh` runs at boot, and a restart is not a boot of this page.
   */
  async recoverIfOffline(): Promise<void> {
    const state = this.getSnapshot()
    // Not before the first answer, and not while one is on its way: tearing down an attach that is
    // about to succeed would also start the 10 s wait for no reason.
    if (state.appWindow !== 'yes' || state.reachable || !state.checked || this.refreshing) return
    await this.reattach()
  }

  /** Drops this document's approval and its transport and attaches again — at most every 10 s. */
  async reattach(): Promise<void> {
    if (this.disposed) return
    const now = this.now()
    const wait = this.lastReattachAt + REATTACH_INTERVAL_MS - now
    if (wait > 0) {
      // Put off, not dropped: nothing else asks again until the window regains focus, so a dropped
      // request left the agent offline on screen until the person switched windows (IST-86-8).
      this.reattachTimer ??= setTimeout(() => {
        this.reattachTimer = null
        if (!this.getSnapshot().reachable) void this.reattach()
      }, wait)
      return
    }
    this.lastReattachAt = now
    this.dropTransport()
    this.patch({ pairing: null })
    await this.refresh()
  }

  /** `metrics.get` for the status chip's tooltip. A failure is `null`, never a thrown error. */
  async refreshMetrics(): Promise<void> {
    const relay = this.getSnapshot().reachable ? this.transport() : null
    if (!relay) {
      this.patch({ metrics: null })
      return
    }
    try {
      const snapshot = await relay.metrics()
      const num = (key: string) => (typeof snapshot[key] === 'number' ? (snapshot[key] as number) : 0)
      const p95 = snapshot['commandToFirstEventP95Ms']
      this.patch({
        metrics: {
          firstEventP95Ms: typeof p95 === 'number' ? p95 : null,
          pollsPerMinute: num('pollRequestsPerMinute'),
          // Both are work that has not reached the other end; somebody reading one number wants the total.
          pending: num('outboxPendingItems') + num('acksPending'),
        },
      })
    } catch {
      this.patch({ metrics: null })
    }
  }

  /** Stops the transport's loops, the retry timer and the focus listener. */
  dispose(): void {
    this.disposed = true
    // Whatever is still in flight finds a newer refresh owns the state, and writes nothing.
    this.refreshSeq++
    this.dropTransport()
    if (this.reattachTimer) clearTimeout(this.reattachTimer)
    this.reattachTimer = null
    this.stopWatching?.()
    this.stopWatching = null
  }

  // ── internals ─────────────────────────────────────────────────────────────────────────────

  private windowIdentity(): Promise<BrowserIdentity> {
    this.identity ??= createEphemeralIdentity()
    return this.identity
  }

  private resolveAppWindow(): Promise<void> {
    if (this.getSnapshot().appWindow !== 'pending') return Promise.resolve()
    this.probe ??= this.prober()
      .then((status) => {
        this.patch({
          appWindow: status ? 'yes' : 'no',
          appWindowReason:
            status?.state === 'unavailable'
              ? asReason(status.reason)
              : status?.state === 'needs_enrollment'
                ? 'needs_enrollment'
                : null,
        })
      })
      .catch(() => this.patch({ appWindow: 'no' }))
    return this.probe
  }

  private attach(): Promise<void> {
    this.attaching ??= this.connector(() => this.windowIdentity())
      .then((pairing) => this.patch({ pairing, appWindowReason: null }))
      .catch((e: unknown) =>
        this.patch({ pairing: null, appWindowReason: e instanceof AppWindowError ? e.reason : 'unknown' }),
      )
      .finally(() => {
        this.attaching = null
      })
    return this.attaching
  }

  private dropTransport(): void {
    const relay = this.relayTransport
    this.relayTransport = null
    if (relay) void relay.dispose()
  }

  /** `set` with the status worked out from the rest, so it can never disagree with it. */
  private patch(change: Partial<TargetState>): void {
    const next = { ...this.getSnapshot(), ...change }
    const status: TargetStatus =
      next.appWindow === 'no'
        ? 'disconnected'
        : next.needsReauth
          ? 'needsReauth'
          : next.reachable
            ? 'direct'
            : next.checked
              ? 'disconnected'
              : 'connecting'
    this.set({ ...change, status })
  }
}

export function createTargetStore(deps: TargetStoreDeps): TargetStore {
  return new TargetStore(deps)
}
