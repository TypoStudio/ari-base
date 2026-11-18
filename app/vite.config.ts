import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import react from '@vitejs/plugin-react'

// The Tauri CLI starts this dev server and points `devUrl` at it, so the port is fixed and a
// clash has to fail loudly rather than silently move to another one.
export default defineConfig({
  // React only for the Astryx check page (P0, design §6.2); the Vue pages are untouched.
  plugins: [vue(), react({ include: /src\/astryx-check\/.*\.tsx?$/ })],
  clearScreen: false,
  server: { port: 1420, strictPort: true },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    // Three pages, one bundle: the settings windows, the server picker every window starts on, and
    // the 단독버전 page, which is separate so that its IPC is its own capability.
    // astryx-check.html is the P0 Astryx test bench: the dev server serves it to `yarn astryx-check`
    // without it being an input here, and ASTRYX_CHECK=1 builds it for a one-off check under the
    // app's CSP. Never in a default build, so it cannot ship in a release or a screen bundle.
    rollupOptions: {
      input: ['index.html', 'picker.html', 'standalone.html', ...(process.env.ASTRYX_CHECK === '1' ? ['astryx-check.html'] : [])],
    },
  },
})
