// The TS types and the shared fixtures must describe the same contract. Every fixture in
// protocol/fixtures/ (and protocol/fixtures/variants/) is parsed here, and the union must cover every
// type that has one.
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
  PROTOCOL_VERSION,
  ProtocolError,
  isCommandType,
  isFeatureType,
  parseFixture,
  type InnerCommand,
} from './protocol'
import { buildInnerCommand } from './transportShared'

const FIXTURES = fileURLToPath(new URL('../../../../protocol/fixtures', import.meta.url))
const files = readdirSync(FIXTURES).filter((f) => f.endsWith('.json')).sort()
const read = (file: string): unknown => JSON.parse(readFileSync(join(FIXTURES, file), 'utf8'))
const VARIANTS = join(FIXTURES, 'variants')
const variants = readdirSync(VARIANTS).filter((f) => f.endsWith('.json')).sort()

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
    // README §3.2 and §4.2: 33 commands, 13 events.
    expect(COMMAND_TYPES.length + EVENT_TYPES.length).toBe(files.length + AWAITING_FIXTURE.length)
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
      expect(outer.protocolVersion).toBe(PROTOCOL_VERSION)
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

  for (const file of variants) {
    it(`variants/${file}`, () => {
      const { outer, inner } = parseFixture(JSON.parse(readFileSync(join(VARIANTS, file), 'utf8')))
      // `<type>.<variant>.json`
      expect(file.startsWith(`${inner.type}.`)).toBe(true)
      expect(outer.protocolVersion).toBe(PROTOCOL_VERSION)
    })
  }

  it('accepts the reserved control conversation id', () => {
    const control = files
      .map((f) => parseFixture(read(f)))
      .filter(({ outer }) => outer.conversationId === CONTROL_CONVERSATION_ID)
    expect(control.length).toBeGreaterThan(0)
  })
})

// What the transport puts on the wire is `buildInnerCommand`'s output, so every command fixture must be
// something it can produce: the same keys, in the same order, with nothing added — the app decodes with
// `deny_unknown_fields`, and the fixtures are what both sides are checked against.
describe('buildInnerCommand', () => {
  const COMMON = ['type', 'commandId', 'clientRequestId', 'conversationId', 'generation', 'issuedAtMs', 'expectedRevision']
  const all = [
    ...files.map((file) => read(file)),
    ...variants.map((file) => JSON.parse(readFileSync(join(VARIANTS, file), 'utf8')) as unknown),
  ]
  const commands = all
    .map((doc) => parseFixture(doc).inner)
    .filter((inner): inner is InnerCommand => isCommandType(inner.type))

  it('sees every command type', () => {
    expect(new Set(commands.map((c) => c.type)).size).toBe(COMMAND_TYPES.length)
  })

  for (const inner of commands) {
    it(`reproduces ${inner.type}${'context' in inner || 'workspaceId' in inner ? ` (${Object.keys(inner).filter((k) => !COMMON.includes(k)).join(',')})` : ''}`, () => {
      const record = inner as unknown as Record<string, unknown>
      const fields = Object.fromEntries(Object.entries(record).filter(([key]) => !COMMON.includes(key)))
      const ids: Record<string, string> = { cmd_: inner.commandId, req_: inner.clientRequestId }
      const built = buildInnerCommand(
        (prefix) => ids[prefix]!,
        inner.conversationId,
        inner.type,
        inner.generation,
        inner.expectedRevision,
        fields,
        inner.issuedAtMs,
      )
      expect(JSON.stringify(built)).toBe(JSON.stringify(inner))
    })
  }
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

  // README §3.2, §4.2: what v1 had and v2 removed is an unknown type, not a type this build ignores.
  it.each([
    'conversation.share', 'job.dispatch', 'job.cancel', 'job.list', 'job.get', 'job.log',
    'workspace.git-status', 'workspace.git-diff', 'workspace.git-stages', 'workspace.git-changes',
    'workspace.git-file-diff', 'workspace.git-commit-files', 'workspace.git-log', 'workspace.run-task',
    'workspace.create-branch', 'workspace.propose-file-change', 'workspace.pick-folder',
    'attachment.put-remote', 'trigger.list', 'trigger.poll-now', 'templates.list', 'templates.get',
    'templates.put', 'draft.take', 'browser.register-agreement', 'quick.approve', 'quick.start-issue-work',
  ])('the removed v1 command %s', (type) => {
    const doc = sample()
    doc.inner['type'] = type
    expect(() => parseFixture(doc)).toThrow(ProtocolError)
  })

  it.each([
    'job.progress', 'attachment.shared', 'quick.proposal', 'quick.navigate', 'quick.tool-result', 'quick.decided',
  ])('the removed v1 event %s', (type) => {
    const doc = read('runtime.error.json') as { outer: Record<string, unknown>; inner: Record<string, unknown> }
    doc.inner['type'] = type
    expect(() => parseFixture(doc)).toThrow(ProtocolError)
  })

  it('a non-object', () => {
    expect(() => parseFixture(null)).toThrow(ProtocolError)
    expect(() => parseFixture([])).toThrow(ProtocolError)
  })
})

// README §3.8, §4.5 — the base's test feature's messages (`protocol/fixtures/feature/`), which the app's
// own test decodes with the same feature's table.
describe('feature messages', () => {
  const FEATURE = join(FIXTURES, 'feature')
  const featureFiles = readdirSync(FEATURE).filter((f) => f.endsWith('.json')).sort()
  const readFeature = (file: string): unknown => JSON.parse(readFileSync(join(FEATURE, file), 'utf8'))

  it('has fixtures to read', () => {
    expect(featureFiles.length).toBeGreaterThan(0)
  })

  for (const file of featureFiles) {
    it(`feature/${file} parses with the feature's prefix and not without it`, () => {
      const { outer, inner } = parseFixture(readFeature(file), { featurePrefix: 'board' })
      expect(`${inner.type}.json`).toBe(file)
      expect(inner.conversationId).toBe(outer.conversationId)
      if (outer.direction === 'browser-to-device') expect(typeof (inner as { commandId?: unknown }).commandId).toBe('string')
      else expect(typeof (inner as { seq?: unknown }).seq).toBe('number')
      expect(() => parseFixture(readFeature(file))).toThrow(ProtocolError)
      expect(() => parseFixture(readFeature(file), { featurePrefix: 'cards' })).toThrow(ProtocolError)
    })
  }

  it('a feature command without its commandId, or a feature event without its seq, is refused', () => {
    const command = readFeature('board.card.move.json') as { inner: Record<string, unknown> }
    delete command.inner['commandId']
    expect(() => parseFixture(command, { featurePrefix: 'board' })).toThrow(ProtocolError)
    const event = readFeature('board.card.moved.json') as { inner: Record<string, unknown> }
    delete event.inner['seq']
    expect(() => parseFixture(event, { featurePrefix: 'board' })).toThrow(ProtocolError)
  })

  it('a feature type is <prefix>.<name> and never a base type', () => {
    expect(isFeatureType('board.card.move', 'board')).toBe(true)
    expect(isFeatureType('board.', 'board')).toBe(false)
    expect(isFeatureType('board', 'board')).toBe(false)
    expect(isFeatureType('boards.card', 'board')).toBe(false)
    expect(isFeatureType('board.card.move', undefined)).toBe(false)
    // A label that is a base family does not make the base's names a feature's.
    expect(isFeatureType('conversation.start', 'conversation')).toBe(false)
    expect(isFeatureType('command.completed', 'command')).toBe(false)
  })
})
