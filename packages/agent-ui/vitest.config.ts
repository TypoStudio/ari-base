import { defineConfig } from 'vitest/config'
import react from '@vitejs/plugin-react'

export default defineConfig({
  plugins: [react()],
  test: {
    include: ['src/**/*.test.ts', 'src/**/*.test.tsx'],
    environment: 'happy-dom',
    setupFiles: ['./test/setup.ts'],
    // Astryx ships CSS imports inside its modules; vitest must transform them rather than load them as Node ESM.
    server: { deps: { inline: [/@astryxdesign\//] } },
    css: false,
  },
})
