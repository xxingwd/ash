import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  conversationItem,
  conversationTurn,
  makeTurnSession,
  messageItem,
  mockTurnConversation,
  turnSnapshot,
  waitForApp,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage();
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const sessionId = 's';
const noticeTurn = conversationTurn('notice-turn', { sessionId, hasOutput: false });
const taskTurn = conversationTurn('out', {
  sessionId,
  parent: { kind: 'end_of_turn', turn_id: noticeTurn.id },
});
const source = { kind: 'agent', source: { kind: 'turn', target: { session_id: 'root', turn_id: 'send' } } };
const submission = (mode, order) => ({
  original_branch_id: `${sessionId}-branch`,
  original_mode: mode,
  queue_order: String(order),
  created_at: taskTurn.created_at,
});
const items = [
  messageItem(noticeTurn.id, 'notice', 0, '状态更新', { source, submission: submission('inject', 1) }),
  messageItem(taskTurn.id, 'task', 0, '继续检查折叠', { source, submission: submission('followup', 2) }),
  conversationItem(taskTurn.id, 'thought', 1, {
    kind: 'reasoning',
    text: '先看代码',
    elapsed_seconds: 1,
    finished: true,
  }),
  messageItem(taskTurn.id, 'steer', 2, '补充一下', {
    source: { kind: 'user' },
    submission: submission('steer', 3),
  }),
  messageItem(taskTurn.id, 'final', 3, '最终回复'),
];
const project = {
  id: 'render-project',
  directory: '/fixture/render',
  name: 'Render fixture',
  archived: false,
};
const session = makeTurnSession(sessionId, project.id);
const sender = makeTurnSession('root', project.id, { name: 'planner' });
await mockTurnConversation(page, {
  id: sessionId,
  turns: [noticeTurn, taskTurn],
  items,
  handle(call) {
    if (call.method === 'subscription/subscribe' && call.params.scope.kind === 'project')
      return {
        subscription_id: 'sender-project',
        snapshot: turnSnapshot(call.params.scope, [project], [session, sender]),
      };
  },
});
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5176');
  await waitForApp(page);
  const taskBubble = page.locator('[data-item="task"]');
  await taskBubble.waitFor();
  assert.equal(await taskBubble.innerText(), 'planner 继续检查折叠');
  assert.equal(await taskBubble.locator('a.input-source').getAttribute('href'), '/sessions/root');
  const taskNode = await taskBubble.elementHandle();
  assert.ok(taskNode);
  assert.equal(await taskBubble.getByRole('button', { name: '撤回输入' }).count(), 0);
  const noticeBubble = page.locator('[data-item="notice"]');
  await noticeBubble.waitFor();
  assert.equal(await noticeBubble.innerText(), 'planner 状态更新');
  assert.equal(await noticeBubble.locator('a.input-source').getAttribute('href'), '/sessions/root');
  const entry = page.locator('[data-turn="out"]');
  const steerBubble = entry.locator('[data-item="steer"]');
  assert.equal(
    await steerBubble.count(),
    0,
    'A folded history input is not mounted until its process is expanded',
  );
  const final = entry.locator('[data-item="final"] .markdown');
  await final.waitFor();
  const answer = await final.elementHandle();
  assert.ok(answer);
  await entry.getByRole('button', { name: '展开执行过程', exact: true }).click();
  await steerBubble.waitFor();
  assert.equal(await steerBubble.innerText(), '补充 补充一下');
  assert.ok(
    await taskNode.evaluate(
      (node) => node.isConnected && node === document.querySelector('[data-item="task"]'),
    ),
  );
  assert.ok(
    await answer.evaluate(
      (node) => node.isConnected && node === document.querySelector('[data-item="final"] .markdown'),
    ),
  );
  await entry.getByRole('button', { name: '收起执行过程', exact: true }).click();
  assert.equal(await steerBubble.isVisible(), false);
  assert.equal(await final.isVisible(), true);
  assert.ok(
    await taskNode.evaluate(
      (node) => node.isConnected && node === document.querySelector('[data-item="task"]'),
    ),
  );
  assert.ok(
    await answer.evaluate(
      (node) => node.isConnected && node === document.querySelector('[data-item="final"] .markdown'),
    ),
  );
  assert.deepEqual(errors, []);
  console.log('Agent inject and follow-up render as inputs; folded steer and final node continuity passed');
} finally {
  await browser.close();
}
