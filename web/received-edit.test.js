import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  makeBranch,
  makeMessage,
  makeSession,
  mockRpc,
  textPart,
  waitForApp,
  zeroUsage,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({
  viewport: process.env.ASH_WEB_TEST_MOBILE ? { width: 375, height: 812 } : { width: 1440, height: 960 },
});
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = {
  id: 'project',
  directory: '/fixture/received-edit',
  name: 'Received edit',
  archived: false,
};
let session = makeSession('session', project.id);
const inputA = makeMessage('input-a', session.id, [textPart('input-a-text', 'Initial input A')], {
  role: 'user',
  execution: null,
  queue_order: '1',
  queue: { kind: 'claimed', by: 'output' },
});
const inputB = makeMessage('input-b', session.id, [textPart('input-b-text', 'Received input B')], {
  role: 'user',
  mode: 'steer',
  execution: null,
  queue_order: '2',
  queue: { kind: 'consumed', by: { session_id: session.id, message_id: 'output', part_id: 'receipt' } },
});
const output = makeMessage(
  'output',
  session.id,
  [
    textPart('before', 'Output before receiving B'),
    { id: 'receipt', body: { kind: 'received', input_ids: [inputB.id] } },
    textPart('after', 'Output after receiving B'),
  ],
  {
    parent_id: inputA.id,
    reply_to: { session_id: session.id, message_id: inputA.id, part_id: null },
    user_receipts: [{ part_id: 'receipt', position: 1, input_ids: [inputB.id] }],
  },
);
let messages = [inputA, output];
let branches = [makeBranch(session.id, output.id)];
let editCalls = 0;
const snapshot = (scope) => ({
  scope,
  projects: scope.kind === 'projects' ? [project] : [],
  sessions: scope.kind === 'projects' ? [] : [session],
  messages: scope.kind === 'session' ? messages : [],
  branches: scope.kind === 'session' ? branches : [],
});
await page.addInitScript(
  ({ project, session }) =>
    localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id })),
  { project, session },
);
const sockets = await mockRpc(page, (call) => {
  switch (call.method) {
    case 'initialize':
      return { protocol_version: 11, instance_id: 'received-edit-fixture' };
    case 'model/list':
      return { current: 'fixture/coding', choices: [] };
    case 'subscription/unsubscribe':
      return null;
    case 'subscription/subscribe':
      return { subscription_id: JSON.stringify(call.params.scope), snapshot: snapshot(call.params.scope) };
    case 'session/inputs':
      assert.deepEqual(call.params, { session_id: session.id, input_ids: [inputB.id] });
      return [sockets.messageView(inputB)];
    case 'session/edit': {
      editCalls++;
      assert.equal(call.params.session_id, session.id);
      assert.equal(call.params.user_message_id, inputB.id, 'Edit targets the canonical received input');
      assert.equal(call.params.expected_revision, '1');
      assert.ok(call.params.branch_id && call.params.branch_id !== session.selected_branch_id);
      const prefix = makeMessage(
        'output-prefix',
        session.id,
        [textPart('before-copy', 'Output before receiving B')],
        {
          branch_id: call.params.branch_id,
          parent_id: inputA.id,
          reply_to: output.reply_to,
          execution: {
            kind: 'finished',
            started_at: '2026-10-23T00:00:00Z',
            finished_at: '2026-10-23T00:00:00Z',
            usage: zeroUsage,
            result: { kind: 'preserved' },
          },
        },
      );
      branches = [
        ...branches,
        {
          ...makeBranch(session.id, prefix.id),
          id: call.params.branch_id,
          fork_message_id: inputA.id,
        },
      ];
      session = { ...session, revision: '2', selected_branch_id: call.params.branch_id };
      messages = [inputA, prefix];
      return {
        snapshot: snapshot({ kind: 'session', session_id: session.id }),
        draft: { content: [{ kind: 'text', text: 'Received input B' }] },
      };
    }
    default:
      throw new Error(`Unexpected received edit RPC: ${call.method}`);
  }
});
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5176');
  await waitForApp(page);
  const entry = page.locator('#message-output');
  await entry.getByRole('button', { name: '展开过程', exact: true }).click();
  const bubble = entry.locator('.user-step').filter({ has: page.locator('[data-input="input-b"]') });
  await bubble.waitFor();
  assert.equal(await bubble.innerText(), '补充 Received input B');
  await entry.locator('[data-part="before"]').waitFor();
  await entry.getByText('Output after receiving B', { exact: true }).waitFor();
  assert.equal(
    await bubble.getByRole('button', { name: '撤回输入', exact: true }).count(),
    0,
    'A received supplement does not offer withdraw',
  );
  assert.equal(editCalls, 0);
  assert.deepEqual(errors, []);
  console.log('Received supplement keeps the user bubble without a withdraw action');
} finally {
  await browser.close();
}
