import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { chromium } from 'playwright';
import {
  makeSession,
  mockRpc,
  readRecoveryRecord,
  readRecoveryValue,
  seedRecovery,
  waitForApp,
} from './test-helpers.js';

// Only RPC is mocked; refreshes reopen the browser's actual IndexedDB records.
const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const project = {
  id: randomUUID(),
  directory: '/fixture/branch-recovery',
  name: 'Branch recovery',
  archived: false,
};
const session = makeSession(randomUUID(), project.id, {
  selected_branch_id: randomUUID(),
  active_turn_id: null,
  revision: '8',
});
const branch = session.selected_branch_id;
const turnId = randomUUID();
const inputId = randomUUID();
const replyId = randomUUID();
const end = { kind: 'end_of_turn', turn_id: turnId };
const throughInput = { kind: 'through_item', turn_id: turnId, item_id: inputId };
const key = `ash.branch.${session.id}`;
const draftKey = `ash.input.${project.id}/${session.id}`;
const draft = { text: 'An independent unsent draft', attachments: [] };
const replyText = 'A confirmed turn for branch recovery';

function snapshot(scope) {
  const reading = scope.kind === 'session';
  return {
    scope,
    projects: scope.kind === 'projects' ? [project] : [],
    sessions: scope.kind === 'projects' ? [] : [session],
    branches: reading
      ? [{ id: branch, session_id: session.id, fork: null, head: { kind: 'fixed', cursor: end } }]
      : [],
    turns: reading
      ? [
          {
            id: turnId,
            session_id: session.id,
            branch_id: branch,
            created_at: session.created_at,
            state: {
              kind: 'finished',
              execution: 'conversation',
              parent: null,
              started_at: session.created_at,
              finished_at: session.updated_at,
              result: { kind: 'stopped', reason: 'end_turn' },
              usage: session.usage,
              consumed_through: null,
            },
            has_output: true,
          },
        ]
      : [],
    items: reading
      ? [
          message(inputId, 0, 'Input at the branch boundary', {
            original_branch_id: branch,
            original_mode: 'followup',
            queue_order: '1',
            created_at: session.created_at,
          }),
          message(replyId, 1, replyText, null),
        ]
      : [],
    history: reading
      ? {
          range_id: 'branch-recovery-history',
          branch_id: branch,
          visible_cursor: end,
          visible_ends: [end],
          turn_ids: [turnId],
          messages_complete: true,
          before: null,
          after: null,
        }
      : null,
    queue_range_id: null,
    queue_next: null,
    communications: { entries: [], before: null },
  };
}

function message(id, position, text, submission) {
  return {
    id,
    turn_id: turnId,
    position,
    durability: 'confirmed',
    body: {
      kind: 'message',
      source: { kind: submission ? 'user' : 'assistant' },
      content: [{ kind: 'text', text, truncated: false }],
      submission,
      reply_to: null,
      has_detail: false,
    },
  };
}

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});

async function check(action, target, actionParams) {
  const pending = {
    action,
    target,
    params: {
      session_id: session.id,
      branch_id: randomUUID(),
      expected_revision: '7', // The observed revision is newer, but must not replace the saved one.
      ...actionParams,
    },
  };
  const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
  const page = await context.newPage();
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const outcomes = [
    { kind: 'OutcomeUnknown', message: 'Branch recovery outcome unknown', gate: Promise.withResolvers() },
    { kind: 'Conflict', message: 'Branch recovery revision conflict', gate: Promise.withResolvers() },
  ];
  const writes = [];
  let serial = 0;
  try {
    await mockRpc(page, async ({ method, params }) => {
      switch (method) {
        case 'initialize':
          return { protocol_version: 15, instance_id: 'branch-recovery-fixture' };
        case 'model/list':
          return { current: session.model, choices: [] };
        case 'subscription/subscribe':
          return { subscription_id: String(++serial), snapshot: snapshot(params.scope) };
        case 'subscription/unsubscribe':
          return null;
        case 'terminal/list':
          return [];
        case 'session/fork':
        case 'session/edit':
        case 'session/regenerate':
        case 'branch/select': {
          const outcome = outcomes[writes.length];
          writes.push({ method, params });
          await outcome.gate.promise;
          throw Object.assign(new Error(outcome.message), { kind: outcome.kind });
        }
        default:
          throw new Error(`Unexpected branch recovery RPC: ${method}`);
      }
    });
    const seedUrl = `${base}/branch-recovery-seed`;
    await page.route(seedUrl, (route) =>
      route.fulfill({ contentType: 'text/html', body: '<!doctype html>' }),
    );
    await page.goto(seedUrl);
    await seedRecovery(page, key, pending);
    await seedRecovery(page, draftKey, draft);
    const confirm = page.getByRole('button', { name: '确认上次分支结果', exact: true });
    const expected = { method: `session/${action}`, params: pending.params };

    await page.goto(`${base}/sessions/${session.id}`);
    for (const [index, outcome] of outcomes.entries()) {
      await waitForApp(page);
      await page.getByText(replyText, { exact: true }).waitFor();
      await confirm.waitFor();
      assert.equal(writes.length, index, 'Restoring the record does not send a branch mutation');
      assert.deepEqual(await readRecoveryValue(page, key), pending);
      assert.equal(await page.locator('#message-input').inputValue(), draft.text);

      await confirm.click();
      await confirm.waitFor({ state: 'hidden' });
      await page.locator('#send:disabled').waitFor();
      assert.deepEqual(
        await readRecoveryValue(page, key),
        pending,
        'The in-flight attempt keeps its request',
      );
      outcome.gate.resolve();
      await page.getByText(outcome.message, { exact: true }).waitFor();
      assert.deepEqual(writes, Array(index + 1).fill(expected));
      if (outcome.kind === 'OutcomeUnknown') {
        await confirm.waitFor(); // The same request can be confirmed again, not silently replayed.
        assert.deepEqual(await readRecoveryValue(page, key), pending);
        await page.reload();
      } else {
        await page.locator('#send:enabled').waitFor(); // Released ticket makes the existing draft sendable.
        assert.equal(await confirm.count(), 0);
        assert.equal(
          (await readRecoveryRecord(page, key))?.value,
          null,
          'A known conflict tombstones the request',
        );
        assert.deepEqual(await readRecoveryValue(page, draftKey), draft);
      }
    }
    assert.deepEqual(errors, []);
    console.log(`PASS branch recovery: ${action}`);
  } finally {
    for (const outcome of outcomes) outcome.gate.resolve();
    await context.close();
  }
}

try {
  await check('fork', turnId, { after_cursor: throughInput });
  await check('edit', inputId, { item_id: inputId });
  await check('regenerate', turnId, { turn_id: turnId, input_item_id: randomUUID() });
} finally {
  await browser.close();
}
