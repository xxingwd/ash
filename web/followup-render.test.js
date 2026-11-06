import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeBranch, makeMessage, makeSession, mockRpc, textPart, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage();
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = { id: 'p', directory: '/fixture', name: 'Fixture', archived: false };
const session = makeSession('s', project.id);
const sender = makeSession('root', project.id, { name: 'planner' });
const source = { session_id: sender.id, message_id: 'send', part_id: 'tool' };
const notice = makeMessage('notice', session.id, [textPart('notice-text', '状态更新')], {
  role: 'user',
  mode: 'inject',
  execution: null,
  origin: { kind: 'agent', source },
  queue_order: '1',
  queue: { kind: 'claimed', by: 'out' },
});
const task = makeMessage('task', session.id, [textPart('task-text', '继续检查折叠')], {
  role: 'user',
  mode: 'followup',
  execution: null,
  parent_id: notice.id,
  origin: { kind: 'agent', source },
  queue_order: '2',
  queue: { kind: 'claimed', by: 'out' },
});
const steer = makeMessage('steer', session.id, [textPart('steer-text', '补充一下')], {
  role: 'user',
  mode: 'steer',
  execution: null,
  queue_order: '3',
  queue: { kind: 'consumed', by: { session_id: session.id, message_id: 'out', part_id: 'receipt' } },
});
const output = makeMessage(
  'out',
  session.id,
  [
    { id: 'thought', body: { kind: 'reasoning', text: '先看代码', elapsed_seconds: 1, finished: true } },
    { id: 'receipt', body: { kind: 'received', input_ids: [steer.id] } },
    textPart('final', '最终回复'),
  ],
  {
    parent_id: task.id,
    reply_to: { session_id: session.id, message_id: task.id, part_id: null },
    user_receipts: [{ part_id: 'receipt', position: 1, input_ids: [steer.id] }],
  },
);
await page.addInitScript(
  ({ project, session }) =>
    localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id })),
  { project, session },
);
const sockets = await mockRpc(page, (call) => {
  switch (call.method) {
    case 'initialize':
      return { protocol_version: 10, instance_id: 'followup-render' };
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
          sessions: scope.kind === 'projects' ? [] : [session, sender],
          messages: scope.kind === 'session' ? [notice, task, output] : [],
          branches: scope.kind === 'session' ? [makeBranch(session.id, output.id)] : [],
        },
      };
    }
    case 'session/inputs':
      assert.deepEqual(call.params, { session_id: session.id, input_ids: [steer.id] });
      return [sockets.messageView(steer)];
    default:
      throw new Error(`Unexpected RPC ${call.method}`);
  }
});
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5176');
  await waitForApp(page);
  const taskBubble = page.locator('#message-task .user-step');
  await taskBubble.waitFor();
  assert.equal(await taskBubble.innerText(), 'planner 继续检查折叠');
  assert.equal(await taskBubble.locator('a.input-source').getAttribute('href'), '/sessions/root');
  assert.equal(await page.locator('#message-task .process-label').count(), 0);
  assert.equal(await page.locator('#message-task').getByRole('button', { name: '撤回输入' }).count(), 0);
  const noticeBubble = page.locator('#message-notice .user-step');
  await noticeBubble.waitFor();
  assert.equal(await noticeBubble.innerText(), 'planner 状态更新');
  assert.equal(await noticeBubble.locator('a.input-source').count(), 1);
  assert.equal(await page.locator('#message-notice .process-label').count(), 0);
  const steerBubble = page.locator('.user-step').filter({ has: page.locator('[data-input="steer"]') });
  await steerBubble.waitFor({ state: 'attached' });
  assert.equal(await steerBubble.isVisible(), false, 'a folded steer stays hidden with the process');
  await page.getByRole('button', { name: '展开过程', exact: true }).click();
  await steerBubble.waitFor();
  assert.equal(await steerBubble.innerText(), '补充 补充一下');
  assert.equal(
    await page.locator('#message-out .process-window').locator('[data-input="steer"]').count(),
    1,
    'the steer stays inside the process fold',
  );
  await page.getByRole('button', { name: '收起过程', exact: true }).click();
  assert.equal(await steerBubble.isVisible(), false);
  assert.equal(await page.locator('#message-out').getByText('最终回复', { exact: true }).isVisible(), true);
  assert.deepEqual(errors, []);
  console.log('Agent follow-up renders as a user message; folded steers stay hidden');
} finally {
  await browser.close();
}
