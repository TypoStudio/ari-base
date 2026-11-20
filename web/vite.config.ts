// Build and tests for the web app. `vite build` makes the page server/ serves from
// web/dist; `--mode fake` swaps in the in-memory agent (src/base/agent/fake.ts) so the app can be clicked
// through before the real agent connection exists.
import { readFileSync } from 'node:fs'
import { defineConfig } from 'vitest/config'
import react from '@vitejs/plugin-react'

// Product identity comes from the repo-root brand.json, and only the two fields this page shows.
const brandFile = JSON.parse(readFileSync(new URL('../brand.json', import.meta.url), 'utf8'))
const brand = { productName: brandFile.productName as string, slug: brandFile.slug as string }

export default defineConfig({
  plugins: [
    react(),
    { name: 'brand-title', transformIndexHtml: (html) => html.replace('%PRODUCT_NAME%', brand.productName) },
  ],
  define: { __BRAND__: JSON.stringify(brand) },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    // Nothing inlined as data: — fonts would fall under the server's CSP `default-src 'self'`.
    assetsInlineLimit: 0,
  },
  test: {
    include: ['test/**/*.test.ts', 'test/**/*.test.tsx'],
    environment: 'happy-dom',
    environmentOptions: { happyDOM: { url: 'http://localhost/' } },
    setupFiles: ['./test/base/setup.ts'],
    // Astryx imports CSS inside its modules; vitest has to transform them rather than load them as Node ESM.
    server: { deps: { inline: [/@astryxdesign\//] } },
    css: false,
    testTimeout: 20000,
    hookTimeout: 30000,
  },
})
