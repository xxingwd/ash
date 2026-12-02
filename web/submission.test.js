import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  makeTurnSession,
  mockTurnRpc,
  turnFixture,
  waitForApp,
  readRecoveryValue,
  seedRecoveryAt,
  waitForRecoveryValue,
} from './test-helpers.js';
import { notify } from './test-fixtures/rpc.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5176';
const project = { id: 'p', directory: '/fixture', name: 'Fixture', archived: false };
const text = '需要确认的原始正文';
const input = { content: [{ kind: 'text', text }] };
let serial = 0;
const frame = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const gate = () => {
  let release;
  const promise = new Promise((resolve) => (release = resolve));
  return { promise, release };
};

async function scenario({
  name,
  restored = true,
  storedMode = 'followup',
  branch: requestedBranch,
  outcome = 'success',
  slow = false,
  firstUnknown = false,
}) {
  const context = await browser.newContext();
  const page = await context.newPage();
  const session = makeTurnSession(`submission-session-${++serial}`, project.id);
  const pending = {
    id: `submission-item-${serial}`,
    session: session.id,
    branch: session.selected_branch_id,
    text,
    input,
    mode: 'followup',
  };
  const branch = requestedBranch ?? pending.branch;
  page.setDefaultTimeout(10000);
  const delayed = gate();
  let started;
  const sending = new Promise((resolve) => (started = resolve));
  let calls = 0;
  const requests = [];
  let itemId = pending.id;
  const snapshot = (scope, includeItem) => {
    const value = turnFixture(
      scope,
      [project],
      [session],
      includeItem && scope.kind === 'session' ? text : undefined,
    );
    if (value.history?.items.length) {
      value.history.items[0].id = itemId;
      value.history.items[0].body.source = { kind: 'user' };
      value.history.items[0].body.submission = {
        original_branch_id: branch,
        original_mode: storedMode,
        queue_order: '1',
        created_at: session.created_at,
      };
    }
    return value;
  };
  const publishBaseline = (sockets) => {
    const scope = { kind: 'session', session_id: session.id };
    sockets.metadata.seed(snapshot(scope, true));
    for (const socket of sockets)
      for (let i = 0; i < 3; i++)
        notify(socket, 'event', { scope, event: { kind: 'history_changed', session_id: session.id } });
  };
  await page.addInitScript(
    ({ session }) => {
      localStorage.setItem('ash.last-session', JSON.stringify({ id: session.id }));
    },
    { session },
  );
  const sockets = await mockTurnRpc(page, async (call, _socket, rpcState) => {
    switch (call.method) {
      case 'model/list':
        return { current: '', choices: [] };
      case 'terminal/list':
        return [];
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe': {
        const scope = call.params.scope;
        rpcState.seed(snapshot(scope, restored));
        return null;
      }
      case 'session/send': {
        calls++;
        if (!restored && calls === 1) itemId = call.params.input_item_id;
        requests.push(call.params);
        started();
        if (slow) await delayed.promise;
        if (outcome === 'conflict' || call.params.branch_id !== branch || call.params.mode !== storedMode)
          throw Object.assign(new Error('fixture identity conflict'), { kind: 'Conflict' });
        if (outcome === 'unknown' || (firstUnknown && calls === 1))
          throw Object.assign(new Error('fixture outcome unknown'), { kind: 'OutcomeUnknown' });
        return null;
      }
      default:
        throw new Error(`Unexpected RPC ${call.method}`);
    }
  });
  try {
    if (restored) await seedRecoveryAt(page, base, [[`ash.uncertain.${session.id}`, pending]]);
    await page.goto(base);
    await waitForApp(page);
    if (restored) publishBaseline(sockets);
    if (!restored) {
      await page.locator('#message-input').fill(text);
      await page.locator('#message-input').press('Enter');
    }
    await Promise.race([
      sending,
      new Promise((_, reject) => setTimeout(() => reject(new Error(`${name}: send timeout`)), 12000).unref()),
    ]);
    if (slow) {
      publishBaseline(sockets);
      await frame(page);
      assert.equal(calls, 1, `${name}: repeated baselines while sending do not cause a second send`);
      assert.equal(await page.locator('#message-input').inputValue(), text);
      delayed.release();
    }
    if (outcome === 'unknown') {
      await page.getByText('fixture outcome unknown', { exact: false }).waitFor();
      publishBaseline(sockets);
      await frame(page);
      assert.equal(calls, 1, `${name}: unknown verification is not retried on later updates`);
      assert.ok(await readRecoveryValue(page, `ash.uncertain.${session.id}`));
      assert.equal(await page.locator('#message-input').inputValue(), text);
    } else if (outcome === 'conflict' || pending.branch !== branch || pending.mode !== storedMode) {
      await page.getByText('fixture identity conflict', { exact: false }).waitFor();
      assert.equal(await readRecoveryValue(page, `ash.uncertain.${session.id}`), null);
      assert.equal(
        await page.locator('#message-input').inputValue(),
        text,
        `${name}: conflict preserves the draft`,
      );
    } else {
      await waitForRecoveryValue(page, `ash.uncertain.${session.id}`, (value) => value === null);
      await page.waitForFunction(() => document.querySelector('#message-input')?.value === '');
      assert.equal(calls, firstUnknown ? 2 : 1);
    }
    for (const request of requests)
      assert.deepEqual(request, {
        branch_id: pending.branch,
        input_item_id: itemId,
        input,
        mode: pending.mode,
      });
    console.log(`PASS ${name}`);
  } finally {
    delayed.release();
    await context.close();
  }
}

try {
  await scenario({ name: 'same ID and body, different branch', branch: 'other-branch' });
  await scenario({ name: 'same ID and body, different original mode', storedMode: 'steer' });
  await scenario({ name: 'slow confirmation and repeated updates', slow: true });
  await scenario({ name: 'unknown confirmation does not loop', outcome: 'unknown' });
  await scenario({ name: 'normal send with baseline in flight', restored: false, slow: true });
  await scenario({
    name: 'unknown send with an already received baseline',
    restored: false,
    slow: true,
    firstUnknown: true,
  });
} finally {
  await browser.close();
}
