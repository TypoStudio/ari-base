// The event long poll, one loop per subscribed conversation (RLY-2-9).
//
// `GET /v1/conversations/:id/events?after=<seq>` holds for up to 25 s and answers one sealed
// `{ events, cursor, generation }` (desktop/protocol/README.md §8), with `events: []` when nothing
// happened. That shape decides everything here:
//
//   - **One request in flight per conversation.** A second overlapping poll would hand the same
//     events to two callers and race the cursor backwards.
//   - **The cursor is `(generation, seq)`, not `seq`.** README §4.3: the runtime event counter
//     restarts at 0 when the conversation's process is relaunched, so comparing `seq` alone reads
//     a brand-new event as one already seen.
//   - **The body carries that cursor, not the last event.** An empty page still has to say where
//     the next `after` goes, and there is no event in it to take that from. A body cursor ahead of
//     where the events left the loop is therefore loss — the same `onGap` as a hole in a page.
//   - **A gap is a loss, not a hiccup.** §4.3 again: the counter is gapless by construction, so a
//     hole means events were dropped and the fix is to re-read the snapshot — resubscribing from
//     the same cursor would only skip them quietly. That is what `onGap` is for.
//   - **A hidden tab stops asking.** A laptop in a bag holding a 25 s poll open forever keeps the
//     app awake for a screen nobody is looking at. After five hidden minutes the loop parks and
//     resumes from the cursor it stopped at — no events are lost, they are still on the app.
//
// **Not every loop holds its request (RLY-5-125).** Over the loopback the browser opens at most six
// connections to the app, and one held poll per conversation used all of them — every command then
// waited in the browser for a poll to come back. A loop given `hold` asks it before each request:
// a release function means "hold, and give the slot back after", `null` means ask with `wait=0` and
// be answered at once. Without `hold` every request holds, as before.
//
// Backoff applies to empty answers and to failures alike, with jitter so a page with eight
// conversations does not wake the app eight times at once. It never exceeds 15 s: an idle
// conversation that comes alive should be visible within that, and the long poll itself is what
// makes the common case immediate.

import { RelayError, type EventPage } from './client'
import type { InnerEvent } from './protocol'

/**
 * The one thing this loop needs of a client (RLY-4-5).
 *
 * Was `RelayClient`. The loop never touched anything else on it, and the server-relayed client
 * answers the same call from the same `{ events, cursor, generation }` body — so naming the single
 * member is what let the remote transport reuse this loop rather than grow a second one with the
 * same backoff, the same gap detection and the same hidden-tab parking to keep in step.
 */
export interface EventSource {
  /** `wait` in seconds; absent is the source's own hold (RLY-5-125). */
  getEvents(conversationId: string, afterSeq: number, options?: { wait?: number }): Promise<EventPage>
}

/** Ceiling for the idle/error backoff. */
export const MAX_BACKOFF_MS = 15_000
/** First backoff step; doubles up to the ceiling. */
export const BASE_BACKOFF_MS = 500
/** How long a tab may be hidden before the loop parks. */
export const HIDDEN_PARK_MS = 5 * 60_000
/** How often a parked loop checks whether the tab came back. */
export const PARKED_CHECK_MS = 1_000

/** Where the next poll resumes from. `seq` is the last event number *received*. */
export interface EventCursor {
  generation: number
  seq: number
}

export interface EventPollerDeps {
  client: EventSource
  conversationId: string
  /** Every event, in order. Throwing from here does not stop the loop. */
  onEvent: (event: InnerEvent) => void
  /** A hole in the sequence: the caller re-reads the snapshot and calls `reset` with its cursor. */
  onGap?: (expected: number, received: number) => void
  /** Transport-level trouble, so the target store can show `연결 안 됨` / `다시 인증 필요`. */
  onError?: (error: RelayError) => void
  now?: () => number
  sleep?: (ms: number) => Promise<void>
  /** `document.hidden`, injected so this runs under node. */
  hidden?: () => boolean
  random?: () => number
  /**
   * RLY-5-125. Asked before each request: a release function to hold the request (call it when the
   * answer is in), or `null` to be answered at once with `wait=0`. Absent: always hold.
   */
  hold?: () => (() => void) | null
}

export class EventPoller {
  private readonly deps: Required<Omit<EventPollerDeps, 'onGap' | 'onError' | 'hold'>> &
    Pick<EventPollerDeps, 'onGap' | 'onError' | 'hold'>
  private cursor: EventCursor = { generation: 0, seq: -1 }
  private running = false
  private stopped = false
  private hiddenSince: number | null = null
  private backoff = 0
  /** The loop itself, kept so `stop()` can be awaited in a test. */
  private loop: Promise<void> | null = null
  /** Ends the current backoff sleep early; see `wake`. */
  private wakeUp: (() => void) | null = null

  constructor(deps: EventPollerDeps) {
    this.deps = {
      now: () => Date.now(),
      sleep: (ms: number) => new Promise((resolve) => setTimeout(resolve, ms)),
      hidden: () => typeof document !== 'undefined' && document.hidden,
      random: () => Math.random(),
      ...deps,
    }
  }

  /** The cursor the next request will use. */
  get position(): EventCursor {
    return { ...this.cursor }
  }

  get active(): boolean {
    return this.running
  }

  /**
   * Starts polling after `cursor`. The caller has read the snapshot first and passes its `seq`
   * and `generation` — README §4.3: reading the snapshot and subscribing separately loses
   * whatever happened in between, so the snapshot *is* the cursor.
   */
  start(cursor: EventCursor): void {
    this.cursor = { ...cursor }
    if (this.running) return
    this.running = true
    this.stopped = false
    this.loop = this.run()
  }

  /** Moves the cursor without restarting — used after a gap sent the caller back to the snapshot. */
  reset(cursor: EventCursor): void {
    this.cursor = { ...cursor }
    this.backoff = 0
  }

  /**
   * Asks again now instead of after the backoff (RLY-5-125). For a conversation that has just been
   * sent something: its loop may be resting between quick asks, and the answer is about to arrive.
   */
  wake(): void {
    this.backoff = 0
    this.wakeUp?.()
  }

  /** Stops after the in-flight request settles. */
  async stop(): Promise<void> {
    this.stopped = true
    this.wakeUp?.()
    this.running = false
    const loop = this.loop
    this.loop = null
    if (loop) await loop.catch(() => {})
  }

  private async run(): Promise<void> {
    while (!this.stopped) {
      if (await this.parkedWhileHidden()) continue

      let page: EventPage
      const release = this.deps.hold ? this.deps.hold() : undefined
      try {
        page = await this.deps.client.getEvents(
          this.deps.conversationId,
          this.cursor.seq,
          release === null ? { wait: 0 } : undefined,
        )
      } catch (e) {
        release?.()
        const error =
          e instanceof RelayError ? e : new RelayError('DISCONNECTED', String((e as Error)?.message ?? e))
        this.deps.onError?.(error)
        // `다시 인증 필요` is not something another poll can fix; the user re-pairs. Every other
        // failure is worth retrying, because the app coming back is the normal case.
        if (error.code === 'NEEDS_REAUTH' || error.code === 'BLOCKED_ORIGIN') {
          this.running = false
          return
        }
        await this.backoffSleep()
        continue
      }

      release?.()
      if (this.stopped) return

      if (page.events.length === 0) {
        // The long poll timed out. Not an error and not a reason to give up — but the body still
        // carries a cursor, and one that has moved past us means events were dropped.
        this.reconcile(page)
        // Held for the source's full wait (the event socket): the next ask is itself the wait, and
        // sleeping first would only leave a gap with no pull open.
        if (page.held) {
          this.backoff = 0
          continue
        }
        await this.backoffSleep()
        continue
      }

      this.backoff = 0
      this.consume(page)
    }
    this.running = false
  }

  /** Hands the events on, in order, and advances the cursor. */
  private consume(page: EventPage): void {
    for (const event of page.events) {
      // A new execution generation restarts the counter at 0 (README §4.3). Accept it and rebase
      // rather than reading `seq: 0` as an event from before the cursor.
      if (event.generation > this.cursor.generation) {
        this.cursor = { generation: event.generation, seq: event.seq - 1 }
      } else if (event.generation < this.cursor.generation) {
        continue // an event from a generation already replaced; the app is catching up
      }

      const expected = this.cursor.seq + 1
      if (event.seq > expected) {
        // Gapless by construction, so this is loss. §4.3: re-read the snapshot.
        this.deps.onGap?.(expected, event.seq)
        this.cursor = { generation: event.generation, seq: event.seq }
        try {
          this.deps.onEvent(event)
        } catch {
          // A handler that throws is the caller's problem, not a reason to drop the stream.
        }
        continue
      }
      if (event.seq < expected) continue // already delivered; a resend after a retry

      this.cursor = { generation: event.generation, seq: event.seq }
      try {
        this.deps.onEvent(event)
      } catch {
        // As above.
      }
    }
    this.reconcile(page)
  }

  /**
   * Settles the cursor against the body (§8), which is what the next `after` is taken from.
   *
   * Three outcomes. The body agreeing with where the events left the loop is the normal one and
   * does nothing. A body *behind* us is a resend after a retry and is ignored — rewinding would
   * replay what was already delivered. A body *ahead* of us is the case worth having: events
   * between the two were dropped, and §4.3 says a hole is loss, so the caller re-reads the
   * snapshot exactly as it does for a hole inside a page.
   */
  private reconcile(page: EventPage): void {
    if (page.generation > this.cursor.generation) {
      // The conversation's process was relaunched and the counter restarted at 0. Anything it
      // has already recorded under the new generation is unread.
      if (page.cursor >= 0) this.deps.onGap?.(0, page.cursor)
      this.cursor = { generation: page.generation, seq: page.cursor }
      return
    }
    if (page.generation < this.cursor.generation) return
    if (page.cursor <= this.cursor.seq) return
    this.deps.onGap?.(this.cursor.seq + 1, page.cursor)
    this.cursor = { generation: page.generation, seq: page.cursor }
  }

  /**
   * Returns true when it slept instead of polling. A tab that has been hidden for more than five
   * minutes stops asking; the cursor stays where it is, so coming back reads the backlog.
   */
  private async parkedWhileHidden(): Promise<boolean> {
    if (!this.deps.hidden()) {
      this.hiddenSince = null
      return false
    }
    const now = this.deps.now()
    if (this.hiddenSince === null) {
      this.hiddenSince = now
      return false
    }
    if (now - this.hiddenSince < HIDDEN_PARK_MS) return false
    await this.deps.sleep(PARKED_CHECK_MS)
    return true
  }

  /** Exponential with full jitter, capped. Jitter keeps several conversations from syncing up. */
  private async backoffSleep(): Promise<void> {
    this.backoff = this.backoff === 0 ? BASE_BACKOFF_MS : Math.min(this.backoff * 2, MAX_BACKOFF_MS)
    const jittered = Math.floor(this.backoff * (0.5 + this.deps.random() * 0.5))
    await Promise.race([
      this.deps.sleep(jittered),
      new Promise<void>((resolve) => (this.wakeUp = resolve)),
    ])
    this.wakeUp = null
  }
}
