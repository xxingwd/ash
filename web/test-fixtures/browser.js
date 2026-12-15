import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { build } from 'vite-plus';
import solid from 'vite-plugin-solid';

export async function launchBrowser(entry = 'test-fixtures/session-browser.tsx', options = {}) {
  const standard = entry === 'src/main.tsx';
  const { mermaid, ...pageOptions } = options;
  const bundle = await build({
    root: fileURLToPath(new URL('..', import.meta.url)),
    configFile: false,
    plugins: [solid()],
    logLevel: 'error',
    build: {
      write: false,
      rolldownOptions: {
        input: mermaid ? ['index.html', 'mermaid-frame.html'] : standard ? 'index.html' : entry,
      },
    },
  });
  const files = new Map(bundle.output.map((file) => [`/${file.fileName}`, file]));
  const entryChunk = bundle.output.find((file) => file.type === 'chunk' && file.isEntry);
  assert.ok(entryChunk);
  const styles = [...files.keys()].filter((path) => path.endsWith('.css'));
  const html = standard
    ? files.get('/index.html').source
    : styles.map((href) => `<link rel="stylesheet" href="${href}">`).join('') +
      `<script type="module" src="/${entryChunk.fileName}"></script><body><div id="root"></div></body>`;
  const browser = await chromium.launch({
    channel: 'chromium',
    args: ['--disable-background-networking', '--host-resolver-rules=MAP * ~NOTFOUND', '--no-proxy-server'],
  });
  try {
    const page = await browser.newPage({ reducedMotion: 'reduce', serviceWorkers: 'block', ...pageOptions });
    page.setDefaultTimeout(5000);
    const serve = (attachment, target = page) =>
      target.route('**/*', async (route) => {
        const url = new URL(route.request().url());
        if (url.origin !== 'https://flat.test') return route.abort();
        if (
          url.pathname === '/' ||
          (standard && /^\/(sessions|projects|board|bots)(\/|$)/.test(url.pathname))
        )
          return route.fulfill({ contentType: 'text/html', body: html });
        if (standard && url.pathname === '/theme.js')
          return route.fulfill({
            contentType: 'text/javascript',
            body: await readFile(new URL('../public/theme.js', import.meta.url)),
          });
        const file = files.get(url.pathname);
        if (mermaid && url.pathname === '/mermaid-frame.html')
          return route.fulfill({ contentType: 'text/html', body: file.source });
        if (file?.type === 'chunk') return route.fulfill({ contentType: 'text/javascript', body: file.code });
        if (file?.type === 'asset' && url.pathname.endsWith('.css'))
          return route.fulfill({ contentType: 'text/css', body: file.source });
        if (url.pathname === '/api/session/attachment') return attachment(route, url);
        return route.abort();
      });
    return { browser, page, serve };
  } catch (error) {
    await browser.close();
    throw error;
  }
}
