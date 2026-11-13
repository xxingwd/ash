import { fileURLToPath } from 'node:url';
import { defineConfig, lazyPlugins, type ProxyOptions } from 'vite-plus';
import solid from 'vite-plugin-solid';

const api = process.env.ASH_WEB_API_URL || 'http://127.0.0.1:8081';
const proxy: Record<string, ProxyOptions> = {
  '/rpc': { target: api, changeOrigin: false, ws: true },
  '/api': { target: api, changeOrigin: false, ws: true },
};
const allowedHosts = ['ash.golang.love'];

export default defineConfig({
  plugins: lazyPlugins(() => [solid()]),
  fmt: {
    singleQuote: true,
    printWidth: 110,
  },
  lint: {
    categories: { correctness: 'error' },
    options: { typeAware: true, typeCheck: true },
    jsPlugins: ['vite-plus/oxlint-plugin', './lint/component-rules.js'],
    rules: {
      'vite-plus/prefer-vite-plus-imports': 'error',
      'ash/private-styles': 'error',
      'ash/control-boundary': 'error',
      'ash/inline-appearance': 'error',
    },
    overrides: [
      {
        files: ['src/**/*.tsx'],
        // Solid compiles ref={element} into assignment; generic analysis misses it.
        rules: { 'eslint/no-unassigned-vars': 'off' },
      },
      {
        files: [
          'src/debug-reader.test.ts',
          'src/user-inputs.test.ts',
          'terminal.test.js',
          'composer.test.js',
          'controller.test.js',
          'notifications.test.js',
          'markdown-stream.test.js',
          'board.test.js',
        ],
        // Assertions inspect method/mock identity without invoking the method.
        rules: { 'typescript/unbound-method': 'off' },
      },
    ],
  },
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
