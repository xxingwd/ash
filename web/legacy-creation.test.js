import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { fileURLToPath } from 'node:url';
import { mockTurnRpc, turnFixture, waitForApp, clickNewSession } from './test-helpers.js';

const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false, watch: null },
});
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  await server.listen();
  const page = await browser.newPage();
  const project = { id: 'legacy-project', directory: '/fixture', name: 'Legacy fixture', archived: false };
  const traffic = await mockTurnRpc(page, async ({ method, params }, _socket, metadata) => {
    if (method === 'model/list') return { current: 'fixture/model', choices: [] };
    if (method === 'subscription/unsubscribe') return null;
    if (method === 'subscription/subscribe') {
      metadata.seed(turnFixture(params.scope, [project], []));
      return null;
    }
    throw new Error(`Unexpected RPC ${method}`);
  });
  await page.goto(server.resolvedUrls.local[0]);
  await waitForApp(page);
  await page.evaluate(async () => {
    const db = await new Promise((resolve, reject) => {
      const request = indexedDB.open('ash-recovery', 1);
      request.onupgradeneeded = () => request.result.createObjectStore('recovery');
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
    });
    await new Promise((resolve, reject) => {
      const tx = db.transaction('recovery', 'readwrite');
      tx.objectStore('recovery').put(
        {
          revision: 'legacy',
          value: { session_id: 'legacy-session', project_id: 'legacy-project', model: 'fixture/model' },
        },
        'ash.create.legacy-project',
      );
      tx.objectStore('recovery').put(
        { revision: 'draft', value: { text: 'Preserved draft', attachments: [] } },
        'ash.input.legacy-project/',
      );
      tx.oncomplete = resolve;
      tx.onerror = () => reject(tx.error);
    });
    db.close();
  });
  await clickNewSession(page);
  const input = page.locator('#message-input');
  await input.waitFor();
  assert.equal(await input.inputValue(), 'Preserved draft');
  assert.equal(await page.locator('#send').isDisabled(), true);
  assert.equal(traffic.calls.filter(({ method }) => method === 'session/start').length, 0);
  await page.getByRole('button', { name: '核对并清除记录' }).click();
  const dialog = page.getByRole('alertdialog');
  await dialog.waitFor();
  assert.match(await dialog.innerText(), /legacy-session/);
  await dialog.getByRole('button', { name: '取消' }).click();
  assert.equal(await page.locator('#send').isDisabled(), true);
  await page.getByRole('button', { name: '核对并清除记录' }).click();
  await dialog.getByRole('button', { name: '确认清除' }).click();
  await dialog.waitFor({ state: 'hidden' });
  await page.waitForFunction(() => !document.querySelector('#send')?.disabled);
  assert.equal(await input.inputValue(), 'Preserved draft');
  assert.equal(traffic.calls.filter(({ method }) => method === 'session/start').length, 0);
  await page.close();
  console.log('Legacy creation confirmation preserves draft and never replays');
} finally {
  await browser.close();
  await server.close();
}
