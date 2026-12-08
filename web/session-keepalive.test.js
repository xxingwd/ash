import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { makeTurnSession, mockTurnRpc, turnFixture, waitForApp } from './test-helpers.js';

const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false, watch: { ignored: ['**/*'] } },
});
const project = { id: 'keepalive', directory: '/fixture', name: 'Keepalive', archived: false };
const sessions = 'ABCDEFG'
  .split('')
  .map((name) =>
    makeTurnSession(`keepalive-${name.toLowerCase()}`, project.id, { title: `Session ${name}` }),
  );
const body = (session) => `Transcript for ${session.title}`;
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  page.setDefaultTimeout(6000);
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await page.route('**/api/**', (route) => route.fulfill({ json: {} }));
  const traffic = await mockTurnRpc(page, async ({ method, params }, _socket, metadata) => {
    switch (method) {
      case 'model/list':
        return { current: 'fixture/coding', choices: [] };
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe': {
        const session = sessions.find((item) => item.id === params.scope.session_id);
        const fixture = turnFixture(params.scope, [project], sessions, session && body(session));
        if (session?.id === sessions[0].id) {
          fixture.history.items[0].body.content[0].text +=
            '\n\n' + Array.from({ length: 40 }, (_, index) => `Reading position ${index}`).join('\n\n');
        }
        metadata.seed(fixture);
        return null;
      }
      default:
        throw new Error(`Unexpected RPC ${method}`);
    }
  });
  const count = (method, session) =>
    traffic.calls.filter(
      (call) =>
        call.method === method &&
        (method === 'subscription/subscribe'
          ? call.params.scope.session_id === session.id
          : call.params.session_id === session.id),
    ).length;
  const checkPane = async (session) => {
    await page.locator('#conversation').getByText(body(session), { exact: true }).waitFor();
    assert.equal(await page.locator('#conversation').count(), 1, 'Only the active conversation is attached');
    for (const other of sessions.filter((item) => item !== session)) {
      assert.equal(await page.locator('#conversation').getByText(body(other), { exact: true }).count(), 0);
    }
  };
  const open = async (session) => {
    await page.locator(`[data-sidebar-projects] .session-row[data-session="${session.id}"]`).click();
    await checkPane(session);
  };

  const [a, b, c, d, e, f, g] = sessions;
  await page.goto(`${server.resolvedUrls.local[0]}sessions/${a.id}`, {
    waitUntil: 'domcontentloaded',
    timeout: 30000,
  });
  await waitForApp(page);
  await checkPane(a);
  const more = page.locator('[data-sidebar-projects] .more-sessions');
  if (await more.isVisible()) await more.click();
  const originalA = await page.locator('#conversation').getByText(body(a), { exact: true }).elementHandle();
  const readsA = count('session/history', a);
  const subscriptionsA = count('subscription/subscribe', a);
  assert.equal(readsA, 1);
  assert.equal(subscriptionsA, 1);

  const anchor = await page
    .locator('#conversation')
    .getByText('Reading position 20', { exact: true })
    .elementHandle();
  const position = await anchor.evaluate(async (node) => {
    const host = node.closest('#conversation');
    host.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -100 }));
    host.scrollTop += node.getBoundingClientRect().top - host.getBoundingClientRect().top - 120;
    await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    return {
      top: host.scrollTop,
      anchor: node.getBoundingClientRect().top - host.getBoundingClientRect().top,
    };
  });
  assert.ok(position.top > 0, 'Fixture provides a nonzero reading position');

  await open(b);
  assert.equal(
    await originalA.evaluate((node) => node.isConnected),
    false,
    'Inactive transcript is detached',
  );
  const originalB = await page.locator('#conversation').getByText(body(b), { exact: true }).elementHandle();
  await open(a);
  assert.ok(await originalA.evaluate((node) => node.isConnected && node.closest('#conversation')));
  const restored = await anchor.evaluate((node) => {
    const host = node.closest('#conversation');
    return {
      connected: node.isConnected,
      top: host.scrollTop,
      anchor: node.getBoundingClientRect().top - host.getBoundingClientRect().top,
    };
  });
  assert.ok(restored.connected, 'Reading anchor retains its identity');
  assert.ok(Math.abs(restored.top - position.top) <= 1, 'Reading scroll offset is restored');
  assert.ok(Math.abs(restored.anchor - position.anchor) <= 1, 'Reading anchor retains its viewport position');
  assert.equal(count('session/history', a), readsA, 'Retained transcript does not reload history');
  assert.equal(
    count('subscription/subscribe', a),
    subscriptionsA,
    'Retained transcript does not resubscribe',
  );

  // A, B, C, D, E, F fill all six slots. Touch B so FIFO and LRU differ.
  for (const session of [b, c, d, e, f, b]) await open(session);
  assert.ok(await originalB.evaluate((node) => node.isConnected));
  const readsB = count('session/history', b);
  const subscriptionsB = count('subscription/subscribe', b);
  assert.equal(readsB, 1);
  assert.equal(subscriptionsB, 1);
  await open(g);
  await open(b);
  assert.ok(await originalB.evaluate((node) => node.isConnected), 'Recently touched B survives overflow');
  assert.equal(count('session/history', b), readsB);
  assert.equal(count('subscription/subscribe', b), subscriptionsB);

  await open(a);
  assert.equal(
    await originalA.evaluate((node) => node.isConnected),
    false,
    'Least recently used A was evicted',
  );
  assert.equal(count('session/history', a), readsA + 1, 'Evicted transcript reloads history');
  assert.equal(count('subscription/subscribe', a), subscriptionsA + 1, 'Evicted transcript resubscribes');
  assert.deepEqual(errors, []);
  console.log('PASS primary transcript keepalive preserves DOM and evicts the least recently used session');
} finally {
  await browser?.close();
  await server.close();
}
