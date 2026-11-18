import { fileURLToPath, URL } from 'node:url'

import { defineConfig } from 'vitest/config'

const src = fileURLToPath(new URL('./src', import.meta.url))

export default defineConfig({
  resolve: {
    // The copied sources still import each other by the web app's names. Mapped here until the
    // specifiers are reworked; nothing else under `@/` resolves.
    alias: [
      { find: /^@\/agent\//, replacement: `${src}/` },
    ],
  },
  test: {
    include: ['src/relay/**/*.test.ts', 'src/transport/**/*.test.ts'],
    // Node's WebCrypto is the same API surface as the browser's; fake-indexeddb stands in for
    // IndexedDB. Same as IT web/vitest.config.ts.
    environment: 'node',
  },
})
