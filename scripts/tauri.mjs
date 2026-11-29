#!/usr/bin/env node
// Runs the tauri CLI with this build's module features: `node ../scripts/tauri.mjs <tauri args…>`,
// from app/ (the `yarn dev` / `yarn build` scripts). The modules' `--features` (scripts/modules.mjs)
// go right after the subcommand, ahead of any `--` that hands the rest to cargo or the app.
//
// A package.json script cannot use `$(node scripts/modules.mjs --features)`: yarn runs scripts with
// cmd.exe on Windows, which has no command substitution, so the build there passed the literal text.
// The CLI is started through node itself, without a shell, so no argument is quoted or split twice.
import { spawnSync } from 'node:child_process'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { resolve } from './modules.mjs'

const root = join(dirname(fileURLToPath(import.meta.url)), '..')

let modules
try {
  modules = resolve()
} catch (e) {
  console.error(`error: ${e.message}`)
  process.exit(2)
}
const require = createRequire(join(root, 'app/package.json'))
const pkg = require.resolve('@tauri-apps/cli/package.json')
const cli = join(dirname(pkg), require(pkg).bin.tauri)
const [command, ...rest] = process.argv.slice(2)
const args = [command, ...(modules.length ? ['--features', modules.join(',')] : []), ...rest].filter((a) => a !== undefined)
const run = spawnSync(process.execPath, [cli, ...args], { stdio: 'inherit' })
if (run.error) {
  console.error(`error: ${run.error.message}`)
  process.exit(1)
}
process.exit(run.status ?? 1)
