// The browser half of `sitk://draft` (RLY-3-9).
//
// A third-party page cannot reach the relay app's loopback API and must not be able to: the widget
// loader in `web/src/widget/` speaks only to the tracker origin, and the deep link it emits can do
// exactly one thing — open a tab here. The text it wanted in the composer is **not** in that URL.
// It is in the relay app's memory, under a `dft_` id, for ten minutes.
//
// So this module is the pick-up:
//
//   1. `/agent/draft?issue=DEV-1&draft=dft_…` opens on the tracker origin;
//   2. this asks the relay app for the text over the sealed control conversation (`draft.take`),
//      which only an approved browser of this deployment can do;
//   3. the composer is filled and **the user presses send**. Nothing is started here.
//
// Every failure has its own state rather than an empty composer, because the three are different
// things to do next: reconnect the app, ask the page for the link again, or just type. Design §3 —
// "조용히 실패시키지 않는다".

import { RelayError } from '@/agent/relay/client'
import { RelayCommandRejectedError, LocalRelayTransport } from '@/agent/transport/LocalRelayTransport'
import type { RelayDraft } from '@/agent/transport/LocalRelayTransport'
import { useAgentTargetStore } from '@/stores/agentTargetStore'

export type { RelayDraft }

/** The app's answer when the draft is not there: taken already, expired, or another server's. */
export const DRAFT_NOT_FOUND = 'draft_not_found'

/** `dft_` + 22 base64url characters (desktop/protocol/README.md §1). */
const DRAFT_ID = /^dft_[A-Za-z0-9_-]{22}$/

export type DraftOutcome =
  /** The text is here. The composer is filled and waits for the user. */
  | { status: 'ready'; draft: RelayDraft }
  /**
   * No relay app answered. The id is handed back so the screen can try again while the draft is
   * still alive — the app may simply not be running yet, and re-opening the link from the page is
   * the one thing the user cannot do from here.
   */
  | { status: 'disconnected'; draftId: string; messageKey: string }
  /** The app answered "no such draft": already taken, older than ten minutes, or not ours. */
  | { status: 'gone'; messageKey: string }
  /** The link itself is unusable — a `draft` parameter that is not an id. */
  | { status: 'invalid'; messageKey: string }

/** What a caller has to be able to do for [`takeDraft`] to work. Injected so a test can stand in. */
export interface DraftDeps {
  /**
   * The relay transport for *this page's* deployment, or `null` when there is none connected.
   * Null is not an error — it is the ordinary state of a browser whose app is not running, and it
   * is what makes the difference between "reconnect" and "this draft is gone".
   */
  relay: () => Pick<LocalRelayTransport, 'takeDraft'> | null
}

export function isDraftId(value: unknown): value is string {
  return typeof value === 'string' && DRAFT_ID.test(value)
}

/**
 * Collects one draft. Never throws: every outcome is a state the screen draws.
 *
 * The id is checked here before it goes anywhere, because it arrives in a URL a page we do not
 * control produced, and an id that cannot be one is a link to complain about rather than a command
 * to send.
 */
export async function takeDraft(draftId: unknown, deps: DraftDeps): Promise<DraftOutcome> {
  if (!isDraftId(draftId)) {
    return { status: 'invalid', messageKey: 'agent.draft.invalidLink' }
  }

  const relay = deps.relay()
  if (!relay) {
    return {
      status: 'disconnected',
      draftId,
      messageKey: 'agent.target.status.disconnected',
    }
  }

  try {
    return { status: 'ready', draft: await relay.takeDraft(draftId) }
  } catch (e) {
    if (e instanceof RelayCommandRejectedError && e.rejectionCode === DRAFT_NOT_FOUND) {
      return { status: 'gone', messageKey: 'agent.draft.gone' }
    }
    // A connection failure keeps the id: the app coming back within the ten minutes is the case
    // this whole flow exists for. `NEEDS_REAUTH` lands here too, and the pairing entry beside the
    // message is what answers it.
    if (e instanceof RelayError) {
      return { status: 'disconnected', draftId, messageKey: 'agent.target.status.disconnected' }
    }
    // Anything else is still a refusal, and a refusal the user can do nothing about is the same
    // screen as a draft that is gone — with the app's own message, not a guess.
    return { status: 'gone', messageKey: 'agent.draft.gone' }
  }
}

/**
 * The real dependency: the relay target selected for this origin, and only that.
 *
 * `transport()` also answers for the desktop shell (`TauriAgentTransport`), which has no
 * `takeDraft` — a draft belongs to the relay app that received the link (D8), so anything that is
 * not a `LocalRelayTransport` counts as "no relay here" and the screen says 연결 안 됨.
 */
export function relayDraftDeps(): DraftDeps {
  return {
    relay: () => {
      const transport = useAgentTargetStore().transport()
      return transport instanceof LocalRelayTransport ? transport : null
    },
  }
}
