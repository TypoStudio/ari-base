#!/usr/bin/env node
// Fixture linter for the agent protocol v2 contract (protocol/README.md).
//
// Every file in ./fixtures is `{ outer, inner }`: the envelope metadata that travels in the
// clear (and is bound as AEAD associated data) plus the plaintext inner message that would
// normally sit inside `outer.ciphertext`. The fixtures are schema examples, not encrypted
// samples, so this script checks shape only -- never cryptography.
//
// Run: node protocol/check-fixtures.mjs

import { readdirSync, readFileSync } from 'node:fs'
import { basename, dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const HERE = dirname(fileURLToPath(import.meta.url))
const FIXTURES = join(HERE, 'fixtures')

// The nine AAD fields, in the byte order of docs/relay-crypto-decision.md.
const AAD_FIELDS = [
  'protocolVersion',
  'deploymentId',
  'keyGeneration',
  'senderId',
  'targetId',
  'conversationId',
  'seq',
  'expiresAtMs',
  'direction',
]

// Carried next to the AAD fields but not part of the AAD itself.
const OUTER_REQUIRED_EXTRA = ['ciphertext']
const OUTER_OPTIONAL_EXTRA = ['signature']

const DIRECTIONS = ['device-to-browser', 'browser-to-device']

const COMMAND_TYPES = [
  'conversation.start',
  'conversation.prompt',
  'conversation.interrupt',
  'conversation.stop',
  'conversation.resume',
  'conversation.set-model',
  'conversation.set-mode',
  'conversation.set-effort',
  'conversation.remove',
  'permission.respond',
  'workspace.list',
  'workspace.set-defaults',
  'workspace.register-root',
  'workspace.remove',
  'workspace.cli-sessions',
  'attachment.put',
  'attachment.list',
  'attachment.preview',
  'attachment.remove',
  'attachment.pick',
  'capabilities.get',
  'metrics.get',
  'runners.list',
  'runners.probe',
  'runners.add',
  'runners.update',
  'runners.remove',
  'runners.test',
  'runners.models',
  'runners.ask',
  'settings.get',
  'settings.put',
  'settings.pick-default-cwd',
]

const EVENT_TYPES = [
  'conversation.snapshot',
  'conversation.delta',
  'conversation.tool-call',
  'conversation.tool-result',
  'turn.started',
  'turn.ended',
  'turn.unverified',
  'permission.requested',
  'permission.decided',
  'command.accepted',
  'command.rejected',
  'command.completed',
  'runtime.error',
]

// Field name -> required id prefix. Plural keys hold arrays of the same id kind.
const ID_PREFIXES = {
  deviceId: 'dev_',
  targetDeviceId: 'dev_',
  browserKeyId: 'brw_',
  pairingId: 'pair_',
  conversationId: 'conv_',
  commandId: 'cmd_',
  clientRequestId: 'req_',
  permissionId: 'perm_',
  permissionIds: 'perm_',
  pendingPermissionIds: 'perm_',
  turnId: 'turn_',
  jobId: 'job_',
  workspaceId: 'wks_',
  attachmentId: 'att_',
  attachmentIds: 'att_',
  runnerId: 'rnr_',
}

// prefix + 22 base64url characters (128 bits of randomness). This is the issuer's rule; a receiver
// accepts 1-64 of the same characters after the prefix (README §1).
const ID_BODY = /^[A-Za-z0-9_-]{22}$/

// Envelopes that are not bound to a conversation carry this reserved value instead.
const CONTROL_CONVERSATION = '-'

// The origin of a screen bundled with the app (README §2.1). Not an http(s) origin, so it is named.
const BUNDLED_ORIGIN = 'app://bundled'

// README §3.2 — the fields of conversation.start and the shapes they must have.
const CONTEXT_KEYS = ['kind', 'id', 'title', 'meta']
const CONTEXT_KIND = /^[A-Za-z0-9_.:-]{1,64}$/
const CONTROL_CHAR = /[\u0000-\u001f\u007f]/
const META_MAX_BYTES = 8 * 1024
const INSTRUCTIONS_MAX_BYTES = 32 * 1024
const WORKSPACE_KEY = /^[A-Za-z0-9][A-Za-z0-9._:/-]{0,127}$/
// Fields v1 had and v2 removed. No inner message may carry one, at any depth.
const REMOVED_FIELDS = ['browserTabId', 'projectPrefix', 'issueCode', 'issueCodes']
const START_REMOVED = ['kind', 'orgId', 'projectId', 'issueCode']

// The feature table `app/src-tauri/src/base/capabilities.rs` writes, linted here because both sides read
// it (`LocalRelayTransport.test.ts` asserts the device double against it). It lives in a subdirectory
// because everything directly under ./fixtures is a `{ outer, inner }` envelope example, and this is a
// capability table.
const CAPABILITIES = join(FIXTURES, 'capabilities', 'capabilities.json')

const SUPPORT_VALUES = ['direct', 'native', 'unsupported']

// IST-115-4 — a second message of a type the top level already has, showing an optional field
// filled in. These are envelopes and get every envelope check, but they live in a subdirectory:
// the top level is one file per type and every reader (both crates, the web test) counts on that.
// A variant is named `<type>.<what it shows>.json` and does not count toward coverage.
const VARIANTS = join(FIXTURES, 'variants')

// README §3.8, §4.5 — a feature's own messages, `<label>.<name>`. The examples belong to the base's made-up
// test feature (`TEST_FEATURE` in app/src-tauri/src/base/feature.rs, label `board`), and sit in their own
// subdirectory because the top level is the base's tables, one file per type. A product's own feature
// messages are checked by that product's own script beside its own fixtures.
const FEATURE_FIXTURES = join(FIXTURES, 'feature')
const FEATURE_PREFIX = 'board'
const FEATURE_COMMAND_TYPES = ['board.card.move', 'board.card.list']
const FEATURE_EVENT_TYPES = ['board.card.moved']

const errors = []
const fail = (file, msg) => errors.push(`${file}: ${msg}`)

const isPlainObject = (v) => typeof v === 'object' && v !== null && !Array.isArray(v)
const isNonNegativeInt = (v) => Number.isSafeInteger(v) && v >= 0

function checkOrigin(file, value) {
  if (typeof value !== 'string') return fail(file, 'deploymentId must be a string')
  if (value === BUNDLED_ORIGIN) return
  let url
  try {
    url = new URL(value)
  } catch {
    return fail(file, `deploymentId is not a URL: ${value}`)
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') {
    return fail(file, `deploymentId must be http(s): ${value}`)
  }
  // An origin has no path, query or fragment. `URL.origin` drops all three, so round-tripping
  // through it rejects "https://host/", "https://host/api" and "https://host?x=1" alike.
  if (url.origin !== value) fail(file, `deploymentId is not a bare origin: ${value}`)
}

// `userTurn`: the id belongs to a turn of role `user`, which is called by the `cmd_` id of the
// prompt that made it (README §1, §4.4) — so its `turnId` may be a `cmd_` id.
function checkId(file, where, key, value, userTurn = false) {
  const named = ID_PREFIXES[key]
  if (!named) return
  const values = Array.isArray(value) ? value : [value]
  for (const v of values) {
    if (v === null || v === undefined) continue
    if (key === 'conversationId' && v === CONTROL_CONVERSATION) continue
    if (typeof v !== 'string') return fail(file, `${where}.${key} must be a string id`)
    const prefix = key === 'turnId' && userTurn && v.startsWith('cmd_') ? 'cmd_' : named
    if (!v.startsWith(prefix)) return fail(file, `${where}.${key} must start with "${prefix}": ${v}`)
    if (!ID_BODY.test(v.slice(prefix.length))) {
      fail(file, `${where}.${key} must be "${prefix}" + 22 base64url chars: ${v}`)
    }
  }
}

// Ids appear at every depth of an inner message (snapshot turns, permission options, ...).
function walkIds(file, where, node) {
  if (Array.isArray(node)) {
    node.forEach((item, i) => walkIds(file, `${where}[${i}]`, item))
    return
  }
  if (!isPlainObject(node)) return
  for (const [key, value] of Object.entries(node)) {
    checkId(file, where, key, value, node.role === 'user')
    walkIds(file, `${where}.${key}`, value)
  }
}

// The feature table fixture: a comment and a `features` object of capability -> support level.
function checkCapabilities(file, doc) {
  if (!isPlainObject(doc.features)) return fail(file, 'capabilities fixture needs a "features" object')
  const keys = Object.keys(doc.features)
  if (!keys.length) return fail(file, 'the feature table is empty')
  for (const key of keys) {
    if (!/^[a-z][A-Za-z]*$/.test(key)) fail(file, `feature "${key}" is not a camelCase name`)
    const value = doc.features[key]
    if (!SUPPORT_VALUES.includes(value)) {
      fail(file, `features.${key} must be one of ${SUPPORT_VALUES.join(', ')}, got ${value}`)
    }
  }
}

function checkOuter(file, outer) {
  if (!isPlainObject(outer)) return fail(file, 'outer must be an object')

  const keys = Object.keys(outer)
  const allowed = new Set([...AAD_FIELDS, ...OUTER_REQUIRED_EXTRA, ...OUTER_OPTIONAL_EXTRA])
  for (const key of [...AAD_FIELDS, ...OUTER_REQUIRED_EXTRA]) {
    if (!(key in outer)) fail(file, `outer is missing "${key}"`)
  }
  for (const key of keys) {
    if (!allowed.has(key)) fail(file, `outer has unknown field "${key}"`)
  }

  if (outer.protocolVersion !== 2) fail(file, `outer.protocolVersion must be 2, got ${outer.protocolVersion}`)
  checkOrigin(file, outer.deploymentId)
  if (!isNonNegativeInt(outer.keyGeneration)) fail(file, 'outer.keyGeneration must be a non-negative integer')
  if (!isNonNegativeInt(outer.seq)) fail(file, 'outer.seq must be a non-negative integer')
  if (!isNonNegativeInt(outer.expiresAtMs)) fail(file, 'outer.expiresAtMs must be a non-negative integer')
  if (!DIRECTIONS.includes(outer.direction)) {
    fail(file, `outer.direction must be one of ${DIRECTIONS.join(', ')}, got ${outer.direction}`)
  }
  checkId(file, 'outer', 'conversationId', outer.conversationId)

  // senderId/targetId are a device id on one side and a browser key id on the other; which is
  // which follows from `direction`.
  const [senderPrefix, targetPrefix] =
    outer.direction === 'device-to-browser' ? ['dev_', 'brw_'] : ['brw_', 'dev_']
  for (const [key, prefix] of [['senderId', senderPrefix], ['targetId', targetPrefix]]) {
    const v = outer[key]
    if (typeof v !== 'string' || !v.startsWith(prefix) || !ID_BODY.test(v.slice(prefix.length))) {
      fail(file, `outer.${key} must be "${prefix}" + 22 base64url chars for direction ${outer.direction}: ${v}`)
    }
  }

  if (typeof outer.ciphertext !== 'string' || !/^[A-Za-z0-9_-]+$/.test(outer.ciphertext)) {
    fail(file, 'outer.ciphertext must be a base64url string')
  }
  if ('signature' in outer && (typeof outer.signature !== 'string' || outer.signature.length !== 86)) {
    // 64 raw bytes (r||s) encode to 86 unpadded base64url characters.
    fail(file, 'outer.signature must be 86 base64url chars (64-byte r||s)')
  }
}

function checkInner(file, outer, inner, variant = false) {
  if (!isPlainObject(inner)) return fail(file, 'inner must be an object')

  const type = inner.type
  const isCommand = COMMAND_TYPES.includes(type)
  const isEvent = EVENT_TYPES.includes(type)
  if (!isCommand && !isEvent) return fail(file, `inner.type "${type}" is not a documented message type`)

  if (variant) {
    const name = basename(file)
    if (!name.startsWith(`${type}.`) || name === `${type}.json`) {
      fail(file, `variant file name must be ${type}.<variant>.json`)
    }
  } else if (file !== `${type}.json`) fail(file, `file name must match inner.type (${type}.json)`)

  // The inner copy of the routing fields is what the receiver compares the envelope against
  // after decrypting; a server that rewrote the outer fields is caught here.
  if (inner.conversationId !== outer.conversationId) {
    fail(file, 'inner.conversationId must equal outer.conversationId')
  }
  if (!isNonNegativeInt(inner.generation)) fail(file, 'inner.generation must be a non-negative integer')

  if (isCommand) {
    if (outer.direction !== 'browser-to-device') fail(file, 'commands must be browser-to-device')
    if (!('signature' in outer)) fail(file, 'commands must carry outer.signature')
    for (const key of ['commandId', 'clientRequestId', 'issuedAtMs', 'expectedRevision']) {
      if (!(key in inner)) fail(file, `command is missing "${key}"`)
    }
    if (!isNonNegativeInt(inner.issuedAtMs)) fail(file, 'inner.issuedAtMs must be a non-negative integer')
    if (inner.expectedRevision !== null && !isNonNegativeInt(inner.expectedRevision)) {
      fail(file, 'inner.expectedRevision must be null or a non-negative integer')
    }
  }

  if (isEvent) {
    if (outer.direction !== 'device-to-browser') fail(file, 'events must be device-to-browser')
    if ('signature' in outer) fail(file, 'events must not carry outer.signature')
    if (!isNonNegativeInt(inner.seq)) fail(file, 'inner.seq must be a non-negative integer')
    if (!isNonNegativeInt(inner.emittedAtMs)) fail(file, 'inner.emittedAtMs must be a non-negative integer')
  }

  // IST-26 — the history cursor is the (generation, seq) pair of §4.3, never a bare seq.
  if (type === 'conversation.snapshot' && 'historyBefore' in inner) {
    const cursor = inner.historyBefore
    if (!isPlainObject(cursor) || !isNonNegativeInt(cursor.generation) || !isNonNegativeInt(cursor.seq)) {
      fail(file, 'inner.historyBefore must be { generation, seq } of non-negative integers when present')
    }
  }

  // IST-37 — a turn's pieces in order: text, or a tool call that never carries its result's text.
  if (type === 'conversation.snapshot') {
    ;(inner.turns || []).forEach((turn, i) => {
      // P4 — the turn's `turn.ended.outcome`, absent while it runs.
      if ('outcome' in turn) {
        if (!TURN_OUTCOMES.includes(turn.outcome)) fail(file, `inner.turns[${i}].outcome must be one of ${TURN_OUTCOMES.join(', ')}`)
        if (turn.endedAtMs === null) fail(file, `inner.turns[${i}] carries an outcome while it runs`)
      }
      if (!('parts' in turn)) return
      if (!Array.isArray(turn.parts)) return fail(file, `inner.turns[${i}].parts must be an array when present`)
      turn.parts.forEach((part, j) => {
        const where = `inner.turns[${i}].parts[${j}]`
        if (part?.kind === 'text') {
          if (typeof part.text !== 'string') fail(file, `${where}.text must be a string`)
          checkParent(file, where, part)
        } else if (part?.kind === 'toolCall') {
          if (typeof part.toolUseId !== 'string' || typeof part.name !== 'string' || !('input' in part)) {
            fail(file, `${where} must carry toolUseId, name and input`)
          }
          if ('ok' in part && typeof part.ok !== 'boolean') fail(file, `${where}.ok must be a boolean when present`)
          if ('text' in part || 'result' in part) fail(file, `${where} must not carry the result's text`)
          if ('source' in part && part.source !== 'host') fail(file, `${where}.source is "host" when present, got ${part.source}`)
          checkSubagent(file, where, part)
        } else {
          fail(file, `${where}.kind must be "text" or "toolCall"`)
        }
      })
    })
  }

  // P4 (plan §6) — a host tool's call says so; nothing else is a source.
  if (type === 'conversation.tool-call' && 'source' in inner && inner.source !== 'host') {
    fail(file, `conversation.tool-call.source is "host" when present, got ${inner.source}`)
  }
  // Sub-agents — a launcher says `subagent: true`, and what a sub-agent did names its launcher.
  if (type === 'conversation.tool-call') checkSubagent(file, 'inner', inner)
  if (type === 'conversation.delta') checkParent(file, 'inner', inner)
  // P4 (plan §6) — turn.ended.usage carries only the documented keys, every one optional.
  if (type === 'turn.ended' && 'usage' in inner) {
    if (!isPlainObject(inner.usage)) fail(file, 'turn.ended.usage must be an object when present')
    else {
      for (const [key, value] of Object.entries(inner.usage)) {
        if (!USAGE_KEYS.includes(key)) fail(file, `turn.ended.usage has unknown key "${key}"`)
        else if (key === 'costUsd' ? !(typeof value === 'number' && value >= 0) : !isNonNegativeInt(value)) {
          fail(file, `turn.ended.usage.${key} must be a non-negative number`)
        }
      }
    }
  }
  if (type === 'conversation.start') checkStart(file, inner)
  if (type === 'conversation.snapshot') {
    for (const key of START_REMOVED) if (key in inner) fail(file, `conversation.snapshot must not carry "${key}" (v1)`)
    if ('context' in inner) checkContext(file, inner.context)
  }
  if (type === 'workspace.register-root') {
    const keys = Object.keys(inner).filter((k) => !COMMON_COMMAND_KEYS.includes(k))
    if (keys.join(',') !== 'key') fail(file, `workspace.register-root carries { key } only, got ${keys.join(', ')}`)
    if (typeof inner.key !== 'string' || !WORKSPACE_KEY.test(inner.key)) {
      fail(file, `workspace.register-root.key must match ${WORKSPACE_KEY}: ${inner.key}`)
    }
  }
  walkRemoved(file, 'inner', inner)
  walkIds(file, 'inner', inner)
}

const TURN_OUTCOMES = ['completed', 'interrupted', 'failed', 'unknown']

const USAGE_KEYS = [
  'contextTokens', 'contextWindow', 'inputTokens', 'outputTokens', 'cacheReadTokens', 'cacheWriteTokens', 'costUsd',
]

const COMMON_COMMAND_KEYS = [
  'type', 'commandId', 'clientRequestId', 'conversationId', 'generation', 'issuedAtMs', 'expectedRevision',
]

function walkRemoved(file, where, node) {
  if (Array.isArray(node)) return node.forEach((item, i) => walkRemoved(file, `${where}[${i}]`, item))
  if (!isPlainObject(node)) return
  for (const [key, value] of Object.entries(node)) {
    if (REMOVED_FIELDS.includes(key)) fail(file, `${where}.${key} was removed in v2`)
    walkRemoved(file, `${where}.${key}`, value)
  }
}

// A sub-agent's work names the call that started it: `parentToolUseId`, a non-empty string when
// present (README §4.2, "Sub-agents").
function checkParent(file, where, value) {
  if ('parentToolUseId' in value && !(typeof value.parentToolUseId === 'string' && value.parentToolUseId.length > 0)) {
    fail(file, `${where}.parentToolUseId must be a non-empty string when present`)
  }
}

// A call that starts a sub-agent says `subagent: true` (absent when false) and carries its label and
// task in `input`.
function checkSubagent(file, where, call) {
  checkParent(file, where, call)
  if (!('subagent' in call)) return
  if (call.subagent !== true) return fail(file, `${where}.subagent is true when present, got ${call.subagent}`)
  if (typeof call.input?.description !== 'string' || typeof call.input?.prompt !== 'string') {
    fail(file, `${where} starts a sub-agent, so its input carries description and prompt`)
  }
}

function checkStart(file, inner) {
  for (const key of START_REMOVED) if (key in inner) fail(file, `conversation.start must not carry "${key}" (v1)`)
  for (const key of ['runnerId', 'model', 'mode']) {
    if (typeof inner[key] !== 'string') fail(file, `conversation.start.${key} must be a string`)
  }
  if ('workspaceId' in inner && (typeof inner.workspaceId !== 'string' || inner.workspaceId === '')) {
    fail(file, 'conversation.start.workspaceId is absent or a wks_ id, never empty')
  }
  if ('context' in inner) checkContext(file, inner.context)
  if ('instructions' in inner) {
    if (typeof inner.instructions !== 'string') fail(file, 'conversation.start.instructions must be a string')
    else if (Buffer.byteLength(inner.instructions, 'utf8') > INSTRUCTIONS_MAX_BYTES) {
      fail(file, 'conversation.start.instructions is longer than 32 KiB')
    }
  }
}

function checkContext(file, context) {
  if (!isPlainObject(context)) return fail(file, 'context must be an object')
  for (const key of Object.keys(context)) {
    if (!CONTEXT_KEYS.includes(key)) fail(file, `context has unknown key "${key}"`)
  }
  if (typeof context.kind !== 'string' || !CONTEXT_KIND.test(context.kind)) {
    fail(file, `context.kind must match ${CONTEXT_KIND}: ${context.kind}`)
  }
  if (typeof context.id !== 'string' || context.id.length < 1 || [...context.id].length > 256 || CONTROL_CHAR.test(context.id)) {
    fail(file, 'context.id must be 1-256 characters with no control character')
  }
  if ('title' in context && (typeof context.title !== 'string' || [...context.title].length > 512 || CONTROL_CHAR.test(context.title))) {
    fail(file, 'context.title must be at most 512 characters with no control character')
  }
  if ('meta' in context) {
    if (!isPlainObject(context.meta)) fail(file, 'context.meta must be a JSON object')
    else if (Buffer.byteLength(JSON.stringify(context.meta), 'utf8') > META_MAX_BYTES) fail(file, 'context.meta is larger than 8 KiB')
  }
}

const files = readdirSync(FIXTURES).filter((f) => f.endsWith('.json')).sort()
if (files.length < 12) {
  errors.push(`fixtures/: expected at least 12 fixtures, found ${files.length}`)
}

// One `{ outer, inner }` fixture; answers its inner type, or undefined when it could not be read.
function checkEnvelopeFixture(file, path, variant = false) {
  let doc
  try {
    doc = JSON.parse(readFileSync(path, 'utf8'))
  } catch (e) {
    fail(file, `invalid JSON: ${e.message}`)
    return undefined
  }
  if (!isPlainObject(doc) || Object.keys(doc).sort().join(',') !== 'inner,outer') {
    fail(file, 'fixture must be exactly { "outer": {...}, "inner": {...} }')
    return undefined
  }
  checkOuter(file, doc.outer)
  checkInner(file, doc.outer, doc.inner, variant)
  return isPlainObject(doc.inner) ? doc.inner.type : undefined
}

const seenTypes = new Set()
for (const file of files) {
  const type = checkEnvelopeFixture(file, join(FIXTURES, file))
  if (type !== undefined) seenTypes.add(type)
}
const variants = readdirSync(VARIANTS).filter((f) => f.endsWith('.json')).sort()
for (const file of variants) {
  checkEnvelopeFixture(`variants/${file}`, join(VARIANTS, file), true)
}

for (const type of COMMAND_TYPES) {
  if (!seenTypes.has(type)) errors.push(`fixtures/: no fixture for command type "${type}"`)
}

// One feature message: the envelope checks, then the common fields its direction calls for. The base's
// field rules (context, register-root…) are about the base's types and do not apply.
function checkFeatureFixture(file, path) {
  let doc
  try {
    doc = JSON.parse(readFileSync(path, 'utf8'))
  } catch (e) {
    return fail(file, `invalid JSON: ${e.message}`)
  }
  if (!isPlainObject(doc) || Object.keys(doc).sort().join(',') !== 'inner,outer') {
    return fail(file, 'fixture must be exactly { "outer": {...}, "inner": {...} }')
  }
  const { outer, inner } = doc
  checkOuter(file, outer)
  if (!isPlainObject(inner)) return fail(file, 'inner must be an object')
  const type = inner.type
  if (typeof type !== 'string' || !type.startsWith(`${FEATURE_PREFIX}.`) || type.length <= FEATURE_PREFIX.length + 1) {
    return fail(file, `inner.type must be "${FEATURE_PREFIX}.<name>": ${type}`)
  }
  if (COMMAND_TYPES.includes(type) || EVENT_TYPES.includes(type)) fail(file, `${type} is a base type, not a feature's`)
  const isCommand = FEATURE_COMMAND_TYPES.includes(type)
  if (!isCommand && !FEATURE_EVENT_TYPES.includes(type)) return fail(file, `inner.type "${type}" is not a listed feature type`)
  if (basename(file) !== `${type}.json`) fail(file, `file name must match inner.type (${type}.json)`)
  if (inner.conversationId !== outer.conversationId) fail(file, 'inner.conversationId must equal outer.conversationId')
  if (!isNonNegativeInt(inner.generation)) fail(file, 'inner.generation must be a non-negative integer')
  if (isCommand) {
    if (outer.direction !== 'browser-to-device') fail(file, 'commands must be browser-to-device')
    if (!('signature' in outer)) fail(file, 'commands must carry outer.signature')
    for (const key of COMMON_COMMAND_KEYS) if (!(key in inner)) fail(file, `command is missing "${key}"`)
    if (inner.expectedRevision !== null && !isNonNegativeInt(inner.expectedRevision)) {
      fail(file, 'inner.expectedRevision must be null or a non-negative integer')
    }
  } else {
    if (outer.direction !== 'device-to-browser') fail(file, 'events must be device-to-browser')
    if ('signature' in outer) fail(file, 'events must not carry outer.signature')
    // §4.5 — a feature event is recorded in a conversation that has a row, never in the control envelope.
    if (inner.conversationId === CONTROL_CONVERSATION) fail(file, 'a feature event belongs to a conversation, not to "-"')
    if (!isNonNegativeInt(inner.seq)) fail(file, 'inner.seq must be a non-negative integer')
    if (!isNonNegativeInt(inner.emittedAtMs)) fail(file, 'inner.emittedAtMs must be a non-negative integer')
  }
  walkRemoved(file, 'inner', inner)
  walkIds(file, 'inner', inner)
  return type
}

const featureFiles = readdirSync(FEATURE_FIXTURES).filter((f) => f.endsWith('.json')).sort()
const featureTypes = new Set(featureFiles.map((f) => checkFeatureFixture(`feature/${f}`, join(FEATURE_FIXTURES, f))))
for (const type of [...FEATURE_COMMAND_TYPES, ...FEATURE_EVENT_TYPES]) {
  if (!featureTypes.has(type)) errors.push(`fixtures/feature/: no fixture for "${type}"`)
}
// README §4.5 — what `/events` makes of one record: the base's events only for a page that did not name the
// feature, the feature's too for one that did, and a cursor past the last event read either way.
const FEATURE_PAGES = join(FEATURE_FIXTURES, 'pages')
const pageFiles = readdirSync(FEATURE_PAGES).filter((f) => f.endsWith('.json')).sort()
for (const f of pageFiles) {
  const file = `feature/pages/${f}`
  let doc
  try {
    doc = JSON.parse(readFileSync(join(FEATURE_PAGES, f), 'utf8'))
  } catch (e) {
    fail(file, `invalid JSON: ${e.message}`)
    continue
  }
  if (!isPlainObject(doc) || Object.keys(doc).sort().join(',') !== 'after,generation,label,log,optedIn,plain') {
    fail(file, 'must be exactly { label, after, generation, log, plain, optedIn }')
    continue
  }
  if (doc.label !== FEATURE_PREFIX) fail(file, `label must be "${FEATURE_PREFIX}"`)
  if (!Array.isArray(doc.log) || doc.log.length === 0) {
    fail(file, 'log must be a non-empty list of events')
    continue
  }
  for (const event of doc.log) {
    if (!EVENT_TYPES.includes(event.type) && !FEATURE_EVENT_TYPES.includes(event.type)) fail(file, `log has unknown type "${event.type}"`)
    if (event.generation !== doc.generation) fail(file, `log event ${event.seq} is not of generation ${doc.generation}`)
  }
  const cursor = doc.log[doc.log.length - 1].seq
  const expect = (name, shown) => {
    const page = doc[name]
    const want = { events: doc.log.filter((e) => shown(e.type)), cursor, generation: doc.generation }
    if (JSON.stringify(page) !== JSON.stringify(want)) fail(file, `${name} is not the log as §4.5 pages it`)
  }
  expect('plain', (type) => EVENT_TYPES.includes(type))
  expect('optedIn', (type) => EVENT_TYPES.includes(type) || type.startsWith(`${doc.label}.`))
  if (!doc.log.some((e) => FEATURE_EVENT_TYPES.includes(e.type))) fail(file, 'log must hold a feature event')
}

// The feature table, from its own subdirectory.
try {
  const doc = JSON.parse(readFileSync(CAPABILITIES, 'utf8'))
  if (!isPlainObject(doc)) fail('capabilities/capabilities.json', 'fixture must be an object')
  else checkCapabilities('capabilities/capabilities.json', doc)
} catch (e) {
  errors.push(`capabilities/capabilities.json: ${e.message}`)
}
for (const type of EVENT_TYPES) {
  if (!seenTypes.has(type)) errors.push(`fixtures/: no fixture for event type "${type}"`)
}

if (errors.length) {
  console.error(`FAIL ${errors.length} problem(s):`)
  for (const e of errors) console.error(`  - ${e}`)
  process.exit(1)
}
console.log(`OK ${files.length} fixtures, ${seenTypes.size} message types, ${variants.length} variants, ${featureFiles.length} feature fixtures, ${pageFiles.length} feature pages`)
