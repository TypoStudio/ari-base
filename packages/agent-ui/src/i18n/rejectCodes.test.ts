import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { expect, test } from 'vitest'
import { rejectionText } from '../adapter/viewModels'
import { translator } from './I18n'

// vitest runs from packages/agent-ui.
const RS = resolve(process.cwd(), '../../app/src-tauri/src/base/runtime/protocol.rs')

test.each(['en', 'ko'] as const)('every refusal code in protocol.rs `pub mod reject` has its own %s sentence', (lang) => {
  const src = readFileSync(RS, 'utf8')
  const mod = src.slice(src.indexOf('pub mod reject {'))
  const body = mod.slice(0, mod.indexOf('\n}\n'))
  const codes = [...body.matchAll(/pub const [A-Z_]+: &str = "([a-z_]+)";/g)].map((m) => m[1]!)
  expect(codes.length).toBeGreaterThan(20)
  const t = translator(lang)
  const generic = t('reject.generic', { code: 'X', message: 'm' }).split('X')[0]!
  expect(codes.filter((c) => rejectionText(t, c, 'm').startsWith(generic))).toEqual([])
})
