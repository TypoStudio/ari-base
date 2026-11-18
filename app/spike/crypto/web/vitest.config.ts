import { defineConfig } from 'vitest/config'

export default defineConfig({
  test: {
    globals: true,
    // Node's WebCrypto is the same API surface as the browser's. Browser-only behaviour
    // (non-extractable key persistence in IndexedDB) is checked manually per docs/relay-browser-support.md.
    environment: 'node',
  },
})
