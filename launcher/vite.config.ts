import { defineConfig } from 'vite'

// Minimal config for `tauri dev` on Windows. Without it, the Vite file watcher
// follows the Rust build output under src-tauri/target and crashes with EBUSY
// on a busy build artifact, which aborts `tauri dev`. Production `vite build`
// is unaffected by these dev-only options.
export default defineConfig({
  // Keep Rust/compile errors visible in the terminal during `tauri dev`.
  clearScreen: false,
  server: {
    strictPort: true,
    watch: {
      ignored: ['**/src-tauri/**'],
    },
  },
})
