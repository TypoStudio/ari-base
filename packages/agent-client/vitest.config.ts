import { fileURLToPath, URL } from 'node:url'

import { configDefaults, defineConfig } from 'vitest/config'

const src = fileURLToPath(new URL('./src', import.meta.url))

export default defineConfig({
  resolve: {
    // The copied sources still import each other by the web app's names. Mapped here until the
    // specifiers are reworked; nothing else under `@/` resolves.
    alias: [
      { find: /^@\/agent\//, replacement: `${src}/` },
      // Copied from IT web/src/utils/agentPermission.ts; RemoteRelayTransport needs `isNativeOnly`.
      { find: /^@\/utils\/agentPermission$/, replacement: `${src}/utils/agentPermission.ts` },
    ],
  },
  test: {
    include: ['src/relay/**/*.test.ts', 'src/transport/**/*.test.ts'],
    exclude: [
      ...configDefaults.exclude,
      // Needs the web app's agentTargetStore (through draft.ts) and its src/widget/ directory,
      // neither of which was forked. draft.ts is on the design's delete list (§6.1).
      'src/relay/draft.test.ts',
    ],
    // Node's WebCrypto is the same API surface as the browser's; fake-indexeddb stands in for
    // IndexedDB. Same as IT web/vitest.config.ts.
    environment: 'node',
  },
})
