import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vitest/config';
import solid from 'vite-plugin-solid';
import type { ProxyOptions } from 'vite';

const api = process.env.ASH_WEB_API_URL || 'http://127.0.0.1:8081';
const proxy: Record<string, ProxyOptions> = {
  '/rpc': { target: api, changeOrigin: false, ws: true },
  '/api': { target: api, changeOrigin: false, ws: true },
};
const allowedHosts = ['ash.golang.love'];

export default defineConfig({
  plugins: [solid()],
  server: { host: '0.0.0.0', allowedHosts, proxy },
  preview: { host: '0.0.0.0', allowedHosts, proxy },
  build: {
    target: 'es2023',
    rolldownOptions: {
      input: {
        main: fileURLToPath(new URL('./index.html', import.meta.url)),
        mermaid: fileURLToPath(new URL('./mermaid-frame.html', import.meta.url)),
      },
    },
  },
  test: { include: ['src/**/*.test.ts'], environment: 'node' },
});
