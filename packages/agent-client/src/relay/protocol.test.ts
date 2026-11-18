// The TS types and the shared fixtures must describe the same contract. Every fixture in
// desktop/protocol/fixtures/ is parsed here, and the union must cover every type that has one.
//
// The count is derived rather than written down. It used to be a literal, and a literal is a
// number two changes landing in the same week both have to edit — which is how a real mismatch
// gets fixed by bumping the number instead of by looking at what moved.

import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { describe, expect, it } from 'vitest'
import {
  COMMAND_TYPES,
  CONTROL_CONVERSATION_ID,
  EVENT_TYPES,
  ProtocolError,
  isCommandType,
  parseFixture,
} from './protocol'

const FIXTURES = fileURLToPath(new URL('../../../../protocol/fixtures', import.meta.url))
const files = readdirSync(FIXTURES).filter((f) => f.endsWith('.json')).sort()
const read = (file: string): unknown => JSON.parse(readFileSync(join(FIXTURES, file), 'utf8'))

/**
 * Types this union declares that the shared fixture set does not carry yet.
 *
 * A command can land in the app before its fixture does, because the Rust side and the browser
 * side are written by different changes. Naming it here is the price of that: the entry says which
 * half of the contract is still one-sided and who owes the other half. `check-fixtures.mjs` — the
 * linter both sides run — stays the authority on what the contract actually contains.
 *
 * Empty is the goal. Adding a line is a decision; deleting one is just landing the fixture.
 */
const AWAITING_FIXTURE: readonly string[] = []

/** The documented types, which is the union minus whatever is still waiting for a fixture. */
const DOCUMENTED = [...COMMAND_TYPES, ...EVENT_TYPES].filter(
  (type) => !AWAITING_FIXTURE.includes(type),
)

describe('parseFixture', () => {
  it('covers every documented message type', () => {
    expect(files.length).toBe(DOCUMENTED.length)
  })

  it('waits on nothing the fixture set already carries', () => {
    // An entry that outlived its reason is worse than no list: it hides a type that stopped
    // being covered.
    const named = files.map((f) => f.replace(/\.json$/, ''))
    expect(AWAITING_FIXTURE.filter((type) => named.includes(type))).toEqual([])
  })

  for (const file of files) {
    it(file, () => {
      const { outer, inner } = parseFixture(read(file))
      expect(`${inner.type}.json`).toBe(file)
      expect(outer.protocolVersion).toBe(1)
      expect(inner.conversationId).toBe(outer.conversationId)

      if (isCommandType(inner.type)) {
        expect(outer.direction).toBe('browser-to-device')
        expect(typeof outer.signature).toBe('string')
        expect('commandId' in inner && typeof inner.commandId === 'string').toBe(true)
      } else {
        expect(outer.direction).toBe('device-to-browser')
        expect(outer.signature).toBeUndefined()
        expect('seq' in inner && typeof inner.seq === 'number').toBe(true)
      }
    })
  }

  it('sees every type exactly once across the fixture set', () => {
    const seen = files.map((f) => parseFixture(read(f)).inner.type).sort()
    expect(seen).toEqual([...DOCUMENTED].sort())
  })

  it('accepts the reserved control conversation id', () => {
    const control = files
      .map((f) => parseFixture(read(f)))
      .filter(({ outer }) => outer.conversationId === CONTROL_CONVERSATION_ID)
    expect(control.length).toBeGreaterThan(0)
  })
})

describe('parseFixture rejects', () => {
  const sample = () => read('conversation.prompt.json') as { outer: Record<string, unknown>; inner: Record<string, unknown> }

  it('an unknown inner.type', () => {
    const doc = sample()
    doc.inner['type'] = 'conversation.teleport'
    expect(() => parseFixture(doc)).toThrow(ProtocolError)
  })

  it('a direction that does not match the message kind', () => {
    const doc = sample()
    doc.outer['direction'] = 'device-to-browser'
    expect(() => parseFixture(doc)).toThrow(ProtocolError)
  })

  it('an inner conversationId the server rewrote', () => {
    const doc = sample()
    doc.inner['conversationId'] = 'conv_0000000000000000000000'
    expect(() => parseFixture(doc)).toThrow(ProtocolError)
  })

  it('a missing AAD field', () => {
    const doc = sample()
    delete doc.outer['expiresAtMs']
    expect(() => parseFixture(doc)).toThrow(ProtocolError)
  })

  it('a non-object', () => {
    expect(() => parseFixture(null)).toThrow(ProtocolError)
    expect(() => parseFixture([])).toThrow(ProtocolError)
  })
})
