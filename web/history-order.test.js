import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeBranch, makeMessage, makeSession, mockRpc, textPart, waitForApp } from './test-helpers.js';

const url = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [],
  calls = [];
page.on('pageerror', (error) => errors.push(error.message));

const project = {
  id: 'history-order-project',
  name: '历史顺序',
  directory: '/fixture/history-order',
  archived: false,
};
const session = makeSession('order-session', project.id, { title: '超过二十条的会话' });
const other = makeSession('order-other', project.id, { title: '切换离开' });
const liveCount = 22;
const snapshotLimit = 20;
const history = Array.from({ length: liveCount }, (_, index) =>
  makeMessage(
    `live-${index}`,
    session.id,
    [
      textPart(
        `part-${index}`,
        Array.from({ length: 8 }, () => `现场 ${index} ${'占满阅读区以免补页。'.repeat(18)}`).join('\n\n'),
      ),
    ],
    {
      parent_id: index ? `live-${index - 1}` : null,
      role: index % 2 ? 'assistant' : 'user',
      ...(index % 2
        ? {}
        : {
            execution: null,
            queue_order: String(index),
            queue: { kind: 'claimed', by: `live-${index + 1}` },
          }),
    },
  ),
);
const otherMessage = makeMessage('other-live', other.id, [textPart('other-part', '另一个会话的正文')]);
const recent = history.slice(-snapshotLimit);
const head = () => history.at(-1);
let serial = 0,
  detailId,
  branchHead = null;

function historyRange(messages, pathHead = head().id) {
  const start = history.findIndex((message) => message.id === messages[0]?.id);
  return {
    range_id: `order-range-${++serial}`,
    branch_id: session.selected_branch_id,
    path_head: pathHead,
    start_depth: Math.max(0, start),
    message_ids: messages.map((message) => message.id),
    before: start > 0 ? messages[0].id : null,
    after: null,
  };
}

function publish(socket, event) {
  if (!detailId) throw new Error('Session observation is not installed');
  socket.send(
    JSON.stringify({
      jsonrpc: '2.0',
      method: 'event',
      params: { subscription_id: detailId, event },
    }),
  );
}

await page.addInitScript(() => localStorage.removeItem('ash.last-session'));
const sockets = await mockRpc(page, (call, socket) => {
  calls.push(call);
  switch (call.method) {
    case 'initialize':
      return { protocol_version: 11, instance_id: 'history-order' };
    case 'model/list':
      return { current: '', choices: [] };
    case 'subscription/unsubscribe':
      if (call.params.subscription_id === detailId) detailId = undefined;
      return null;
    case 'subscription/releaseRange':
      return null;
    case 'subscription/subscribe': {
      const scope = call.params.scope;
      const id = String(++serial);
      const returning = scope.session_id === session.id;
      if (returning) detailId = id;
      const messages =
        scope.kind !== 'session' ? [] : returning ? (branchHead ? recent : []) : [otherMessage];
      const currentHead = returning ? branchHead : otherMessage.id;
      return {
        subscription_id: id,
        snapshot: {
          scope,
          projects: scope.kind === 'projects' ? [project] : [],
          sessions: scope.kind === 'projects' ? [] : [session, other],
          branches:
            scope.kind === 'session' && currentHead ? [makeBranch(scope.session_id, currentHead)] : [],
          messages,
          history:
            scope.kind !== 'session' || !currentHead
              ? null
              : returning
                ? historyRange(messages, currentHead)
                : {
                    range_id: `other-${++serial}`,
                    branch_id: other.selected_branch_id,
                    path_head: otherMessage.id,
                    start_depth: 0,
                    message_ids: [otherMessage.id],
                    before: null,
                    after: null,
                  },
        },
      };
    }
    default:
      throw new Error(`Unexpected ${call.method}`);
  }
});

const frames = () =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const slotOrder = () =>
  page
    .locator('#conversation .conversation-slot')
    .evaluateAll((nodes) => nodes.map((node) => node.dataset.messageKey));
async function deliver(message) {
  branchHead = message.id;
  for (const socket of sockets) {
    publish(socket, { kind: 'branch', branch: makeBranch(session.id, message.id) });
    publish(socket, { kind: 'message_baseline', range_id: `live-${message.id}`, message });
  }
  await frames();
}

try {
  await page.goto(url);
  await waitForApp(page);
  await page.locator('#conversation[data-session=""]').waitFor();
  assert.equal(await page.locator('#conversation .conversation-slot').count(), 0, 'Start with empty history');

  await page.locator(`.session-row[data-session="${session.id}"]`).first().click();
  await page.locator('#conversation[data-session="order-session"]').waitFor();
  await page.locator('.draft-welcome').waitFor();
  assert.equal(await slotOrder().then((keys) => keys.length), 0, 'Opening the session still has no history');

  for (const message of history) await deliver(message);
  await page.locator('#message-live-21').waitFor();
  await page.waitForFunction(
    () => document.querySelector('#conversation .conversation-list')?.dataset.messageCount === '22',
  );
  assert.deepEqual(
    await slotOrder(),
    history.map((message) => message.id),
    'Live baselines stay in path order',
  );
  assert.equal(
    (await page.locator('#scroll-bottom').getAttribute('class'))?.split(' ').includes('hidden'),
    true,
    'Stay following the tail while live messages arrive',
  );

  await page.locator(`.session-row[data-session="${other.id}"]`).first().click();
  await page.locator('#message-other-live').waitFor();
  assert.equal(await page.locator('#conversation').getAttribute('data-session'), other.id);
  assert.deepEqual(await slotOrder(), ['other-live'], 'Switching away replaces the transcript');

  await page.locator(`.session-row[data-session="${session.id}"]`).first().click();
  await page.locator('#message-live-21').waitFor();
  await page.waitForFunction(
    () => document.querySelector('#conversation .conversation-list')?.dataset.messageCount === '22',
  );
  const keys = await slotOrder();
  assert.deepEqual(
    keys,
    history.map((message) => message.id),
    JSON.stringify(keys),
  );
  assert.equal(new Set(keys).size, keys.length, 'Cached older inputs are not duplicated');
  assert.deepEqual(keys.slice(0, 2), ['live-0', 'live-1']);
  assert.deepEqual(
    keys.slice(-snapshotLimit),
    recent.map((message) => message.id),
  );
  assert.equal(
    calls.filter((call) => call.method === 'session/history').length,
    0,
    'Following the tail does not page; the latest-20 snapshot orders the cached ancestors',
  );
  assert.equal(await page.getByRole('button', { name: '补齐这段历史' }).count(), 0);
  assert.deepEqual(errors, []);
  console.log(
    'PASS history order: empty start, 22 live baselines, switch away and back keeps cached ancestors before the latest 20, no duplicate slots, no history page',
  );
} finally {
  await browser.close();
}
