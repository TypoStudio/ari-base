// The notes window's IPC: its commands are the app's, its sources take no input from a URL or
// message, each screen calls only what its window may, and it takes from the agent only the line
// button and the watch on the agent's work.
import ts from 'typescript'
import { existsSync, readFileSync, readdirSync } from 'node:fs'
import { resolve } from 'node:path'
import { expect, it } from 'vitest'
import { MODULES, pages } from '../../../scripts/modules.mjs'

const root = resolve(import.meta.dirname, '../../..')
const dir = resolve(root, 'app/src/notes')
const listed = (file: string, name: string) =>
  [...readFileSync(resolve(root, file), 'utf8').split(`pub const ${name}:`)[1]!.split('];')[0]!.matchAll(/"([a-z_]+)"/g)].map((m) => m[1]!)
// The window command groups: the notes window's own (the sample's Rust), and the base's it also uses.
const group = (name: string) =>
  name === 'NOTES' ? listed('app/src-tauri/src/notes/command_names.rs', 'COMMANDS') : listed('app/src-tauri/src/base/command_names.rs', name)
// Production sources: the fake is the tests' and the gallery's.
const sources = readdirSync(dir).filter((f) => /\.tsx?$/.test(f) && f !== 'fake.ts')
const read = (f: string) => readFileSync(resolve(dir, f), 'utf8')

function literalCalls(code: string, filename: string) {
  const file = ts.createSourceFile(filename, code, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX)
  const calls: string[] = []
  const visit = (node: ts.Node) => {
    if (ts.isCallExpression(node)) {
      const callee = node.expression
      const name = ts.isIdentifier(callee) ? callee.text : ts.isPropertyAccessExpression(callee) ? callee.name.text : ''
      if (name === 'ipc' || name === 'invoke') {
        const command = node.arguments[0]
        expect(command && ts.isStringLiteral(command), `${filename}: computed ${name} command`).toBe(true)
        if (command && ts.isStringLiteral(command)) calls.push(command.text)
      }
    }
    ts.forEachChild(node, visit)
  }
  visit(file)
  return calls
}
/** What each method of an api object calls, by method name. */
function methodsOf(code: string) {
  const file = ts.createSourceFile('api.ts', code, ts.ScriptTarget.Latest, true)
  const methods = new Map<string, string[]>()
  const visit = (node: ts.Node) => {
    if (ts.isPropertyAssignment(node) && ts.isIdentifier(node.name))
      methods.set(node.name.text, literalCalls(node.initializer.getText(file), node.name.text))
    ts.forEachChild(node, visit)
  }
  visit(file)
  return methods
}

it('is one of the app’s pages, in every build', () => {
  expect(pages([])).toContain('notes')
  expect(pages(Object.keys(MODULES) as (keyof typeof MODULES)[]).sort()).toEqual([
    'agent', 'chat', 'confirm', 'guide', 'home', 'logs', 'notes', 'settings', 'standalone',
  ])
})

it('names only the app’s notes commands, every one a literal, all in its IPC binding', () => {
  const binding = literalCalls(read('tauri.ts'), 'tauri.ts')
  expect(binding.sort()).toEqual(['notes_add', 'notes_delete', 'notes_get', 'notes_list', 'notes_restore', 'notes_set_chat', 'notes_update'])
  expect(binding.every((c) => group('NOTES').includes(c))).toBe(true)
  expect(sources.flatMap((f) => literalCalls(read(f), f)).sort()).toEqual(binding)
})

it('takes no URL, message or window.name input, and no fake', () => {
  for (const f of sources) {
    const code = read(f).replace(/\/\/[^\n]*/g, '')
    expect(code, f).not.toMatch(/location\.(search|hash)|window\.name|URLSearchParams|addEventListener\(['"]message/)
    expect(code, f).not.toContain('dangerouslySetInnerHTML')
    expect(code, f).not.toMatch(/from ['"].*fake/)
  }
})

it('calls from each screen only what the notes window may', () => {
  const methods = new Map([
    ...methodsOf(readFileSync(resolve(root, 'app/src/base/platform/tauri.ts'), 'utf8')),
    ...methodsOf(read('tauri.ts')),
  ])
  for (const [screen, groups] of Object.entries({
    Notes: ['NOTES', 'AGENT_LOCAL', 'CHAT_NAV'], useDraft: ['NOTES'], MarkdownEditor: [],
  })) {
    const file = resolve(dir, screen)
    const code = readFileSync(existsSync(`${file}.tsx`) ? `${file}.tsx` : `${file}.ts`, 'utf8')
    const allowed = new Set(groups.flatMap(group))
    for (const match of code.matchAll(/\b(?:api|notes)\.([A-Za-z]+)/g)) {
      for (const command of methods.get(match[1]!) ?? []) expect(allowed.has(command), `${screen}: ${command}`).toBe(true)
    }
  }
})

it('the memo screen takes the line button and the watch on the agent’s work from the base, and nothing else of the agent', () => {
  expect(sources.length).toBeGreaterThan(2)
  for (const f of sources) {
    const code = read(f)
    const imports = [...code.matchAll(/from\s+['"]([^'"]+)['"]/g)].map((m) => m[1]!)
    expect(imports.filter((i) => /@ari\/|agent|RunnerGuide|Guide/.test(i)), f).toEqual(f === 'Notes.tsx' ? ['@ari/agent-ui'] : [])
    expect(code, f).not.toMatch(/openWindow|setupStatus|useFound|useBuiltInModel/)
  }
  const screen = read('Notes.tsx')
  expect(/import \{([^}]+)\} from '@ari\/agent-ui'/.exec(screen)?.[1]?.split(',').map((n) => n.trim())).toEqual([
    'AgentLineButton', 'newConversationId', 'useAgentWorking', 'type AgentLine',
  ])
  // The agent connection is only watched (is it up, which conversations started, is the agent at work on the open
  // note?) and read for the notes' work folders; the conversation is the chat window's.
  expect([...new Set([...screen.matchAll(/api\.agent(\.\w+)?/g)].map((m) => m[0]))].sort()).toEqual([
    'api.agent', 'api.agent.listWorkspaces', 'api.agent.sessions', 'api.agent.target',
  ])
})
