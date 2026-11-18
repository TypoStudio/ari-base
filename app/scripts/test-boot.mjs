// Tests `src/boot.ts` against the real Vue in production mode, which is the build that swallows
// setup and render errors. No DOM is needed: `mount` runs through a renderer that draws nothing.
//
//   node desktop/scripts/test-boot.mjs
//
// Needs a Node that runs TypeScript directly (22.18 or later).
import assert from 'node:assert/strict'

process.env.NODE_ENV = 'production'
const { createRenderer, h } = await import('vue')
const { mountAndReportBoot } = await import('../src/boot.ts')

const reported = []
globalThis.window = {
  __TAURI_INTERNALS__: {
    invoke: async (command) => {
      reported.push(command)
    },
  },
}

const node = () => ({})
const { createApp } = createRenderer({
  insert() {},
  remove() {},
  createElement: node,
  createText: node,
  createComment: node,
  setText() {},
  setElementText() {},
  parentNode: () => null,
  nextSibling: () => null,
  patchProp() {},
})

const realError = console.error
console.error = () => {}

function boots(component) {
  reported.length = 0
  const app = createApp(component)
  // The renderer has no container lookup of its own; hand `mount` one in place of the selector.
  const mount = app.mount
  app.mount = () => mount.call(app, {})
  mountAndReportBoot(app)
  return reported.includes('ui_booted')
}

const throwing = () => {
  throw new Error('broken')
}

try {
  // The premise: without a handler the production mount still returns normally.
  assert.doesNotThrow(() => createApp({ setup: throwing, render: () => null }).mount({}))

  assert.equal(boots({ render: () => h('div') }), true, 'a healthy page reports')
  assert.equal(boots({ setup: throwing, render: () => null }), false, 'a setup error')
  assert.equal(boots({ render: throwing }), false, 'a render error')
  assert.equal(boots({ render: () => h('div'), mounted: throwing }), false, 'a mounted hook')
  assert.equal(boots({ render: () => h({ setup: throwing, render: () => null }) }), false, 'a child component')
} finally {
  console.error = realError
}
console.log('boot report: ok')
