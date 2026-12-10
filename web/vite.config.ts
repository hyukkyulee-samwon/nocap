import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';

export default defineConfig({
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
