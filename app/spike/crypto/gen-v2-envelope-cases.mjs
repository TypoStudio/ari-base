#!/usr/bin/env node
// Envelope vectors for protocol v2, made without regenerating v1.
//
// `vectors.json` is the only independent byte check of the envelope and stays byte-identical. Its
// generator (the Rust crate in ./rust) is pinned to protocol version 1. Version 2 changes exactly
// one AAD byte -- `u8(protocolVersion)` -- so this script rebuilds the AAD and nonce from
// protocol/README.md §2.1, first reproduces the eight v1 envelope cases byte for byte (and exits
// non-zero if any differs), then writes the same eight cases with `header.protocolVersion: 2` to
// `vectors-v2.json`. It is a third implementation: Rust and TypeScript agreeing with it is the check.
//
//   AAD   = "SITKRELAY-AAD-v1" || u8(protocolVersion) || lp(deploymentId) || u32(keyGeneration)
//           || lp(senderId) || lp(targetId) || lp(conversationId) || u64(seq) || u64(expiresAtMs)
//           || u32(direction)                      lp = u16 big-endian length || UTF-8 bytes
//   nonce = u32(direction) || u64(seq)            device-to-browser = 1, browser-to-device = 2
//   AES-256-GCM, ciphertext = ct || 16-byte tag, every byte string base64url without padding.
//
// Run:   node app/spike/crypto/gen-v2-envelope-cases.mjs           (writes vectors-v2.json)
//        node app/spike/crypto/gen-v2-envelope-cases.mjs --check   (compares, writes nothing)

import { createCipheriv } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const HERE = dirname(fileURLToPath(import.meta.url))
const V1 = join(HERE, 'vectors.json')
const V2 = join(HERE, 'vectors-v2.json')
const VERSION = 2

const AAD_LABEL = Buffer.from('SITKRELAY-AAD-v1', 'utf8')
const DIRECTION_TAG = { 'device-to-browser': 1, 'browser-to-device': 2 }

const b64 = (bytes) => Buffer.from(bytes).toString('base64url')
const unb64 = (text) => Buffer.from(text, 'base64url')

function u8(n) {
  return Buffer.from([n])
}
function u16(n) {
  const b = Buffer.alloc(2)
  b.writeUInt16BE(n)
  return b
}
function u32(n) {
  const b = Buffer.alloc(4)
  b.writeUInt32BE(n)
  return b
}
function u64(n) {
  const b = Buffer.alloc(8)
  b.writeBigUInt64BE(BigInt(n))
  return b
}
function lp(text) {
  const bytes = Buffer.from(text, 'utf8')
  if (bytes.length > 0xffff) throw new Error('length-prefixed field longer than u16')
  return Buffer.concat([u16(bytes.length), bytes])
}

function directionTag(direction) {
  const tag = DIRECTION_TAG[direction]
  if (tag === undefined) throw new Error(`unknown direction ${direction}`)
  return tag
}

function aad(h) {
  return Buffer.concat([
    AAD_LABEL,
    u8(h.protocolVersion),
    lp(h.deploymentId),
    u32(h.keyGeneration),
    lp(h.senderId),
    lp(h.targetId),
    lp(h.conversationId),
    u64(h.seq),
    u64(h.expiresAtMs),
    u32(directionTag(h.direction)),
  ])
}

function nonce(h) {
  return Buffer.concat([u32(directionTag(h.direction)), u64(h.seq)])
}

function seal(key, h, plaintext) {
  const cipher = createCipheriv('aes-256-gcm', key, nonce(h))
  cipher.setAAD(aad(h))
  const ct = Buffer.concat([cipher.update(plaintext), cipher.final()])
  return Buffer.concat([ct, cipher.getAuthTag()])
}

function expected(c) {
  return {
    aad: b64(aad(c.header)),
    nonce: b64(nonce(c.header)),
    ciphertext: b64(seal(unb64(c.key), c.header, unb64(c.plaintext))),
  }
}

// `seq` above 2^53 is read by JSON.parse as a rounded double, so the v1 file is parsed with every
// `seq` kept as its literal digits. The writer below puts them back as bare digits.
function parseKeepingSeq(text) {
  const marked = text.replace(/"seq":\s*(\d+)/g, '"seq": "__u64__$1"')
  return JSON.parse(marked, (k, v) => (typeof v === 'string' && v.startsWith('__u64__') ? BigInt(v.slice(7)) : v))
}
function stringifyKeepingSeq(value) {
  const text = JSON.stringify(value, (k, v) => (typeof v === 'bigint' ? `__u64__${v}` : v), 2)
  return text.replace(/"__u64__(\d+)"/g, '$1') + '\n'
}

const v1 = parseKeepingSeq(readFileSync(V1, 'utf8'))
if (v1.protocolVersion !== 1) throw new Error(`vectors.json must stay at protocol version 1, got ${v1.protocolVersion}`)

// 1. The v1 cases, reproduced from the README layout. A difference means this script is wrong.
let bad = 0
for (const c of v1.envelopeCases) {
  const got = expected(c)
  for (const field of ['aad', 'nonce', 'ciphertext']) {
    if (got[field] !== c.expected[field]) {
      console.error(`${c.name}: v1 ${field} does not reproduce`)
      bad += 1
    }
  }
}
if (bad) {
  console.error(`FAIL the v1 envelope cases do not reproduce (${bad} field(s)); nothing written`)
  process.exit(1)
}

// 2. The same eight cases under protocol version 2.
const v2 = {
  protocolVersion: VERSION,
  suite: v1.suite,
  generatedBy: 'app/spike/crypto/gen-v2-envelope-cases.mjs (from the envelope cases of vectors.json)',
  note: 'Test material only. Regenerate with `node app/spike/crypto/gen-v2-envelope-cases.mjs`.',
  sessionCases: [],
  envelopeCases: v1.envelopeCases.map((c) => {
    const header = { ...c.header, protocolVersion: VERSION }
    const next = { name: c.name, key: c.key, header, plaintext: c.plaintext }
    return { ...next, expected: expected(next) }
  }),
  signatureCases: [],
  nonceCases: [],
}
const text = stringifyKeepingSeq(v2)

if (process.argv.includes('--check')) {
  let current
  try {
    current = readFileSync(V2, 'utf8')
  } catch (e) {
    console.error(`FAIL ${V2} cannot be read: ${e.message}`)
    process.exit(1)
  }
  if (current !== text) {
    console.error('FAIL vectors-v2.json differs from what this script generates')
    process.exit(1)
  }
  console.log(`OK ${v1.envelopeCases.length} v1 envelope cases reproduce; vectors-v2.json is current`)
} else {
  writeFileSync(V2, text)
  console.log(`wrote ${v2.envelopeCases.length} v2 envelope cases to vectors-v2.json`)
}
