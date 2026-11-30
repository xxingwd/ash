import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  clickNewSession,
  readRecoveryValue,
  rpcCall,
  waitForApp,
  waitForRecoveryValue,
} from './test-helpers.js';

// Run only against the isolated browser_fixture backend, never the normal development service.
const base = process.env.ASH_WEB_TEST_URL;
assert.ok(base, 'Set ASH_WEB_TEST_URL to an isolated browser_fixture URL');
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
context.setDefaultTimeout(30000);
const errors = [];
context.on('page', (page) => page.on('pageerror', (error) => errors.push(error.message)));
const text = `DATA lost reply ${crypto.randomUUID()}`;
const acknowledged = Promise.withResolvers();
let creation;
let sent;
let identity;

async function deadline(promise, label) {
  let timer;
  try {
    return await Promise.race([
      promise,
      new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error(`Timed out waiting for ${label}`)), 30000);
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

try {
  const first = await context.newPage();
  await first.routeWebSocket('**/rpc', (route) => {
    const server = route.connectToServer();
    route.onMessage(async (raw) => {
      try {
        const packet = JSON.parse(String(raw));
        for (const request of Array.isArray(packet) ? packet : [packet]) {
          if (request.method === 'session/start') {
            creation = request.params;
            sent = request;
            identity = await readRecoveryValue(first, `ash.create.${creation.project_id}`);
            assert.deepEqual(identity, request.params);
          }
        }
        server.send(raw);
      } catch (error) {
        acknowledged.reject(error);
      }
    });
    server.onMessage((raw) => {
      if (!sent) {
        route.send(raw);
        return;
      }
      const packet = JSON.parse(String(raw));
      for (const response of Array.isArray(packet) ? packet : [packet])
        if (response.id === sent.id) {
          if (response.error) acknowledged.reject(new Error(response.error.message));
          else acknowledged.resolve(response.result);
        }
      // Simulate losing the acknowledgement and every push after submission, not a server rollback.
    });
  });
  await first.goto(base);
  await waitForApp(first);
  await clickNewSession(first);
  await first.locator('.model-trigger').waitFor();
  await first.locator('#message-input').fill(text);
  await first.locator('#send').click();
  const result = await deadline(acknowledged.promise, 'the real session/start acknowledgement');
  assert.equal(result.session_id, creation.session_id);
  assert.equal(result.input_item_id, creation.input_item_id);
  assert.deepEqual(await readRecoveryValue(first, `ash.create.${creation.project_id}`), identity);
  await first.close();

  const recovered = await context.newPage();
  const confirmations = [];
  await recovered.routeWebSocket('**/rpc', (route) => {
    const server = route.connectToServer();
    route.onMessage((raw) => {
      const packet = JSON.parse(String(raw));
      for (const request of Array.isArray(packet) ? packet : [packet])
        if (request.method === 'session/start') confirmations.push(request.params);
      server.send(raw);
    });
  });
  await recovered.goto(`${base}/projects/${creation.project_id}`);
  await waitForApp(recovered);
  assert.deepEqual(await readRecoveryValue(recovered, `ash.create.${creation.project_id}`), identity);
  assert.equal(confirmations.length, 0, 'Recovery never retries the request implicitly');
  await recovered.locator('#send').click();
  await recovered.waitForURL(`**/sessions/${creation.session_id}`);
  await waitForRecoveryValue(recovered, `ash.create.${creation.project_id}`, (value) => value === null);
  assert.equal(await recovered.locator('#message-input').inputValue(), '');
  assert.ok(confirmations.length > 0, 'Recovery verifies the persisted request against the real backend');
  for (const request of confirmations) assert.deepEqual(request, sent.params);
  const snapshot = await rpcCall(base, 'session/read', { session_id: creation.session_id });
  const users = snapshot.items.filter(
    (item) => item.body.kind === 'message' && item.body.source.kind === 'user',
  );
  assert.equal(users.length, 1, 'Recovery cannot create another user input');
  assert.equal(users[0].id, identity.input_item_id);
  console.log(
    'PASS DATA real backend: lost acknowledgement recovers the same Input ItemId and clears recovery atomically',
  );

  const projectUrl = `${base}/projects/${creation.project_id}`;
  await recovered.goto(projectUrl);
  await waitForApp(recovered);
  const stale = await context.newPage();
  const staleWrites = [];
  await stale.routeWebSocket('**/rpc', (route) => {
    const server = route.connectToServer();
    route.onMessage((raw) => {
      const packet = JSON.parse(String(raw));
      for (const request of Array.isArray(packet) ? packet : [packet])
        if (['session/create', 'session/start', 'session/send'].includes(request.method))
          staleWrites.push(request);
      server.send(raw);
    });
  });
  await stale.goto(projectUrl);
  await waitForApp(stale);
  const projectKey = `ash.input.${creation.project_id}/`;
  const winner = 'DATA real first-tab durable draft';
  const loser = 'DATA real stale-tab unsaved input';
  await recovered.locator('#message-input').fill(winner);
  await waitForRecoveryValue(recovered, projectKey, (value) => value?.text === winner);
  await stale.locator('#message-input').fill(loser);
  await stale.getByText(/其他页面已更新此恢复记录/).waitFor();
  assert.equal(await stale.locator('#message-input').inputValue(), loser);
  assert.equal((await readRecoveryValue(stale, projectKey)).text, winner);
  await stale.locator('#dismiss-notice').click();
  await stale.locator('#send').click();
  await stale.getByText(/其他页面已更新此恢复记录/).waitFor();
  assert.equal(staleWrites.length, 0, 'A conflicting draft save prevents real create/send RPCs');
  assert.equal(await stale.locator('#message-input').inputValue(), loser);
  assert.equal((await readRecoveryValue(stale, projectKey)).text, winner);
  assert.equal(await readRecoveryValue(stale, `ash.create.${creation.project_id}`), null);
  assert.deepEqual(errors, []);
  console.log(
    'PASS DATA real backend: stale-tab CAS preserves both local input and the winning durable draft without RPC',
  );
} finally {
  await context.close();
  await browser.close();
}
