import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import { fileURLToPath } from 'node:url'

// Point the shared UI library at its built dist (the file: dependency's
// hardlink does not carry the built artifacts).
const libDir = fileURLToPath(new URL('../../easytier-web/frontend-lib/dist/', import.meta.url))

export default defineConfig({
  plugins: [vue()],
  resolve: {
    // The shared UI library is a file: dependency with its own node_modules;
    // force a single copy of vue/primevue or its injections (toast/confirm)
    // resolve against a different instance than ours.
    dedupe: ['vue', 'primevue'],
    alias: [
      { find: /^easytier-frontend-lib$/, replacement: libDir + 'easytier-frontend-lib.js' },
      { find: /^easytier-frontend-lib\/style\.css$/, replacement: libDir + 'style.css' },
    ],
  },
  build: { outDir: 'dist', emptyOutDir: true },
  server: { proxy: { '/api': 'http://127.0.0.1:8919' } },
})
