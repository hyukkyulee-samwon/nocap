import { readFileSync } from 'node:fs';
import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';

// The app version belongs to the Rust package, not the private web package.
const manifest = readFileSync(new URL('../Cargo.toml', import.meta.url), 'utf8');
const readVersion = (section: RegExp) => manifest.split(section)[1]?.split(/^\[/m)[0]
  ?.match(/^\s*version\s*=\s*"([^"]+)"/m)?.[1];
const appVersion = readVersion(/^\[package\]\s*$/m) ?? readVersion(/^\[workspace\.package\]\s*$/m);
if (!appVersion) throw new Error('Missing nocap version in Cargo.toml');

export default defineConfig({
  define: { __NOCAP_WEB_VERSION__: JSON.stringify(appVersion) },
  plugins: [react(), tailwindcss()],
  build: {
    rollupOptions: {
      output: {
        manualChunks(id) {
          if (id.includes('/node_modules/lucide-react/')) return 'vendor-icons';
          // Keep the shared JSX runtime and CommonJS interop out of the lazy Markdown chunk.
          if (/\/node_modules\/(react|react-dom|scheduler)\//.test(id) || id.includes('commonjsHelpers.js')) {
            return 'vendor-react';
          }
          if (/\/node_modules\/(react-markdown|remark-gfm)\//.test(id)) return 'vendor-markdown';
        },
      },
    },
  },
  server: {
    port: 5173,
    proxy: {
      '/api': {
        target: 'http://127.0.0.1:4747',
        changeOrigin: true,
      },
      '/ws': {
        target: 'ws://127.0.0.1:4747',
        ws: true,
        changeOrigin: true,
      },
      '/recap': {
        target: 'http://127.0.0.1:4747',
        changeOrigin: true,
      },
    },
  },
});
