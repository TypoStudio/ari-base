// What one browser tab is, and the one thing tabs say to each other (RLY-5-2).
//
// Two tabs of the same browser share everything the relay authenticates with: the browser key, the
// loopback session, the conversation. The app therefore cannot tell them apart, and it must not —
// a tab id is a *recipient name*, not a credential (README §3.2, 빠른대화). Two things follow, and
// they are the whole of this module:
//
//   1. a tab names itself, so an event addressed to the tab that asked (`quick.navigate`) can be
//      ignored by every other tab, and a decision can say which tab took it;
//   2. a tab tells its siblings when the *connection* changed — the execution target was switched,
//      this browser was paired with an app, the pairing was dropped — because those live in
//      `localStorage` and a sibling tab has no other way to notice.
//
// Nothing else goes on the channel. No conversation text, no proposals, no decisions, no ids:
// business state travels through the app, which is the only side that authenticates it, and a
// `BroadcastChannel` message is unauthenticated by construction — any script on this origin can
// post one. So the contract is deliberately tiny: `{ type }` and nothing more, and
// `relay-multitab.test.ts` asserts that shape rather than trusting this comment.

import { separateSessionId } from '@/utils/windowSession'

/** `sessionStorage` key holding this tab's name. Per tab by definition — that is the point. */
const TAB_KEY = 'it-agent-tab-id'

/** The channel name. One per origin; every tab of this app joins it. */
export const RELAY_CHANNEL = 'sitk-relay'

/** The channel this tab joins: the shared one, or one of its own per separate session (IST-73), so
 *  tabs signed into different accounts do not act on each other's announcements. */
function channelName(): string {
  const session = separateSessionId()
  return session ? `${RELAY_CHANNEL}:${session}` : RELAY_CHANNEL
}

/**
 * What a sibling tab may be told. Three facts, all about the connection and none about the work.
 *
 * `logged-out` is the pairing being dropped on this browser (`relayPairingStore.forget`): the relay
 * target disappears, and a sibling still showing it would send commands into a registration that no
 * longer exists.
 */
export type RelayTabMessageType = 'target-changed' | 'paired' | 'logged-out'

export interface RelayTabMessage {
  type: RelayTabMessageType
}

/**
 * This tab's name, stable for as long as the tab lives.
 *
 * `sessionStorage` rather than `localStorage`: the latter is shared between tabs, which would make
 * every tab answer to the same name and defeat the one thing this value is for. A duplicated tab
 * inherits its parent's `sessionStorage` and so its name, which is the acceptable direction — the
 * cost is a navigation applied twice, not a decision attributed to the wrong browser.
 */
export function browserTabId(): string {
  if (typeof sessionStorage === 'undefined') return ''
  let id = sessionStorage.getItem(TAB_KEY)
  if (!id) {
    id = `tab-${Math.random().toString(36).slice(2, 10)}`
    sessionStorage.setItem(TAB_KEY, id)
  }
  return id
}

/** The shared channel, opened on first use. `null` where the browser has none (old Safari, SSR). */
let channel: BroadcastChannel | null = null

function open(): BroadcastChannel | null {
  if (channel) return channel
  if (typeof BroadcastChannel === 'undefined') return null
  channel = new BroadcastChannel(channelName())
  return channel
}

/**
 * Tells the other tabs of this browser that the connection changed.
 *
 * Fire and forget, and never awaited: a sibling that is asleep, gone or on a browser without the
 * API simply refreshes on its own next interaction. The posting tab does not receive its own
 * message — `BroadcastChannel` excludes the sender — so the caller does its own refresh directly.
 */
export function announceRelayChange(type: RelayTabMessageType): void {
  const bus = open()
  if (!bus) return
  const message: RelayTabMessage = { type }
  try {
    bus.postMessage(message)
  } catch {
    // A closed channel after a navigation. Nothing here is worth an error on screen.
  }
}

/**
 * Runs `handler` when a sibling tab announces a change. Returns the unsubscribe.
 *
 * Messages that are not one of the three types are dropped: the channel is open to every script on
 * the origin, so what arrives is input, not instruction.
 */
export function onRelayChange(handler: (type: RelayTabMessageType) => void): () => void {
  const bus = open()
  if (!bus) return () => {}
  const listener = (event: MessageEvent) => {
    const type = (event.data as RelayTabMessage | null)?.type
    if (type !== 'target-changed' && type !== 'paired' && type !== 'logged-out') return
    handler(type)
  }
  bus.addEventListener('message', listener)
  return () => bus.removeEventListener('message', listener)
}
