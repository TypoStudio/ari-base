// `agent.transcript` — a conversation's turns, for a page that grades or summarises it (design §5.4,
// P4 plan §4.3). No command of its own: it reads `GET /v1/conversations/:id` and pages
// `GET /v1/conversations/:id/history` backwards, the routes the timeline already reads, so it can
// read only what those routes give this page's origin.
//
// What it does not return, because the read routes do not carry it: a tool call's result text
// (a recorded call keeps whether it succeeded, `ok`, and nothing of its output), thinking, and the
// conversation's `instructions`.

import type { ConversationTurn, HistoryCursor, TurnOutcome, TurnRole } from '../relay/protocol'

/** One tool call of a turn, as it was recorded. */
export interface TranscriptToolCall {
  name: string
  input: unknown
  /** The app trimmed the arguments. */
  inputTruncated?: boolean
  /** Whether the call's result reported success; absent while no result is recorded. */
  ok?: boolean
  /** `host` for the app's own tools. */
  source?: 'host'
}

export interface TranscriptTurn {
  turnId: string
  role: TurnRole
  startedAtMs: number
  /** Absent while the turn is still running. */
  endedAtMs?: number
  /** Every text piece of the turn, joined in order. */
  text: string
  toolCalls: TranscriptToolCall[]
  /** How the turn ended. Absent while it runs, and from an app older than the field. */
  outcome?: TurnOutcome
}

export interface Transcript {
  /** Oldest first, at most `maxTurns` — the newest ones. */
  turns: TranscriptTurn[]
  /** Older turns exist that are not here: past `maxTurns`, or cut by the app's retention. */
  truncated: boolean
}

/** One read of the routes: the snapshot's turns (no `before`), or a history page's. */
export interface TurnPage {
  turns: ConversationTurn[]
  /** Where the page before this one ends; null at the start. */
  before: HistoryCursor | null
  /** The app's retention removed the conversation's first events (`truncatedBeforeSeq`). */
  cut?: boolean
}

export const DEFAULT_MAX_TURNS = 500

/** `turn.ended.outcome`'s values; another one is left out, as the timeline leaves it out live. */
const OUTCOMES: ReadonlySet<string> = new Set<TurnOutcome>(['completed', 'interrupted', 'failed', 'unknown'])

/**
 * Route turns, oldest first, as transcript turns. A turn a page boundary split arrives twice with
 * one `turnId`, the older half first; the halves become one turn. The app folds each history page
 * on its own, so a call whose result landed on the newer page, or a turn whose end did, comes back
 * without `ok` or `endedAtMs` — this fold cannot recover them (P4-C report, contract gaps).
 */
export function reduceTranscript(turns: readonly ConversationTurn[]): TranscriptTurn[] {
  const out: TranscriptTurn[] = []
  for (const turn of turns) {
    const next = turnOf(turn)
    const last = out.at(-1)
    if (last?.turnId !== next.turnId) {
      out.push(next)
      continue
    }
    last.text += next.text
    last.toolCalls.push(...next.toolCalls)
    if (next.endedAtMs === undefined) delete last.endedAtMs
    else last.endedAtMs = next.endedAtMs
    if (next.outcome === undefined) delete last.outcome
    else last.outcome = next.outcome
  }
  return out
}

/**
 * Reads pages with `read` until `maxTurns` turns are in hand or the start is reached, and answers
 * the newest `maxTurns`. Whatever `read` throws is passed through.
 */
export async function transcript(
  read: (before?: HistoryCursor) => Promise<TurnPage>,
  options: { maxTurns?: number } = {},
): Promise<Transcript> {
  const asked = options.maxTurns
  const max = typeof asked === 'number' && Number.isFinite(asked) ? Math.max(1, Math.floor(asked)) : DEFAULT_MAX_TURNS
  const first = await read()
  let raw = first.turns
  let turns = reduceTranscript(raw)
  let before = first.before
  let cut = first.cut === true
  // One turn more than asked for: the oldest one in hand may be the newer half of a split turn.
  while (before && turns.length <= max) {
    const page = await read(before)
    raw = [...page.turns, ...raw]
    turns = reduceTranscript(raw)
    cut ||= page.cut === true
    // A cursor that does not move back would page forever: stop, and say the start was not reached.
    const moved = !page.before || page.before.generation < before.generation || (page.before.generation === before.generation && page.before.seq < before.seq)
    if (!moved) {
      cut = true
      break
    }
    before = page.before
  }
  return { turns: turns.slice(-max), truncated: turns.length > max || cut }
}

function turnOf(turn: ConversationTurn): TranscriptTurn {
  const toolCalls: TranscriptToolCall[] = []
  for (const part of turn.parts ?? []) {
    if (part.kind !== 'toolCall') continue
    toolCalls.push({
      name: part.name,
      input: part.input,
      ...(part.inputTruncated ? { inputTruncated: true } : {}),
      ...(typeof part.ok === 'boolean' ? { ok: part.ok } : {}),
      ...(part.source === 'host' ? { source: 'host' as const } : {}),
    })
  }
  return {
    turnId: turn.turnId,
    role: turn.role,
    startedAtMs: turn.startedAtMs,
    ...(typeof turn.endedAtMs === 'number' ? { endedAtMs: turn.endedAtMs } : {}),
    text: turn.text,
    toolCalls,
    ...(turn.outcome !== undefined && OUTCOMES.has(turn.outcome) ? { outcome: turn.outcome } : {}),
  }
}
