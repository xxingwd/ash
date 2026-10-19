import { defineConfig } from 'vitest/config';
import solid from 'vite-plugin-solid';

export default defineConfig({
  plugins: [solid()],
  server: {
    host: '0.0.0.0',
    allowedHosts: ['ash.golang.love'],
    proxy: {
      '/rpc': {
        target: process.env.ASH_WEB_API_URL || 'http://127.0.0.1:8081',
        changeOrigin: false,
        ws: true,
      },
      '/api': {
        target: process.env.ASH_WEB_API_URL || 'http://127.0.0.1:8081',
        changeOrigin: false,
        ws: true,
      },
    },
  },
  build: { target: 'es2023' },
  test: { include: ['src/**/*.test.ts'], environment: 'node' },
});
