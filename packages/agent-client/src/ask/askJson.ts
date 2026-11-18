// `agent.askJson` — a one-off question whose answer must be JSON valid against a schema
// (design §5.4, P4 plan §4.2). Client-side only: it is `agent.ask` (`runners.ask`) twice at most.
//
//   1. the schema must be inside the subset (`schema.ts`), or nothing is sent;
//   2. the prompt goes out with a fixed instruction block and the schema;
//   3. the answer is read strictly — one JSON value, or exactly one fenced block that is the whole
//      answer. JSON is never searched for inside prose: a model that wraps its answer in a story has
//      not answered in JSON;
//   4. on a parse or validation failure, ONE retry, quoting the rejected answer and the error;
//      a second failure rejects with `AskJsonError('invalid')`;
//   5. a transport error is not retried — it is not the model's mistake to correct.

import type { TurnUsage } from '../relay/protocol'
import type { AskAnswer } from '../transport/AgentTransport'
import { schemaProblem, validate, type JsonSchema } from './schema'

export class AskJsonError extends Error {
  constructor(
    /** `schema`: the schema is outside the subset. `invalid`: two answers, neither valid. */
    readonly kind: 'schema' | 'invalid',
    /** What was wrong — one entry per attempt for `invalid`. */
    readonly errors: string[],
    /** The last answer as it came, for `invalid`. */
    readonly raw = '',
  ) {
    super(`askJson ${kind}: ${errors.join('; ')}`)
    this.name = 'AskJsonError'
  }
}

export interface AskJsonResult<T> {
  value: T
  /** 1, or 2 when the first answer was rejected. */
  attempts: 1 | 2
  /** Both attempts' token counts and cost added up; absent when neither reported any. */
  usage?: TurnUsage
}

const RAW_QUOTE_BYTES = 4096
const ERROR_QUOTE_CHARS = 500

/** The instruction appended to the prompt. Fixed text: a page chooses the question, not the frame. */
export function jsonInstruction(schema: JsonSchema): string {
  return [
    '',
    'Answer with JSON only: one JSON value that matches this JSON Schema, with no text before or after it.',
    JSON.stringify(schema),
  ].join('\n')
}

/** The second prompt, after an answer that was not valid. */
export function retryPrompt(prompt: string, schema: JsonSchema, rejected: string, error: string): string {
  return [
    prompt,
    jsonInstruction(schema),
    '',
    'Your previous answer was rejected.',
    `Answer: ${cutBytes(rejected, RAW_QUOTE_BYTES)}`,
    `Error: ${error.slice(0, ERROR_QUOTE_CHARS)}`,
    'Answer again with JSON only.',
  ].join('\n')
}

/**
 * The answer as JSON, or the reason it is not. Only the whole trimmed answer, or one fenced block
 * that is the whole answer (```json … ``` or ``` … ```), is read.
 */
export function parseAnswer(answer: string): { ok: true; value: unknown } | { ok: false; error: string } {
  const trimmed = answer.trim()
  // An opening fence with an optional language tag (and stray spaces), CRLF or LF, and a closing
  // fence that ends the answer. The body is whatever lies between: if it parses, it is the answer —
  // a ``` inside a JSON string value is just text.
  const fenced = /^```[a-zA-Z]*[ \t]*\r?\n([\s\S]*?)\r?\n?```$/.exec(trimmed)
  const body = fenced ? fenced[1]!.trim() : trimmed
  try {
    return { ok: true, value: JSON.parse(body) }
  } catch {
    if (fenced && body.includes('```')) return { ok: false, error: 'the answer must be one JSON value, not several blocks' }
    return { ok: false, error: 'the answer is not JSON' }
  }
}

/**
 * Asks with `ask` until the answer is valid JSON for `schema`, at most twice. Throws `AskJsonError`
 * for a schema outside the subset or two invalid answers; whatever `ask` throws is passed through
 * untouched.
 */
export async function askJson<T>(
  ask: (prompt: string) => Promise<AskAnswer>,
  args: { prompt: string; schema: JsonSchema },
): Promise<AskJsonResult<T>> {
  const problem = schemaProblem(args.schema)
  if (problem) throw new AskJsonError('schema', [problem])

  const errors: string[] = []
  let usage: TurnUsage | undefined
  let prompt = args.prompt + jsonInstruction(args.schema)
  for (const attempt of [1, 2] as const) {
    const answer = await ask(prompt)
    usage = addUsage(usage, answer.usage)
    const parsed = parseAnswer(answer.text)
    const error = parsed.ok ? validate(args.schema, parsed.value) : parsed.error
    if (parsed.ok && !error) return { value: parsed.value as T, attempts: attempt, ...(usage ? { usage } : {}) }
    errors.push(error!)
    if (attempt === 2) throw new AskJsonError('invalid', errors, answer.text)
    prompt = retryPrompt(args.prompt, args.schema, answer.text, error!)
  }
  throw new Error('unreachable')
}

/** What one job spent: the per-request counts added up. Context size is not a per-request count. */
const SPENT = ['inputTokens', 'outputTokens', 'cacheReadTokens', 'cacheWriteTokens', 'costUsd'] as const

function addUsage(total: TurnUsage | undefined, more: TurnUsage | undefined): TurnUsage | undefined {
  if (!more) return total
  const sum: TurnUsage = { ...total }
  for (const key of SPENT) if (more[key] !== undefined) sum[key] = (sum[key] ?? 0) + more[key]
  return Object.keys(sum).length ? sum : total
}

function cutBytes(text: string, max: number): string {
  const bytes = new TextEncoder().encode(text)
  if (bytes.length <= max) return text
  // Cut on a character boundary: a decoder given half a character answers U+FFFD.
  return new TextDecoder().decode(bytes.slice(0, max)).replace(/�$/, '')
}
