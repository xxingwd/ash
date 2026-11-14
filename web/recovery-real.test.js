import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  clickNewSession,
  readRecoveryRecords,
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
          if (request.method === 'session/create') creation = request.params;
          if (request.method === 'session/send') {
            assert.ok(creation, 'The real session is created before submitting its first input');
            sent = request;
            identity = await readRecoveryValue(first, `ash.uncertain.${creation.session_id}`);
            assert.equal(identity.id, request.params.message_id);
            assert.equal(identity.branch, request.params.branch_id);
            assert.deepEqual(identity.input, request.params.input);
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
  assert.equal(await deadline(acknowledged.promise, 'the real session/send acknowledgement'), null);
  assert.equal((await readRecoveryValue(first, `ash.uncertain.${creation.session_id}`)).id, identity.id);
  await first.close();

  const recovered = await context.newPage();
  const confirmations = [];
  await recovered.routeWebSocket('**/rpc', (route) => {
    const server = route.connectToServer();
    route.onMessage((raw) => {
      const packet = JSON.parse(String(raw));
      for (const request of Array.isArray(packet) ? packet : [packet])
        if (request.method === 'session/send') confirmations.push(request.params);
      server.send(raw);
    });
  });
  await recovered.goto(`${base}/sessions/${creation.session_id}`);
  await waitForApp(recovered);
  const pendingKey = `ash.uncertain.${creation.session_id}`;
  const draftKey = `ash.input.${creation.project_id}/${creation.session_id}`;
  await deadline(
    (async () => {
      for (;;) {
        const [pending, draft] = await readRecoveryRecords(recovered, [pendingKey, draftKey]);
        assert.equal(
          pending?.value === null,
          draft?.value === null,
          'A single readonly transaction never observes the old draft and submission cleared separately',
        );
        if (pending?.value === null && draft?.value === null) break;
        await recovered.evaluate(() => new Promise(requestAnimationFrame));
      }
    })(),
    'atomic recovery acknowledgement',
  );
  assert.equal(await recovered.locator('#message-input').inputValue(), '');
  assert.ok(confirmations.length > 0, 'Recovery verifies the persisted request against the real backend');
  for (const request of confirmations) assert.deepEqual(request, sent.params);
  const snapshot = await rpcCall(base, 'session/read', { session_id: creation.session_id });
  const users = snapshot.messages.filter((message) => message.role === 'user');
  assert.equal(users.length, 1, 'Recovery cannot create another user input');
  assert.equal(users[0].id, identity.id);
  console.log(
    'PASS DATA real backend: lost acknowledgement recovers the same MessageId and clears recovery atomically',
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
        if (['session/create', 'session/send'].includes(request.method)) staleWrites.push(request);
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
