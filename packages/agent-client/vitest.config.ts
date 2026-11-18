import { defineConfig } from 'vitest/config'

export default defineConfig({
  test: {
    include: ['src/relay/**/*.test.ts', 'src/transport/**/*.test.ts', 'src/stores/**/*.test.ts', 'src/ask/**/*.test.ts'],
    // Node's WebCrypto is the same API surface as the browser's; fake-indexeddb stands in for
    // IndexedDB. Same as IT web/vitest.config.ts.
    environment: 'node',
  },
})
