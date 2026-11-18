// One-off jobs for the agent (design §5.4, §6.1 `askStore`).
//
// The issue tracker's `agentAskStore` was the command palette's quick chat, with three roads: the
// server's own model (`/agent/ask`), a loop in the page against the server's run API, and a quick
// chat the relay app ran (`askRelay`, over `quick.*`). The first two went with the server they
// talked to; the third's wire went with protocol v2, which removed `quick.*` (§5.2). What the
// design keeps of "ask" is the one-shot `runners.ask` — the same road `askRelay` would have taken
// to a runner — and that is what this store drives:
//
//   ask       text in, text out, on `runners.ask`
//   askJson   ask + strict JSON + schema check + one retry (`../ask/askJson.ts`)
//   transcript  — a seam, see below
//
// State is only what a screen shows while a job runs: how many are in flight and the last failure.

import { askJson, type AskJsonResult } from '../ask/askJson'
import type { JsonSchema } from '../ask/schema'
import { AgentFeatureUnsupportedError } from '../relay/transportShared'
import type { RunnerAskArgs } from '../transport/AgentTransport'
import { AgentTransportUnavailableError } from '../transport/index'
import type { AgentTarget } from './targetStore'
import { Store } from './store'

export interface AskState {
  /** Jobs in flight. */
  pending: number
  /** The last job's failure, cleared when the next one starts. */
  error: string | null
}

export interface AskArgs {
  prompt: string
  /** Absent: the default runner (see `resolveRunner`). */
  runnerId?: string
  model?: string
  attachmentIds?: string[]
  effort?: RunnerAskArgs['effort']
}

export class AskStore extends Store<AskState> {
  constructor(private readonly target: AgentTarget) {
    super({ pending: 0, error: null })
  }

  /** `agent.ask`: one question, its answer as text. */
  ask(args: AskArgs): Promise<string> {
    return this.track(async () => this.askOnce(args))
  }

  /** `agent.askJson`: an answer that is JSON valid against `schema`, after at most one retry. */
  askJson<T>(args: AskArgs & { schema: JsonSchema }): Promise<AskJsonResult<T>> {
    return this.track(async () => {
      // Resolved once, so a retry asks the same runner the first answer came from.
      const runnerId = args.runnerId ?? (await this.resolveRunner())
      return askJson<T>((prompt) => this.askOnce({ ...args, runnerId, prompt }), args)
    })
  }

  /**
   * `agent.transcript(conversationId)` — SEAM, not built here.
   *
   * TODO(P4 C4): `reduceTranscript` + `transcript(conversationId, { maxTurns })` over the read routes
   * the transport already pages (`readSessionTranscript` / `readOlderTranscript`), answering turns
   * rather than NDJSON (P4 plan §4.3). Left to P4 because that step also adds `source` to tool events
   * and decides what a turn carries; writing the shape now would be guessing at it.
   */
  transcript(_conversationId: string): Promise<never> {
    return Promise.reject(new AgentFeatureUnsupportedError('runnerAsk', 'unsupported'))
  }

  private async askOnce(args: AskArgs): Promise<string> {
    const transport = this.target.transport()
    if (this.target.supports('runnerAsk') === 'unsupported') throw new AgentFeatureUnsupportedError('runnerAsk', 'unsupported')
    if (!transport) throw new AgentTransportUnavailableError()
    return transport.askRunner({
      runnerId: args.runnerId ?? (await this.resolveRunner()),
      prompt: args.prompt,
      ...(args.model ? { model: args.model } : {}),
      ...(args.attachmentIds?.length ? { attachmentIds: args.attachmentIds } : {}),
      ...(args.effort ? { effort: args.effort } : {}),
    })
  }

  /**
   * SEAM — today `runners.ask` needs a runner id. The session default, else the first registered
   * runner. TODO(P4 C1): drop this; the app picks (role `work`, else `chat`, else the default) and
   * answers `runner_required` when it cannot (P4 plan §4.1).
   */
  private async resolveRunner(): Promise<string> {
    const transport = this.target.transport()
    if (!transport) throw new AgentTransportUnavailableError()
    const settings = await transport.getSessionSettings().catch(() => null)
    if (settings?.defaultRunnerId) return settings.defaultRunnerId
    const first = (await transport.listRunners())[0]
    if (!first) throw Object.assign(new Error('runner_required'), { rejectionCode: 'runner_required' })
    return first.id
  }

  private async track<T>(run: () => Promise<T>): Promise<T> {
    this.set({ pending: this.getSnapshot().pending + 1, error: null })
    try {
      return await run()
    } catch (e) {
      this.set({ error: e instanceof Error ? e.message : String(e) })
      throw e
    } finally {
      this.set({ pending: this.getSnapshot().pending - 1 })
    }
  }
}

export function createAskStore(target: AgentTarget): AskStore {
  return new AskStore(target)
}
