import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeSession, makeMessage, makeBranch, textPart, mockRpc, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage();
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = { id: 'p', directory: '/fixture', name: 'Fixture', archived: false };
const session = makeSession('s', project.id);
const receipt = { id: 'receipt', body: { kind: 'received', input_ids: ['user', 'agent'] } };
const receipt2 = { id: 'receipt2', body: { kind: 'received', input_ids: ['user2'] } };
const steps = (prefix) =>
  Array.from({ length: 60 }, (_, index) => ({
    id: `${prefix}-${index}`,
    body: { kind: 'reasoning', text: `${prefix} ${index}`, elapsed_seconds: 1, finished: true },
  }));
const output = makeMessage(
  'out',
  session.id,
  [
    textPart('before', '接收前过程'),
    ...steps('first'),
    receipt,
    textPart('between', '接收间过程'),
    ...steps('second'),
    receipt2,
    ...steps('third'),
    textPart('final', '最终回复'),
  ],
  {
    user_receipts: [
      { part_id: 'receipt', position: 61, input_ids: ['user'] },
      { part_id: 'receipt2', position: 123, input_ids: ['user2'] },
    ],
  },
);
const child = makeSession('child', project.id, {
  parent_id: session.id,
  root_id: session.id,
  name: 'reviewer',
});
const user = makeMessage('user', session.id, [textPart('user-text', '用户补充\n第二行')], {
  role: 'user',
  mode: 'steer',
});
const user2 = makeMessage('user2', session.id, [textPart('user2-text', '第二次补充')], {
  role: 'user',
  mode: 'steer',
});
const agent = makeMessage('agent', session.id, [textPart('agent-text', '子任务消息')], {
  role: 'user',
  mode: 'inject',
  execution: null,
  origin: { kind: 'agent', source: { session_id: child.id, message_id: 'send', part_id: 'tool' } },
});
const inputs = new Map([user, user2, agent].map((message) => [message.id, message]));
let calls = 0;
await page.addInitScript(
  ({ project, session }) =>
    localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id })),
  { project, session },
);
const sockets = await mockRpc(page, (call) => {
  switch (call.method) {
    case 'initialize':
      return { protocol_version: 11, instance_id: 'receipt-fixture' };
    case 'model/list':
      return { current: '', choices: [] };
    case 'subscription/unsubscribe':
      return null;
    case 'subscription/subscribe': {
      const scope = call.params.scope;
      return {
        subscription_id: JSON.stringify(scope),
        snapshot: {
          scope,
          projects: scope.kind === 'projects' ? [project] : [],
          sessions: scope.kind === 'projects' ? [] : [session, child],
          messages: scope.kind === 'session' ? [output] : [],
          branches: scope.kind === 'session' ? [makeBranch(session.id, output.id)] : [],
        },
      };
    }
    case 'session/inputs':
      calls++;
      assert.equal(call.params.session_id, session.id);
      return call.params.input_ids.map((id) => {
        const message = inputs.get(id);
        assert.ok(message, id);
        return sockets.messageView(message);
      });
    default:
      throw new Error(`Unexpected RPC ${call.method}`);
  }
});
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5176');
  await waitForApp(page);
  const navigate = async (path) => {
    await page.evaluate((path) => {
      history.pushState({}, '', path);
      dispatchEvent(new PopStateEvent('popstate'));
    }, path);
  };
  const savedReading = () =>
    page.evaluate(async () => {
      const { readingFor } = await import('/src/pane-state.ts');
      const message = readingFor('primary', 'p/s').messages.get('out');
      return {
        interacted: message?.processInteracted,
        process: message?.process,
      };
    });
  const bubble = page.locator('.user-step').filter({ has: page.locator('[data-input="user"]') });
  await bubble.waitFor({ state: 'attached' });
  assert.equal(await bubble.isVisible(), false, 'a folded steer stays hidden with the process');
  assert.ok(calls >= 1);
  const watchReceipt = async () => {
    const node = await bubble.elementHandle();
    await node.evaluate((node) => {
      const text = node.querySelector('[data-input="user"] .prose').lastChild;
      const range = document.createRange();
      range.selectNodeContents(text);
      getSelection().removeAllRanges();
      getSelection().addRange(range);
      window.receiptSelection = { text, start: 0, end: text.textContent.length };
      window.receiptRemovals = 0;
      new MutationObserver((records) => {
        for (const record of records)
          for (const removed of record.removedNodes)
            if (removed === node || removed.contains(node)) window.receiptRemovals++;
      }).observe(document.querySelector('#message-out'), { childList: true, subtree: true });
    });
    return node;
  };
  const saved = await watchReceipt();
  await page.getByRole('button', { name: '展开过程' }).evaluate((button) => button.click());
  await page.locator('[data-part="third-59"]').waitFor();
  assert.equal(await bubble.innerText(), '补充 用户补充\n第二行');
  assert.equal(await page.getByText('Agent 的内容', { exact: true }).isVisible(), false);
  const agentLink = page.locator('a.input-source', { hasText: 'reviewer' });
  await agentLink.waitFor();
  assert.equal(await agentLink.getAttribute('href'), '/sessions/child');
  assert.equal(await page.getByRole('button', { name: 'Agent 消息' }).count(), 0);
  assert.ok(await saved.evaluate((node) => node.isConnected), 'opening process preserves the user bubble');
  await navigate('/projects/p');
  await page.locator('#message-out').waitFor({ state: 'detached' });
  const untouched = await savedReading();
  assert.ok(untouched.process, 'disposing an open window saves its position');
  assert.equal(untouched.interacted, undefined, 'saving alone does not count as reader activity');
  await navigate('/sessions/s');
  await page.locator('[data-part="third-59"]').waitFor();
  await page.getByRole('button', { name: '更早的步骤' }).evaluate((button) => button.click());
  await page.locator('[data-part="second-59"]').waitFor();
  await navigate('/projects/p');
  await page.locator('#message-out').waitFor({ state: 'detached' });
  const paged = await savedReading();
  assert.equal(paged.interacted, true, 'earlier paging marks the process as reader-selected');
  assert.equal(paged.process?.following, false, 'pagination pauses that window');
  await navigate('/sessions/s');
  await page.locator('[data-part="second-59"]').waitFor();
  // The navigation intentionally remounts this message; observe the replacement receipt below.
  const returnedBubble = await watchReceipt();
  while (!(await page.locator('[data-part="before"]').count())) {
    const count = await page.locator('#message-out .process-window [data-part]').count();
    await page.getByRole('button', { name: '更早的步骤' }).evaluate((button) => button.click());
    await page.waitForFunction(
      (previous) => document.querySelectorAll('#message-out .process-window [data-part]').length > previous,
      count,
    );
  }
  await page.getByText('接收间过程', { exact: true }).waitFor();
  const order = await page.locator('#message-out .transcript').evaluate((host) => {
    const selectors = [
      '[data-part="before"]',
      '[data-input="user"]',
      '[data-part="between"]',
      '[data-input="user2"]',
      '[data-part="final"]',
    ];
    return selectors
      .map((selector) => host.querySelector(selector))
      .every(
        (node, index, nodes) =>
          index === 0 ||
          !!(nodes[index - 1].compareDocumentPosition(node) & Node.DOCUMENT_POSITION_FOLLOWING),
      );
  });
  assert.ok(order, 'process and user inputs follow receipt positions');
  assert.ok(
    await returnedBubble.evaluate((node) => node.isConnected),
    'pagination preserves the user bubble',
  );
  assert.equal(
    await page.evaluate(() => window.receiptRemovals),
    0,
    'pagination never detaches the user bubble',
  );
  assert.equal(await page.evaluate(() => getSelection().toString()), '用户补充\n第二行');
  assert.ok(
    await page.evaluate(() => {
      const { text, start, end } = window.receiptSelection;
      const selection = getSelection();
      return (
        text.isConnected &&
        selection.anchorNode === text &&
        selection.focusNode === text &&
        selection.anchorOffset === start &&
        selection.focusOffset === end
      );
    }),
    'pagination retains the original text node and selection boundaries',
  );
  const ids = await page
    .locator('#message-out [data-part]')
    .evaluateAll((nodes) => nodes.map((node) => node.dataset.part));
  assert.equal(new Set(ids).size, ids.length, 'pagination does not duplicate process parts');
  const windows = page.locator('#message-out .process-window');
  assert.equal(await windows.count(), 1, 'receipts stay inside one process fold');
  assert.equal(
    await windows.locator('[data-input="user"], [data-input="user2"]').count(),
    2,
    'both steered inputs are inside the same fold',
  );
  await windows.evaluate(
    (node) =>
      new Promise((resolve) => {
        node.addEventListener('scroll', resolve, { once: true });
        node.dispatchEvent(new WheelEvent('wheel', { deltaY: -20, bubbles: true }));
        node.scrollTop = 260;
      }),
  );
  await page.waitForFunction(
    () => Math.abs(document.querySelector('#message-out .process-window').scrollTop - 260) < 2,
  );
  const savedPositions = await windows.evaluateAll((nodes) => nodes.map((node) => node.scrollTop));
  const anchor = await windows.first().evaluate((node) => {
    const top = node.getBoundingClientRect().top;
    const visible = [...node.querySelectorAll('[data-part]')].find(
      (part) => part.getBoundingClientRect().bottom > top,
    );
    return { id: visible.dataset.part, offset: visible.getBoundingClientRect().top - top };
  });
  await page.getByRole('button', { name: '收起过程' }).evaluate((button) => button.click());
  assert.equal(await windows.count(), 1, 'collapse keeps the steered input without a second fold');
  assert.equal(await page.locator('#message-out [data-part="before"]').count(), 0);
  assert.equal(await bubble.isVisible(), false, 'a folded steer is hidden while the process is collapsed');
  await navigate('/projects/p');
  await page.locator('#message-out').waitFor({ state: 'detached' });
  const collapsed = await savedReading();
  assert.equal(collapsed.interacted, true, 'saving on collapse retains the reader activity marker');
  assert.equal(collapsed.process?.top, savedPositions[0], 'collapse saves before removing the scrollport');
  assert.equal(collapsed.process?.anchor?.part_id, anchor.id);
  assert.equal(collapsed.process?.offset, anchor.offset);
  await navigate('/sessions/s');
  await page.getByRole('button', { name: '展开过程' }).evaluate((button) => button.click());
  await page.waitForFunction((expected) => {
    const node = document.querySelector('#message-out .process-window');
    return node && Math.abs(node.scrollTop - expected[0]) < 2;
  }, savedPositions);
  const restoredOffset = await windows
    .first()
    .evaluate(
      (node, id) =>
        node.querySelector(`[data-part="${id}"]`).getBoundingClientRect().top -
        node.getBoundingClientRect().top,
      anchor.id,
    );
  assert.ok(Math.abs(restoredOffset - anchor.offset) < 2, 'reopening restores the visible part and offset');
  assert.deepEqual(errors, []);
  console.log('Receipt process pagination, reader activity and collapse/reopen reading passed');
} finally {
  await browser.close();
}
