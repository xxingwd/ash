import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { conversationTurn, messageItem, mockTurnConversation, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  const page = await browser.newPage({
    viewport: process.env.ASH_WEB_TEST_MOBILE ? { width: 375, height: 812 } : { width: 1440, height: 960 },
  });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const turn = conversationTurn('received-turn');
  const input = (id, position, text, original_mode) =>
    messageItem(turn.id, id, position, text, {
      source: { kind: 'user' },
      submission: {
        original_branch_id: turn.branch_id,
        original_mode,
        queue_order: String(position + 1),
        created_at: turn.created_at,
      },
    });
  const items = [
    input('input-a', 0, 'Initial input A', 'followup'),
    messageItem(turn.id, 'before', 1, 'Output before receiving B'),
    input('input-b', 2, 'Received input B', 'steer'),
    messageItem(turn.id, 'after', 3, 'Output after receiving B'),
  ];
  const { sockets } = await mockTurnConversation(page, { turns: [turn], items });
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5176');
  await waitForApp(page);
  const entry = page.locator('[data-turn="received-turn"]');
  await entry.getByRole('button', { name: '展开执行过程', exact: true }).click();
  const bubble = entry.locator('.user-step').filter({ has: page.locator('[data-item="input-b"]') });
  await bubble.waitFor();
  assert.match(await bubble.innerText(), /补充\s+Received input B/);
  assert.deepEqual(
    await entry.locator('[data-item]').evaluateAll((nodes) => nodes.map((node) => node.dataset.item)),
    ['input-a', 'before', 'input-b', 'after'],
  );
  assert.equal(
    await bubble.getByRole('button', { name: '撤回输入', exact: true }).count(),
    0,
    'A received supplement cannot be withdrawn',
  );
  assert.equal(sockets.calls.filter(({ method }) => method === 'session/edit').length, 0);
  assert.deepEqual(errors, []);
  console.log('Received supplement stays in Item order without a withdraw action');
} finally {
  await browser.close();
}
