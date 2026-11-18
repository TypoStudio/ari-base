// The gallery page: `yarn gallery` (dev server) or `yarn gallery:build` (static build in gallery/dist).
// Separate from the app's Vite config, so it can never end up in the app's bundle.
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import { fileURLToPath } from 'node:url'

export default defineConfig({
  root: fileURLToPath(new URL('.', import.meta.url)),
  plugins: [react()],
  server: { port: 5181, strictPort: false },
  preview: { port: 5182 },
  build: { outDir: 'dist', emptyOutDir: true },
})
