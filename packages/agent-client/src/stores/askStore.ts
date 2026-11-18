// One-off jobs for the agent (design §5.4, §6.1 `askStore`).
//
// The issue tracker's `agentAskStore` was the command palette's quick chat, with three roads: the
// server's own model (`/agent/ask`), a loop in the page against the server's run API, and a quick
// chat the relay app ran (`askRelay`, over `quick.*`). The first two went with the server they
// talked to; the third's wire went with protocol v2, which removed `quick.*` (§5.2). What the
// design keeps of "ask" is the one-shot `runners.ask` — the same road `askRelay` would have taken
// to a runner — and that is what this store drives:
//
//   ask       one question on `runners.ask`: `{ text, truncated?, usage? }`; the app picks the
//             runner when none is named
//   askJson   ask + strict JSON + schema check + one retry (`../ask/askJson.ts`)
//   transcript  a conversation's turns over the read routes (`../ask/transcript.ts`)
//
// State is only what a screen shows while a job runs: how many are in flight and the last failure.

import { askJson, type AskJsonResult } from '../ask/askJson'
import type { JsonSchema } from '../ask/schema'
import { transcript as readTranscript, type Transcript } from '../ask/transcript'
import { AgentFeatureUnsupportedError } from '../relay/transportShared'
import type { AskAnswer, RunnerAskArgs } from '../transport/AgentTransport'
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
  /** Absent: the app's role default (`work`, else `chat`, else the session default). */
  runnerId?: string
  model?: string
  attachmentIds?: string[]
  effort?: RunnerAskArgs['effort']
}

export class AskStore extends Store<AskState> {
  constructor(private readonly target: AgentTarget) {
    super({ pending: 0, error: null })
  }

  /** `agent.ask`: one question, its answer. */
  ask(args: AskArgs): Promise<AskAnswer> {
    return this.track(() => this.askOnce(args))
  }

  /**
   * `agent.askJson`: an answer that is JSON valid against `schema`, after at most one retry. With no
   * `runnerId` each attempt goes to the app's role default — name one to pin both to one runner.
   */
  askJson<T>(args: AskArgs & { schema: JsonSchema }): Promise<AskJsonResult<T>> {
    return this.track(() => askJson<T>((prompt) => this.askOnce({ ...args, prompt }), args))
  }

  /**
   * `agent.transcript(conversationId)`: the conversation's turns, newest `maxTurns` (500), over the
   * read routes (`../ask/transcript.ts`). A read, not a job: it is not counted in `pending`.
   */
  async transcript(conversationId: string, options?: { maxTurns?: number }): Promise<Transcript> {
    const transport = this.target.transport()
    if (!transport) throw new AgentTransportUnavailableError()
    return readTranscript((before) => transport.readTurns(conversationId, before), options)
  }

  private async askOnce(args: AskArgs): Promise<AskAnswer> {
    const transport = this.target.transport()
    if (this.target.supports('runnerAsk') === 'unsupported') throw new AgentFeatureUnsupportedError('runnerAsk', 'unsupported')
    if (!transport) throw new AgentTransportUnavailableError()
    return transport.ask({
      prompt: args.prompt,
      ...(args.runnerId ? { runnerId: args.runnerId } : {}),
      ...(args.model ? { model: args.model } : {}),
      ...(args.attachmentIds?.length ? { attachmentIds: args.attachmentIds } : {}),
      ...(args.effort ? { effort: args.effort } : {}),
    })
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
