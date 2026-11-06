import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeBranch, makeMessage, makeSession, mockRpc, textPart, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const errors = [],
    calls = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const project = { id: 'paged-project', name: '分页检查', directory: '/fixture/paged', archived: false };
  const session = makeSession('paged-session', project.id);
  const history = Array.from({ length: 85 }, (_, i) =>
    makeMessage(
      `m-${i}`,
      session.id,
      [
        textPart(
          `p-${i}`,
          Array.from({ length: 6 }, () => `消息 ${i} ${'阅读位置与选区保留。'.repeat(16)}`).join('\n\n'),
        ),
      ],
      { parent_id: i ? `m-${i - 1}` : null },
    ),
  );
  let serial = 0,
    rangeSerial = 0;
  function range(messages) {
    const start = history.findIndex((message) => message.id === messages[0]?.id);
    return {
      range_id: `range-${++rangeSerial}`,
      start_depth: start,
      branch_id: session.selected_branch_id,
      path_head: history.at(-1).id,
      message_ids: messages.map((message) => message.id),
      before: start > 0 ? messages[0].id : null,
      after: start + messages.length < history.length ? messages.at(-1).id : null,
    };
  }
  await page.addInitScript(
    ({ project, session }) =>
      localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id })),
    { project, session },
  );
  await mockRpc(page, (call, socket) => {
    calls.push(call);
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 10, instance_id: 'paging-fixture' };
      case 'model/list':
        return { current: '', choices: [] };
      case 'subscription/unsubscribe':
      case 'subscription/releaseRange':
        return null;
      case 'subscription/subscribe': {
        const scope = call.params.scope,
          messages = scope.kind === 'session' ? history.slice(-(call.params.history_limit ?? 20)) : [];
        return {
          subscription_id: String(++serial),
          snapshot: {
            scope,
            projects: scope.kind === 'projects' ? [project] : [],
            sessions: scope.kind === 'projects' ? [] : [session],
            branches: scope.kind === 'session' ? [makeBranch(session.id, history.at(-1).id)] : [],
            messages,
            history: scope.kind === 'session' ? range(messages) : null,
          },
        };
      }
      case 'session/history': {
        const position = call.params.position;
        assert.equal(position.kind, 'before');
        const end = history.findIndex((message) => message.id === position.message_id);
        const messages = history.slice(Math.max(0, end - call.params.limit), end);
        // Deliver the page before acceptance to exercise the real shared request registry.
        socket.send(
          JSON.stringify({
            jsonrpc: '2.0',
            method: 'page',
            params: {
              subscription_id: call.params.subscription_id,
              request_id: call.params.request_id,
              page: {
                kind: 'history',
                range: range(messages),
                messages: messages.map((message) => ({
                  ...message,
                  parts: message.parts.map((part) => ({ ...part, durability: 'confirmed' })),
                })),
              },
            },
          }),
        );
        return null;
      }
      default:
        throw new Error(`Unexpected ${call.method}`);
    }
  });
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  const list = page.locator('#conversation .conversation-list');
  await page.waitForFunction(
    () => document.querySelector('#conversation .conversation-list')?.dataset.messageCount === '5',
  );
  assert.equal(await page.locator('#message-m-0').count(), 0);
  assert.equal(calls.filter((call) => call.method === 'session/history').length, 0);
  assert.equal(
    calls.find((call) => call.method === 'subscription/subscribe' && call.params.scope.kind === 'session')
      .params.history_limit,
    5,
  );
  const paragraph = page.locator('#message-m-84 .markdown p').first();
  const node = await paragraph.elementHandle();
  await paragraph.evaluate((node) => {
    const range = document.createRange();
    range.setStart(node.firstChild, 0);
    range.setEnd(node.firstChild, 4);
    const selection = getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
    window.pagedSelection = selection.toString();
    window.pagedAnchor = selection.anchorNode;
  });
  await page.getByRole('button', { name: '更早的记录', exact: true }).evaluate((node) => node.click());
  await page.waitForFunction(
    () => document.querySelector('#conversation .conversation-list')?.dataset.messageCount === '10',
  );
  assert.equal(await list.getAttribute('data-first-message'), 'm-75');
  assert.ok(await node.evaluate((node) => node.isConnected));
  assert.ok(
    await page.evaluate(
      () =>
        getSelection().anchorNode === window.pagedAnchor &&
        getSelection().toString() === window.pagedSelection,
    ),
  );
  assert.equal(calls.filter((call) => call.method === 'session/history').length, 1);
  assert.deepEqual(errors, []);
  console.log(
    'PASS production pagination: initial 5, adjacent previous page, page before acceptance, stable nodes and selection',
  );
} finally {
  await browser.close();
}
