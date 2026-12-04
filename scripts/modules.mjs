#!/usr/bin/env node
// The optional modules this build carries (design §3, §10 Q8): `brand.json` `modules`, unless the
// `ARI_MODULES` environment variable names another set (`all`, `none`, or a comma list) — that is how
// the "all modules on" configuration is built and tested without editing brand.json.
//
// One resolver for every consumer: the Vite config (pages and `__MODULES__`), the UI bundle and release
// scripts, `scripts/verify.sh` (the `--features` it passes to cargo), and `app/src-tauri/build.rs`, which
// repeats these rules in Rust and refuses a build whose Cargo features differ.
//
//   node scripts/modules.mjs              → `servers,standalone` (comma list, empty for none)
//   node scripts/modules.mjs --features   → the cargo argument (`--features servers,standalone`, or nothing)
//   node scripts/modules.mjs --json       → `["servers","standalone"]`
//   node scripts/modules.mjs --pages      → the bundled pages this build has, one per line
//   node scripts/modules.mjs --app-feature → the app feature's name (brand.json `appFeature`)
//
// The app feature's name — its window label, its page `<name>.html` and its capability file
// `capabilities/<name>.json` — is brand.json `appFeature`: a fork renames its feature there, and every
// consumer here, `scripts/gen-tauri-conf.mjs` and `app/src-tauri/build.rs` follow.
import { readFileSync, realpathSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

/** Every module, in dependency order, with the modules it needs. */
export const MODULES = { servers: [], standalone: ['servers'] }
/**
 * Former modules, now in every build: still accepted where a module is named (brand.json, ARI_MODULES)
 * and dropped there. `app/src-tauri/build.rs` `RETIRED` holds the same list.
 */
export const RETIRED = ['localmodel']
/** The base's pages: always built, after the app feature's page (the window a launch opens). */
export const BASE_PAGES = ['agent', 'settings', 'logs', 'confirm', 'guide', 'chat']
/** The pages a module adds. */
export const MODULE_PAGES = { servers: ['home'], standalone: ['standalone'] }
/**
 * Names the app feature cannot take: the base's pages and windows, every module's (a fork may turn
 * one on), and the tray's item ids, which the tray tells apart from the feature's by value. The
 * crate's test of `AppFeature.label` (`base/feature.rs`) holds the same rule.
 */
const TAKEN = [
  ...BASE_PAGES, ...Object.values(MODULE_PAGES).flat(), 'main', 'server', 'servers', 'ext',
  'open-window', 'jobs-running', 'stop-all', 'update-check', 'quit', 'version', 'protected-store',
]

const root = join(dirname(fileURLToPath(import.meta.url)), '..')

/** Checks a module list and puts it in canonical order. Throws on an unknown name or a missing dependency. */
export function normalize(list, from) {
  list = list.filter((name) => !RETIRED.includes(name))
  for (const name of list) {
    if (!Object.hasOwn(MODULES, name)) throw new Error(`${from}: unknown module "${name}" (known: ${Object.keys(MODULES).join(', ')})`)
    for (const need of MODULES[name]) {
      if (!list.includes(need)) throw new Error(`${from}: module "${name}" needs "${need}"`)
    }
  }
  return Object.keys(MODULES).filter((name) => list.includes(name))
}

/** The modules from an `ARI_MODULES` value, or `null` when it is unset or empty. */
export function fromEnv(value) {
  if (value === undefined || value.trim() === '') return null
  const v = value.trim()
  if (v === 'all') return Object.keys(MODULES)
  if (v === 'none') return []
  return normalize(v.split(',').map((s) => s.trim()).filter(Boolean), 'ARI_MODULES')
}

/** The modules of this build: `ARI_MODULES`, else `brand.json` `modules`. */
export function resolve(env = process.env, brandPath = join(root, 'brand.json')) {
  const over = fromEnv(env.ARI_MODULES)
  if (over) return over
  const brand = JSON.parse(readFileSync(brandPath, 'utf8'))
  if (!Array.isArray(brand.modules) || !brand.modules.every((m) => typeof m === 'string')) {
    throw new Error('brand.json: "modules" is missing or not a list of names')
  }
  return normalize(brand.modules, 'brand.json "modules"')
}

/** Why `name` cannot be the app feature's name, or `null`: lowercase letters and inner hyphens only
 *  (`<name>-2` … are its further windows), and none of the base's. */
export function featureProblem(name) {
  if (typeof name !== 'string' || !/^[a-z]+(-[a-z]+)*$/.test(name)) return `${JSON.stringify(name)} is not a page name (lowercase letters and inner hyphens)`
  if (TAKEN.includes(name)) return `"${name}" is a page, window or tray item of the base`
  if (name.startsWith('server-') || name.startsWith('ext-')) return `"${name}" falls in a window pattern of the base`
  return null
}

/** The app feature's name: brand.json `appFeature`. Throws when it is missing or cannot be one. */
export function appFeature(brandPath = join(root, 'brand.json')) {
  const name = JSON.parse(readFileSync(brandPath, 'utf8')).appFeature
  const problem = featureProblem(name)
  if (problem) throw new Error(`brand.json "appFeature": ${problem}`)
  return name
}

/**
 * The product's choices about the server windows, from brand.json (both keys optional):
 * - `launch`: what opening the app opens — `"feature"` (the app feature's window; the default) or
 *   `"servers"` (the server windows: the saved session, or the picker), which needs the `servers`
 *   module. `app/src-tauri/build.rs` holds the crate to the same rule.
 * - `pickerAgent`: whether the server picker offers the agent's conversations (its "Talk to your
 *   agent" entry and its Agent tab) — `true` by default.
 * Throws on a malformed value, and on `launch: "servers"` without the module.
 */
export function serverChoices(modules, brandPath = join(root, 'brand.json')) {
  const brand = JSON.parse(readFileSync(brandPath, 'utf8'))
  const launch = brand.launch ?? 'feature'
  if (launch !== 'feature' && launch !== 'servers') throw new Error(`brand.json "launch": ${JSON.stringify(brand.launch)} is not "feature" or "servers"`)
  if (launch === 'servers' && !modules.includes('servers'))
    throw new Error('brand.json "launch": "servers" opens the server windows, which need the "servers" module (brand.json "modules", or ARI_MODULES)')
  const pickerAgent = brand.pickerAgent ?? true
  if (typeof pickerAgent !== 'boolean') throw new Error(`brand.json "pickerAgent": ${JSON.stringify(brand.pickerAgent)} is not true or false`)
  return { launch, pickerAgent }
}

/** The bundled pages a build with `modules` has, the app feature's (the launch page) first. */
export function pages(modules, feature = appFeature()) {
  return [feature, ...BASE_PAGES, ...modules.flatMap((m) => MODULE_PAGES[m])]
}

// Node runs the real file behind a symlinked path (/tmp, /var on macOS); compare the real paths.
if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const modules = resolve()
    serverChoices(modules)
    const flag = process.argv[2]
    if (flag === '--features') console.log(modules.length ? `--features ${modules.join(',')}` : '')
    else if (flag === '--json') console.log(JSON.stringify(modules))
    else if (flag === '--pages') console.log(pages(modules).join('\n'))
    else if (flag === '--app-feature') console.log(appFeature())
    else console.log(modules.join(','))
  } catch (e) {
    console.error(`error: ${e.message}`)
    process.exit(2)
  }
}
