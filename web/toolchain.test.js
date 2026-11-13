import assert from 'node:assert/strict';
import { mkdtemp, rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';

const webRoot = fileURLToPath(new URL('.', import.meta.url));
const root = await mkdtemp(join(tmpdir(), 'ash-web-toolchain-'));
const counterPath = join(root, 'Counter.tsx');
const counterSource = `import { createSignal } from 'solid-js';

export default function Counter(props) {
  const [localCount, setLocalCount] = createSignal(0);
  return (
    <section>
      <h1>Before HMR</h1>
      <button onClick={props.increment}>Parent count: {props.count()}</button>
      <button onClick={() => setLocalCount((count) => count + 1)}>Local count: {localCount()}</button>
    </section>
  );
}
`;
let server;
let browser;
try {
  await symlink(join(webRoot, 'node_modules'), join(root, 'node_modules'), 'dir');
  await writeFile(
    join(root, 'index.html'),
    '<!doctype html><html><head><title>Solid HMR fixture</title></head><body><div id="root"></div><script type="module" src="/main.tsx"></script></body></html>',
  );
  await writeFile(
    join(root, 'main.tsx'),
    `import { render } from 'solid-js/web';
import App from './App';

render(() => <App />, document.getElementById('root'));

import.meta.hot.on('vite:afterUpdate', () => {
  document.documentElement.dataset.hmrUpdated = 'true';
});
`,
  );
  await writeFile(
    join(root, 'App.tsx'),
    `import { createSignal } from 'solid-js';
import Counter from './Counter';

export default function App() {
  const [count, setCount] = createSignal(0);
  return (
    <main>
      <Counter count={count} increment={() => setCount((value) => value + 1)} />
    </main>
  );
}
`,
  );
  await writeFile(counterPath, counterSource);
  server = await createServer({
    // Load the project's real Solid plugin configuration, not a test-only substitute.
    configFile: join(webRoot, 'vite.config.ts'),
    root,
    cacheDir: join(root, '.vite'),
    publicDir: false,
    server: { host: '127.0.0.1', port: 0, open: false },
  });
  await server.listen();
  const address = server.httpServer.address();
  assert.ok(address && typeof address !== 'string', 'Fixture has a dedicated TCP listener');
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  const page = await browser.newPage();
  page.setDefaultTimeout(15_000);
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  let navigations = 0;
  page.on('framenavigated', (frame) => {
    if (frame === page.mainFrame()) navigations += 1;
  });
  const connected = page.waitForEvent('console', {
    predicate: (message) => message.text().includes('[vite] connected.'),
  });
  await Promise.all([page.goto(`http://127.0.0.1:${address.port}`), connected]);
  await page.getByRole('heading', { name: 'Before HMR', exact: true }).waitFor();
  const documentBefore = await page.evaluateHandle(() => document);
  const parentBefore = await page.locator('main').elementHandle();
  assert.ok(parentBefore);
  await page.getByRole('button', { name: 'Parent count: 0', exact: true }).click();
  await page.getByRole('button', { name: 'Parent count: 1', exact: true }).waitFor();
  await page.getByRole('button', { name: 'Local count: 0', exact: true }).click();
  await page.getByRole('button', { name: 'Local count: 1', exact: true }).waitFor();

  await writeFile(counterPath, counterSource.replace('Before HMR', 'After HMR'));
  await page.getByRole('heading', { name: 'After HMR', exact: true }).waitFor();
  await page.waitForFunction(() => document.documentElement.dataset.hmrUpdated === 'true');
  assert.equal(navigations, 1, 'Editing a Solid component must not navigate or reload the page');
  assert.ok(await documentBefore.evaluate((before) => before === document), 'Document identity survives HMR');
  assert.ok(
    await parentBefore.evaluate((before) => before.isConnected && before === document.querySelector('main')),
    'The unedited parent stays mounted',
  );
  await page.getByRole('button', { name: 'Parent count: 1', exact: true }).waitFor();
  // Solid Refresh reruns the edited component; only its own local signals reset.
  // This deliberately does not claim React-style preservation of edited component state.
  await page.getByRole('button', { name: 'Local count: 0', exact: true }).waitFor();
  await page.getByRole('button', { name: 'Parent count: 1', exact: true }).click();
  await page.getByRole('button', { name: 'Parent count: 2', exact: true }).waitFor();
  await page.getByRole('button', { name: 'Local count: 0', exact: true }).click();
  await page.getByRole('button', { name: 'Local count: 1', exact: true }).waitFor();
  assert.deepEqual(errors, [], 'Solid renders and hot-updates without browser errors');
  console.log('Solid HMR passed: no reload, parent signal preserved, edited component local signal reset.');
} finally {
  try {
    await browser?.close();
  } finally {
    try {
      await server?.close();
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  }
}
