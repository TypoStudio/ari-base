#!/usr/bin/env node
// Run the actual boot guard with production React, including render and mount-effect failures.
import assert from 'node:assert/strict'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { resolve, join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { build } from 'vite'
import { Window } from 'happy-dom'
const outDir = await mkdtemp(join(tmpdir(), 'ari-boot-'))
const app = resolve(import.meta.dirname, '..')
const browser = new Window()
for (const key of ['window', 'document', 'navigator', 'HTMLElement', 'Element', 'Node'])
  Object.defineProperty(globalThis, key, { configurable: true, value: key === 'window' ? browser : browser[key] })
try {
  await build({
    configFile: false, root: app, logLevel: 'error',
    define: { 'process.env.NODE_ENV': '"production"' },
    build: { outDir, emptyOutDir: true, lib: { entry: resolve(app, 'test/base/boot-production.tsx'), formats: ['es'], fileName: () => 'boot.mjs' } },
    esbuild: { jsx: 'automatic' },
  })
  const { mountAndReportBoot, createElement: h, useEffect, useLayoutEffect, Component } = await import(pathToFileURL(join(outDir, 'boot.mjs')))
  const throwing = () => { throw new Error('broken mount') }
  class Boundary extends Component {
    state = { failed: false }
    static getDerivedStateFromError() { return { failed: true } }
    render() { return this.state.failed ? null : this.props.children }
  }
  const cases = [
    ['healthy', () => h('div', null, 'Ready'), true],
    ['render error', throwing, false],
    ['child render error', () => h(throwing), false],
    ['effect error', () => { useEffect(throwing, []); return h('div') }, false],
    ['layout effect error', () => { useLayoutEffect(throwing, []); return h('div') }, false],
    ['caught render error', () => h(Boundary, null, h(throwing)), false],
  ]
  const originalError = console.error
  console.error = () => {}
  try {
    for (const [name, component, expected] of cases) {
      const container = document.createElement('div'); document.body.append(container)
      let reports = 0
      const root = mountAndReportBoot(container, h(component), async () => { reports++ }, () => {})
      await new Promise(resolve => setTimeout(resolve, 100))
      assert.equal(reports, expected ? 1 : 0, name)
      root.unmount(); container.remove()
    }
  } finally { console.error = originalError }
  console.log(`boot report: ok (${cases.length} production React cases)`)
} finally {
  browser.happyDOM.abort()
  await rm(outDir, { recursive: true, force: true })
}
