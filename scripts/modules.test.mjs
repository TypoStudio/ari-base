// node --test scripts/modules.test.mjs — the module resolver's rules and the app feature's name (part of
// `yarn test:scripts`).
import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import { appFeature, featureProblem, fromEnv, normalize, pages, resolve, serverChoices } from './modules.mjs'

const root = join(dirname(fileURLToPath(import.meta.url)), '..')
const brandAt = (fields) => {
  const path = join(mkdtempSync(join(tmpdir(), 'modules-')), 'brand.json')
  writeFileSync(path, JSON.stringify(fields))
  return path
}
const brandWith = (modules) => brandAt(modules === undefined ? {} : { modules })

test('brand.json decides when ARI_MODULES is unset', () => {
  assert.deepEqual(resolve({}, brandWith([])), [])
  assert.deepEqual(resolve({}, brandWith(['standalone', 'servers'])), ['servers', 'standalone'])
  assert.deepEqual(resolve({ ARI_MODULES: '' }, brandWith(['servers'])), ['servers'])
})

test('ARI_MODULES overrides brand.json', () => {
  assert.deepEqual(resolve({ ARI_MODULES: 'all' }, brandWith([])), ['servers', 'standalone'])
  assert.deepEqual(resolve({ ARI_MODULES: 'none' }, brandWith(['servers'])), [])
  assert.deepEqual(resolve({ ARI_MODULES: 'servers' }, brandWith([])), ['servers'])
})

test('localmodel is no longer a module: named anywhere, it is accepted and dropped', () => {
  assert.deepEqual(fromEnv('localmodel'), [])
  assert.deepEqual(resolve({}, brandWith(['localmodel', 'servers'])), ['servers'])
  assert.deepEqual(resolve({ ARI_MODULES: 'localmodel,servers' }, brandWith([])), ['servers'])
})

test('an unknown module, a missing dependency or a malformed list is refused', () => {
  assert.throws(() => fromEnv('jobs'), /unknown module "jobs"/)
  assert.throws(() => fromEnv('standalone'), /"standalone" needs "servers"/)
  assert.throws(() => normalize(['standalone'], 'x'), /needs "servers"/)
  assert.throws(() => resolve({}, brandWith(undefined)), /"modules" is missing/)
  assert.throws(() => resolve({}, brandWith('servers')), /"modules" is missing/)
})

test('brand.json "launch" and "pickerAgent": the feature and the agent entry by default, servers only with the module', () => {
  assert.deepEqual(serverChoices([], brandAt({})), { launch: 'feature', pickerAgent: true })
  assert.deepEqual(serverChoices(['servers'], brandAt({ launch: 'servers', pickerAgent: false })), { launch: 'servers', pickerAgent: false })
  assert.deepEqual(serverChoices(['servers'], brandAt({ launch: 'feature' })), { launch: 'feature', pickerAgent: true })
  assert.throws(() => serverChoices([], brandAt({ launch: 'servers' })), /need the "servers" module/)
  assert.throws(() => serverChoices(['servers'], brandAt({ launch: 'home' })), /"launch": "home" is not/)
  assert.throws(() => serverChoices(['servers'], brandAt({ pickerAgent: 'no' })), /"pickerAgent": "no" is not true or false/)
  // This tree's own brand.json passes with its own modules.
  assert.ok(['feature', 'servers'].includes(serverChoices(resolve({}), join(root, 'brand.json')).launch))
})

test('the pages follow the modules, the app feature\'s (the launch page) first', () => {
  assert.deepEqual(pages([], 'board'), ['board', 'agent', 'settings', 'logs', 'confirm', 'guide', 'chat'])
  assert.deepEqual(pages(['servers', 'standalone'], 'board'), ['board', 'agent', 'settings', 'logs', 'confirm', 'guide', 'chat', 'home', 'standalone'])
  // Without a name, brand.json's.
  assert.deepEqual(pages([]), [appFeature(join(root, 'brand.json')), 'agent', 'settings', 'logs', 'confirm', 'guide', 'chat'])
})

test('the app feature is brand.json "appFeature": a page name that is none of the base\'s', () => {
  assert.equal(appFeature(brandAt({ appFeature: 'tracker' })), 'tracker')
  assert.equal(appFeature(brandAt({ appFeature: 'release-board' })), 'release-board')
  assert.throws(() => appFeature(brandAt({})), /"appFeature": undefined is not a page name/)
  for (const bad of ['', 'Tracker', 'tracker2', 'track_er', '-tracker', 'tracker-', 'a--b', 7]) {
    assert.match(featureProblem(bad), /is not a page name/, String(bad))
  }
  for (const taken of ['agent', 'settings', 'logs', 'confirm', 'guide', 'chat', 'home', 'standalone', 'main', 'servers', 'quit', 'stop-all']) {
    assert.match(featureProblem(taken), /of the base/, taken)
  }
  assert.match(featureProblem('server-x'), /window pattern of the base/)
  assert.match(featureProblem('ext-board'), /window pattern of the base/)
})

// A fork renames its feature with one value: brand.json "appFeature". The generator and the page
// list follow it with no edit to scripts/ or the template (the Rust side, build.rs and the crate's
// check of APP_FEATURE.label, reads the same value).
test('renaming the app feature in brand.json renames its page, dev start page and capability', () => {
  const tree = mkdtempSync(join(tmpdir(), 'feature-rename-'))
  for (const file of ['scripts/modules.mjs', 'scripts/gen-tauri-conf.mjs', 'app/package.json', 'app/src-tauri/tauri.conf.template.json', 'app/src-tauri/tauri.conf.json']) {
    mkdirSync(join(tree, dirname(file)), { recursive: true })
    copyFileSync(join(root, file), join(tree, file))
  }
  const real = JSON.parse(readFileSync(join(root, 'brand.json'), 'utf8'))
  const before = JSON.parse(readFileSync(join(root, 'app/src-tauri/tauri.conf.json'), 'utf8'))
  const renamed = 'probe-feature'
  writeFileSync(join(tree, 'brand.json'), JSON.stringify({ ...real, appFeature: renamed, modules: [], launch: 'feature' }))
  const env = { ...process.env, ARI_MODULES: '' }
  const run = (script, ...args) => execFileSync(process.execPath, [join(tree, script), ...args], { env, encoding: 'utf8' })

  run('scripts/gen-tauri-conf.mjs')
  const conf = JSON.parse(readFileSync(join(tree, 'app/src-tauri/tauri.conf.json'), 'utf8'))
  assert.equal(conf.build.devUrl, `http://localhost:1420/${renamed}.html`)
  const capabilities = conf.app.security.capabilities
  assert.deepEqual(capabilities, before.app.security.capabilities.map((id) => (id === real.appFeature ? renamed : id)))
  assert.ok(capabilities.includes(renamed) && !capabilities.includes(real.appFeature))
  // Nothing else in the generated file moves.
  assert.deepEqual({ ...conf, build: { ...conf.build, devUrl: null }, app: { ...conf.app, security: { ...conf.app.security, capabilities: null } } },
    { ...before, build: { ...before.build, devUrl: null }, app: { ...before.app, security: { ...before.app.security, capabilities: null } } })

  assert.equal(run('scripts/modules.mjs', '--app-feature').trim(), renamed)
  assert.deepEqual(run('scripts/modules.mjs', '--pages').trim().split('\n'), [renamed, 'agent', 'settings', 'logs', 'confirm', 'guide', 'chat'])

  // A name the base has is refused before anything is written.
  writeFileSync(join(tree, 'brand.json'), JSON.stringify({ ...real, appFeature: 'settings', modules: [], launch: 'feature' }))
  const refused = spawnSync(process.execPath, [join(tree, 'scripts/gen-tauri-conf.mjs')], { env, encoding: 'utf8' })
  assert.equal(refused.status, 1)
  assert.match(refused.stderr, /"appFeature": "settings" is a page, window or tray item of the base/)
  assert.equal(JSON.parse(readFileSync(join(tree, 'app/src-tauri/tauri.conf.json'), 'utf8')).build.devUrl, `http://localhost:1420/${renamed}.html`)
})
