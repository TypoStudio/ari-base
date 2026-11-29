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
import { readFileSync, realpathSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

/** Every module, in dependency order, with the modules it needs. */
export const MODULES = { servers: [], standalone: ['servers'], localmodel: [] }
/** The app's own pages: always built. The first is the window a launch opens. */
export const CORE_PAGES = ['notes', 'agent', 'settings', 'logs', 'confirm', 'guide', 'chat']
/** The pages a module adds. */
export const MODULE_PAGES = { servers: ['home'], standalone: ['standalone'], localmodel: [] }

const root = join(dirname(fileURLToPath(import.meta.url)), '..')

/** Checks a module list and puts it in canonical order. Throws on an unknown name or a missing dependency. */
export function normalize(list, from) {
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

/** The bundled pages a build with `modules` has, launch page first. */
export function pages(modules) {
  return [...CORE_PAGES, ...modules.flatMap((m) => MODULE_PAGES[m])]
}

// Node runs the real file behind a symlinked path (/tmp, /var on macOS); compare the real paths.
if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const modules = resolve()
    const flag = process.argv[2]
    if (flag === '--features') console.log(modules.length ? `--features ${modules.join(',')}` : '')
    else if (flag === '--json') console.log(JSON.stringify(modules))
    else if (flag === '--pages') console.log(pages(modules).join('\n'))
    else console.log(modules.join(','))
  } catch (e) {
    console.error(`error: ${e.message}`)
    process.exit(2)
  }
}
