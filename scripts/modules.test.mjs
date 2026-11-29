// node --test scripts/modules.test.mjs — the module resolver's rules (part of `yarn test:scripts`).
import assert from 'node:assert/strict'
import { mkdtempSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'
import { fromEnv, normalize, pages, resolve } from './modules.mjs'

const brandWith = (modules) => {
  const path = join(mkdtempSync(join(tmpdir(), 'modules-')), 'brand.json')
  writeFileSync(path, JSON.stringify(modules === undefined ? {} : { modules }))
  return path
}

test('brand.json decides when ARI_MODULES is unset', () => {
  assert.deepEqual(resolve({}, brandWith([])), [])
  assert.deepEqual(resolve({}, brandWith(['standalone', 'servers'])), ['servers', 'standalone'])
  assert.deepEqual(resolve({ ARI_MODULES: '' }, brandWith(['servers'])), ['servers'])
})

test('ARI_MODULES overrides brand.json', () => {
  assert.deepEqual(resolve({ ARI_MODULES: 'all' }, brandWith([])), ['servers', 'standalone', 'localmodel'])
  assert.deepEqual(resolve({ ARI_MODULES: 'none' }, brandWith(['servers'])), [])
  assert.deepEqual(resolve({ ARI_MODULES: 'servers' }, brandWith([])), ['servers'])
})

test('localmodel needs no other module and goes with the others', () => {
  assert.deepEqual(fromEnv('localmodel'), ['localmodel'])
  assert.deepEqual(resolve({}, brandWith(['localmodel', 'servers'])), ['servers', 'localmodel'])
  assert.deepEqual(pages(['localmodel']), pages([]))
})

test('an unknown module, a missing dependency or a malformed list is refused', () => {
  assert.throws(() => fromEnv('jobs'), /unknown module "jobs"/)
  assert.throws(() => fromEnv('standalone'), /"standalone" needs "servers"/)
  assert.throws(() => normalize(['standalone'], 'x'), /needs "servers"/)
  assert.throws(() => resolve({}, brandWith(undefined)), /"modules" is missing/)
  assert.throws(() => resolve({}, brandWith('servers')), /"modules" is missing/)
})

test('the pages follow the modules, the launch page first', () => {
  assert.deepEqual(pages([]), ['notes', 'agent', 'settings', 'logs', 'confirm', 'guide', 'chat'])
  assert.deepEqual(pages(['servers', 'standalone']), ['notes', 'agent', 'settings', 'logs', 'confirm', 'guide', 'chat', 'home', 'standalone'])
})
