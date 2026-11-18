#!/usr/bin/env node
// Fixture linter for the relay protocol v1 contract (RLY-0-4).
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
  // IST-111 — the composer's 사고모드 picker.
  'conversation.set-effort',
  // RLY-3-11 — the two rows of docs/relay-command-map.md that had no command at all.
  'conversation.remove',
  // RLY-4-5 — the 원격 공유 toggle (design §7).
  'conversation.share',
  'workspace.cli-sessions',
  'permission.respond',
  'job.dispatch',
  'job.cancel',
  'draft.take',
  'trigger.list',
  // IST-28 — a browser's hint to list the queue now.
  'trigger.poll-now',
  'workspace.list',
  'workspace.set-defaults',
  'workspace.register-root',
  // IST-6 — the quick chat's 폴더 선택: a dialog on the target computer, a `fld_` id back.
  'workspace.pick-folder',
  'workspace.remove',
  'workspace.git-status',
  'workspace.git-diff',
  'workspace.git-stages',
  'workspace.git-changes',
  'workspace.git-file-diff',
  'workspace.git-commit-files',
  // IST-33 — the commit graph and worktree list behind the Git graph popup.
  'workspace.git-log',
  'attachment.put',
  'attachment.list',
  'attachment.preview',
  'attachment.remove',
  'attachment.pick',
  // RLY-4-6 — a remote browser's upload, which went to the object store rather than into an
  // envelope. The command carries only its shape; the bytes and the name are sealed in S3.
  'attachment.put-remote',
  'capabilities.get',
  // RLY-5-6 — the 진단 read. A control command with no arguments whose answer is nothing but
  // counters (design §9).
  'metrics.get',
  'runners.list',
  'templates.get',
  'templates.put',
  // RLY-3-4 — the 작업 group.
  'workspace.run-task',
  'workspace.create-branch',
  'workspace.propose-file-change',
  'job.list',
  'job.get',
  'job.log',
  // RLY-3-1 — the 러너·설정·템플릿 group.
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
  'templates.list',
  // RLY-3-6 — the 빠른대화 group.
  'quick.approve',
  'quick.start-issue-work',
  // RLY-4-4 — the browser hands over the key its record keys are wrapped to (§3.2, 기록 키 수신자 등록).
  'browser.register-agreement',
]

const EVENT_TYPES = [
  'conversation.snapshot',
  'conversation.delta',
  // RLY-5-66 — a tool call with the arguments it was made with, and what it answered. The result
  // is the one event `share::record_event` leaves off the relayed road.
  'conversation.tool-call',
  'conversation.tool-result',
  'turn.started',
  'turn.ended',
  // RLY-5-3 — the 중단·확인 불가 mark a restart leaves on a turn it cannot account for.
  'turn.unverified',
  'permission.requested',
  'permission.decided',
  'job.progress',
  'command.accepted',
  'command.rejected',
  'command.completed',
  'runtime.error',
  // RLY-3-6 — the 빠른대화 group.
  'quick.proposal',
  'quick.navigate',
  'quick.tool-result',
  // RLY-5-2 — the decision itself, so the tab that did not press the button hears it too.
  'quick.decided',
  // RLY-4-6 — an attachment of a shared conversation is on the server, sealed. Three fields and no
  // name: the name is inside chunk 0, which is ciphertext (design §7.1).
  'attachment.shared',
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
  templateId: 'tpl_',
  draftId: 'dft_',
  // RLY-3-6. `browserTabId`/`targetTabId` are deliberately absent: a tab names itself, the value
  // authorises nothing, and holding it to this shape would be pretending it is an app-issued id.
  proposalId: 'prp_',
  toolCallId: 'tcl_',
}

// prefix + 22 base64url characters (128 bits of randomness).
const ID_BODY = /^[A-Za-z0-9_-]{22}$/

// Envelopes that are not bound to a conversation carry this reserved value instead.
const CONTROL_CONVERSATION = '-'

// RLY-3-11 — the feature table `src/capabilities.rs` writes, linted here because both sides read it
// (`LocalRelayTransport.test.ts` asserts the relay device double against it — defect D-2). It lives
// in a subdirectory for the reason `fixtures/devauth/` does: everything directly under ./fixtures is
// a `{ outer, inner }` envelope example, and this is a capability table.
const CAPABILITIES = join(FIXTURES, 'capabilities', 'capabilities.json')

const SUPPORT_VALUES = ['direct', 'native', 'unsupported']

// IST-115-4 — a second message of a type the top level already has, showing an optional field
// filled in. These are envelopes and get every envelope check, but they live in a subdirectory:
// the top level is one file per type and every reader (both crates, the web test) counts on that.
// A variant is named `<type>.<what it shows>.json` and does not count toward coverage.
const VARIANTS = join(FIXTURES, 'variants')

const errors = []
const fail = (file, msg) => errors.push(`${file}: ${msg}`)

const isPlainObject = (v) => typeof v === 'object' && v !== null && !Array.isArray(v)
const isNonNegativeInt = (v) => Number.isSafeInteger(v) && v >= 0

function checkOrigin(file, value) {
  if (typeof value !== 'string') return fail(file, 'deploymentId must be a string')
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

function checkId(file, where, key, value) {
  const prefix = ID_PREFIXES[key]
  if (!prefix) return
  const values = Array.isArray(value) ? value : [value]
  for (const v of values) {
    if (v === null || v === undefined) continue
    if (key === 'conversationId' && v === CONTROL_CONVERSATION) continue
    if (typeof v !== 'string') return fail(file, `${where}.${key} must be a string id`)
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
    checkId(file, where, key, value)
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

  if (outer.protocolVersion !== 1) fail(file, `outer.protocolVersion must be 1, got ${outer.protocolVersion}`)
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
      if (!('parts' in turn)) return
      if (!Array.isArray(turn.parts)) return fail(file, `inner.turns[${i}].parts must be an array when present`)
      turn.parts.forEach((part, j) => {
        const where = `inner.turns[${i}].parts[${j}]`
        if (part?.kind === 'text') {
          if (typeof part.text !== 'string') fail(file, `${where}.text must be a string`)
        } else if (part?.kind === 'toolCall') {
          if (typeof part.toolUseId !== 'string' || typeof part.name !== 'string' || !('input' in part)) {
            fail(file, `${where} must carry toolUseId, name and input`)
          }
          if ('ok' in part && typeof part.ok !== 'boolean') fail(file, `${where}.ok must be a boolean when present`)
          if ('text' in part || 'result' in part) fail(file, `${where} must not carry the result's text`)
        } else {
          fail(file, `${where}.kind must be "text" or "toolCall"`)
        }
      })
    })
  }

  walkIds(file, 'inner', inner)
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
// The feature table, from its own subdirectory.
try {
  const doc = JSON.parse(readFileSync(CAPABILITIES, 'utf8'))
  if (!isPlainObject(doc)) fail('capabilities/capabilities.json', 'fixture must be an object')
  else checkCapabilities('capabilities/capabilities.json', doc)
} catch (e) {
  errors.push(`capabilities/capabilities.json: ${e.message}`)
}
for (const type of ['conversation.snapshot', 'conversation.delta', 'permission.requested', 'command.rejected']) {
  if (!seenTypes.has(type)) errors.push(`fixtures/: no fixture for event type "${type}"`)
}

if (errors.length) {
  console.error(`FAIL ${errors.length} problem(s):`)
  for (const e of errors) console.error(`  - ${e}`)
  process.exit(1)
}
console.log(`OK ${files.length} fixtures, ${seenTypes.size} message types, ${variants.length} variants`)
