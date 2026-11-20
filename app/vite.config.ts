import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { defineConfig } from 'vitest/config'
import react from '@vitejs/plugin-react'
import { pages, resolve } from '../scripts/modules.mjs'

const root = fileURLToPath(new URL('.', import.meta.url))
const raw = JSON.parse(readFileSync(new URL('../brand.json', import.meta.url), 'utf8'))
const brand = {
  productName: raw.productName,
  slug: raw.slug,
  standaloneLabel: raw.standaloneLabel,
  managedLogin: raw.accounts?.managedLogin ?? [],
}
// The optional modules of this build (`ARI_MODULES`, else brand.json `modules`): the pages Vite
// builds and `__MODULES__`, which the screens read to leave out what a module would add.
const modules = resolve()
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
          : Object.fromEntries(pages(modules).map((p) => [p, `${root}${p}.html`])),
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
