import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { makeTurnSession, mockTurnRpc, turnFixture, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1200, height: 860 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));

const project = {
  id: 'promotion-project',
  directory: '/fixture/promotion',
  name: 'Promotion',
  archived: false,
};
const source = makeTurnSession('promotion-a', project.id, {
  title: '来源会话',
  active_turn_id: 'promotion-run',
  queued: 1,
  dispatch_enabled: true,
});
const other = makeTurnSession('promotion-b', project.id, { title: '其他会话' });
const pending = {
  id: 'promotion-input',
  turn_id: 'promotion-pending',
  position: 0,
  durability: 'confirmed',
  body: {
    kind: 'message',
    source: { kind: 'user' },
    content: [{ kind: 'text', text: '补充当前任务', truncated: false }],
    submission: {
      original_branch_id: source.selected_branch_id,
      original_mode: 'followup',
      queue_order: '1',
      created_at: source.created_at,
    },
    reply_to: null,
    has_detail: false,
  },
};
const pendingTurn = {
  id: pending.turn_id,
  session_id: source.id,
  branch_id: source.selected_branch_id,
  created_at: source.created_at,
  state: { kind: 'pending', first_item: pending.id },
  has_output: false,
};
const promotions = [];

await page.addInitScript(
  ({ source }) => localStorage.setItem('ash.last-session', JSON.stringify({ id: source.id })),
  { source },
);

await mockTurnRpc(
  page,
  async (call, _socket, rpcState) => {
    switch (call.method) {
      case 'model/list':
        return { current: '', choices: [] };
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe': {
        const scope = call.params.scope;

        const snapshot = turnFixture(scope, [project], [source, other]);
        rpcState.seed(snapshot);
        return null;
      }
      case 'session/queue':
        return {
          branch_id: call.params.branch_id,
          after: call.params.after ?? null,
          turns: call.params.session_id === source.id ? [pendingTurn] : [],
          items: call.params.session_id === source.id ? [pending] : [],
          next: null,
        };
      case 'session/promote': {
        const request = { params: call.params };
        request.settled = new Promise((resolve, reject) => {
          request.resolve = resolve;
          request.reject = reject;
        });
        promotions.push(request);
        await request.settled;
        return {};
      }
      default:
        throw new Error(`Unexpected promotion RPC: ${call.method}`);
    }
  },
  { queue: true },
);

const frame = () =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const until = async (predicate, message) => {
  for (let attempt = 0; attempt < 200; attempt++) {
    if (predicate()) return;
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  throw new Error(message);
};
const nextPromotion = (count) =>
  until(() => promotions.length > count, `Promotion ${count + 1} did not start`);
const entry = () => page.locator('[data-pending-entry="promotion-input"]');
const promote = () => entry().getByRole('button', { name: '补充当前任务', exact: true });

try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  // Observe the actual RPC settlement, not just the fixture sending a response.
  await page.evaluate(async () => {
    const { rpc } = await import('/src/rpc.ts');
    window.promotionFailures = [];
    const call = rpc.call.bind(rpc);
    rpc.call = (method, ...args) => {
      const result = call(method, ...args);
      if (method === 'session/promote')
        void result.catch((error) => window.promotionFailures.push(error.message));
      return result;
    };
  });

  await promote().click();
  await nextPromotion(0);
  assert.deepEqual(promotions[0].params, {
    branch_id: `${source.id}-branch`,
    input_item_id: pending.id,
    turn_id: source.active_turn_id,
  });

  await page.evaluate(() => {
    history.pushState({}, '', '/sessions/promotion-b');
    dispatchEvent(new PopStateEvent('popstate'));
  });
  await page.locator('.conversation-pane[data-session="promotion-b"]').waitFor();
  await page.locator('#message-input').fill('其他会话的草稿');
  const otherInput = await page.locator('#message-input').elementHandle();

  promotions[0].reject(Object.assign(new Error('迟到的提升失败'), { kind: 'Conflict' }));
  await page.waitForFunction(() => window.promotionFailures.includes('迟到的提升失败'));
  await frame();
  assert.equal(
    await page.locator('#notice-text').textContent(),
    '',
    'A rejection after switching to B does not surface in B',
  );
  assert.equal(
    await page.locator('#notice').evaluate((node) => node.classList.contains('hidden')),
    true,
    'No notice is shown in the unrelated session',
  );
  assert.ok(await otherInput.evaluate((node) => node.isConnected), 'B keeps its composer node');
  assert.equal(await page.locator('#message-input').inputValue(), '其他会话的草稿', 'B keeps its draft');
  await page.locator('.conversation-pane[data-session="promotion-b"]').waitFor();

  await page.evaluate(() => {
    history.pushState({}, '', '/sessions/promotion-a');
    dispatchEvent(new PopStateEvent('popstate'));
  });
  await entry().waitFor();
  assert.equal(await promote().isEnabled(), true, 'A failed promotion is available for retry');

  await promote().click();
  await nextPromotion(1);
  assert.equal(promotions.length, 2, 'Retry sends one new promotion');
  promotions[1].reject(Object.assign(new Error('原执行已结束'), { kind: 'Conflict' }));
  await page.locator('#notice-text').filter({ hasText: '原执行已结束' }).waitFor();
  assert.equal(await page.locator('#notice').isVisible(), true, 'A failure remains visible in its own view');
  await page.locator('#dismiss-notice').click();
  await page.locator('#notice').waitFor({ state: 'hidden' });
  assert.equal(await promote().isEnabled(), true, 'A failed promotion remains retryable');

  await promote().click();
  await nextPromotion(2);
  assert.equal(promotions.length, 3, 'A second retry sends exactly one more promotion');
  promotions[2].resolve(true);
  await page.waitForFunction(
    () => !document.querySelector('[data-pending-entry="promotion-input"] .pending-promote')?.disabled,
  );
  assert.equal(await entry().count(), 1, 'An accepted promotion remains queued until consumed');
  assert.equal(await page.locator('#message-input').inputValue(), '', 'A keeps its unchanged empty draft');
  assert.deepEqual(errors, []);
  console.log('Promotion notice ownership, same-origin failure, retry and unrelated-view preservation pass');
} finally {
  await browser.close();
}
