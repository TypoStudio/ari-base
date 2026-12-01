import { existsSync, readdirSync, readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { defineConfig } from 'vitest/config'
import react from '@vitejs/plugin-react'
import type { Plugin } from 'vite'
import { MODULES, pages, resolve, serverChoices, type Module } from '../scripts/modules.mjs'

const root = fileURLToPath(new URL('.', import.meta.url))
const raw = JSON.parse(readFileSync(new URL('../brand.json', import.meta.url), 'utf8'))
// The optional modules of this build (`ARI_MODULES`, else brand.json `modules`): the pages Vite
// builds and `__MODULES__`, which the screens read to leave out what a module would add.
const modules = resolve()
const brand = {
  productName: raw.productName,
  slug: raw.slug,
  standaloneLabel: raw.standaloneLabel,
  managedLogin: raw.accounts?.managedLogin ?? [],
  tray: raw.tray === true,
  pickerAgent: serverChoices(modules).pickerAgent,
  copyright: raw.copyright,
  repoUrl: raw.repoUrl ?? null,
}
// Each page sits beside its owner: the base's in `src/base/<page>.html`, an app feature's in the one
// `src/<feature>/<page>.html`. The app loads them at the root all the same (`/<page>.html`): the
// build writes them there, and the dev server answers that path with the page's file.
function pageFile(page: string) {
  const own = `src/base/${page}.html`
  if (existsSync(`${root}${own}`)) return own
  const found = readdirSync(`${root}src`, { withFileTypes: true })
    .filter((d) => d.isDirectory() && d.name !== 'base' && existsSync(`${root}src/${d.name}/${page}.html`))
    .map((d) => `src/${d.name}/${page}.html`)
  if (found.length !== 1)
    throw new Error(`page "${page}": ${found.length ? `more than one file (${found.join(', ')})` : `no src/base/${page}.html and no src/<feature>/${page}.html`}`)
  return found[0]!
}
// Every module's pages, so the dev server answers each as it did when they all sat in app/.
const pageFiles = new Map(pages(Object.keys(MODULES) as Module[]).map((p) => [p, pageFile(p)]))
const pagesAtRoot = (build: boolean): Plugin => ({
  name: 'pages-at-root',
  enforce: 'post',
  // Before Vite's own middlewares, so its HTML pipeline (the title, React's refresh preamble) still
  // serves the file; the browser's address stays `/<page>.html`.
  configureServer(server) {
    server.middlewares.use((req, _res, next) => {
      const match = /^\/([\w-]+)\.html(?=$|[?#])/.exec(req.url ?? '')
      const file = match && pageFiles.get(match[1]!)
      if (file) req.url = `/${file}${req.url!.slice(match[0].length)}`
      next()
    })
  },
  // The emitted pages go to the output root under their own names, beside `assets/`.
  generateBundle(_, bundle) {
    if (!build) return
    const files = new Set(pageFiles.values())
    for (const [key, out] of Object.entries(bundle)) {
      if (out.type !== 'asset' || !files.has(out.fileName)) continue
      delete bundle[key]
      this.emitFile({ type: 'asset', fileName: out.fileName.split('/').pop()!, source: out.source })
    }
  },
})
const escapeHtml = (s: string) =>
  s.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]!)
export default defineConfig(({ mode }) => ({
  root,
  plugins: [
    react(),
    {
      name: 'brand-title',
      transformIndexHtml: (html) => html.replaceAll('%PRODUCT_NAME%', escapeHtml(brand.productName)),
    },
    pagesAtRoot(mode !== 'gallery'),
  ],
  define: { __BRAND__: JSON.stringify(brand), __MODULES__: JSON.stringify(modules) },
  server: { port: 1420, strictPort: true },
  preview: { port: 5187, strictPort: true },
  build: {
    outDir: mode === 'gallery' ? 'gallery-dist' : 'dist',
    emptyOutDir: true,
    assetsInlineLimit: 0,
    rollupOptions: {
      input:
        mode === 'gallery'
          ? `${root}gallery/index.html`
          : Object.fromEntries(pages(modules).map((p) => [p, `${root}${pageFiles.get(p)}`])),
    },
  },
  test: {
    include: ['test/**/*.test.{ts,tsx}'],
    environment: 'happy-dom',
    setupFiles: ['./test/base/setup.ts'],
    server: { deps: { inline: [/@astryxdesign\//] } },
    css: false,
    testTimeout: 20000,
  },
}))
