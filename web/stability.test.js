import { notifyChange, setFixtureBranch } from './test-fixtures/rpc.js';
import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  makeTurnSession,
  mockTurnRpc,
  turnFixture,
  openSettings,
  waitForApp,
  zeroUsage,
} from './test-helpers.js';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
async function fixture() {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const errors = [],
    calls = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const project = { id: 'project', directory: '/fixture/stability', name: '连续性检查', archived: false };
  const sessions = [
    makeTurnSession('root', project.id, { queued: 1 }),
    makeTurnSession('child', project.id, { parent_id: 'root', root_id: 'root', name: 'atlas' }),
    makeTurnSession('archived', project.id, { archived: true, title: '归档检查' }),
  ];
  const text = Array.from(
    { length: 80 },
    (_, i) => `历史段落 ${i}，选区、阅读位置和内容节点应保持稳定。`,
  ).join('\n\n');
  const initial = turnFixture({ kind: 'session', session_id: 'root' }, [project], sessions, text);
  const turn = initial.history.turns[0];
  const answer = initial.history.items[0];
  answer.id = 'output-text';
  answer.position = 2;
  const tool = {
    id: 'read',
    turn_id: turn.id,
    position: 0,
    durability: 'confirmed',
    body: {
      kind: 'tool',
      call_id: 'call-read',
      name: 'bash',
      phase: 'finished',
      description: 'pwd',
      resource: null,
      waiting_for_agent: false,
    },
  };
  const thought = {
    id: 'thought',
    turn_id: turn.id,
    position: 1,
    durability: 'confirmed',
    body: { kind: 'reasoning', text: '保留展开状态', elapsed_seconds: 1, finished: true },
  };
  turn.stats = { tool_calls: 1, edited_files: 0, coverage: 'complete' };
  const input = {
    id: 'queued-input',
    turn_id: 'queued-turn',
    position: 0,
    durability: 'confirmed',
    body: {
      kind: 'message',
      source: { kind: 'user' },
      content: [{ kind: 'text', text: '检查状态更新', truncated: false }],
      submission: {
        original_branch_id: 'root-branch',
        original_mode: 'followup',
        queue_order: '1',
        created_at: sessions[0].created_at,
      },
      reply_to: null,
      has_detail: false,
    },
  };
  const queuedTurn = {
    id: 'queued-turn',
    session_id: 'root',
    branch_id: 'root-branch',
    created_at: sessions[0].created_at,
    state: { kind: 'pending', first_item: input.id },
    has_output: false,
  };
  const appended = [];
  const cursor = (item) => ({ turn_id: item.turn_id, item_id: item.id, position: item.position });
  const group = { start: cursor(tool), end: cursor(thought) };
  const range = (_id, start, end) => ({
    session_id: 'root',
    turn_id: turn.id,
    start,
    end,
    before: null,
    after: null,
  });
  const live = {
    id: 'live-text',
    turn_id: 'live-turn',
    position: 0,
    durability: 'temporary',
    body: {
      kind: 'message',
      source: { kind: 'assistant' },
      content: [{ kind: 'text', text: Array(30).fill('正在输出新的内容').join('\n\n'), truncated: false }],
      submission: null,
      reply_to: null,
      has_detail: false,
    },
  };
  let projectSubscription, detailSubscription;
  await page.addInitScript(() => localStorage.setItem('ash.last-session', JSON.stringify({ id: 'root' })));
  const sockets = await mockTurnRpc(
    page,
    (call, _socket, rpcState) => {
      calls.push(call.method);
      if (call.method === 'initialize') return { protocol_version: 22, instance_id: 'fixture-instance' };
      if (call.method === 'model/defaults') return { model: 'fixture/coding', child_model: null };
      if (call.method === 'model/list')
        return {
          current: 'fixture/coding',
          choices: [
            { id: 'fixture/coding', name: 'Fixture', provider: 'fixture', current: true, recent: true },
          ],
        };
      if (call.method === 'subscription/unsubscribe') return null;
      if (call.method === 'subscription/subscribe') {
        const scope = call.params.scope,
          id = JSON.stringify(scope);
        if (scope.kind === 'project') projectSubscription = id;
        if (scope.kind === 'session' && scope.session_id === 'root') detailSubscription = id;
        const snapshot =
          scope.kind === 'session' && scope.session_id === 'root'
            ? {
                ...initial,
                scope,
              }
            : turnFixture(scope, [project], sessions);
        rpcState.seed(snapshot);
        return null;
      }
      if (call.method === 'session/history') {
        const range = initial.history.range;
        return {
          range: {
            ...range,
            turn_ids: [turn.id, ...appended.map(({ turn }) => turn.id)],
            visible_ends: [...range.visible_ends, ...appended.map(() => null)],
          },
          turns: [turn, ...appended.map(({ turn }) => turn)],
          items: [answer, ...appended.map(({ item }) => item)],
        };
      }
      if (call.method === 'session/queue')
        return {
          branch_id: call.params.branch_id,
          after: call.params.after ?? null,
          turns:
            call.params.session_id === 'root' && !appended.some(({ turn }) => turn.id === queuedTurn.id)
              ? [queuedTurn]
              : [],
          items:
            call.params.session_id === 'root' && !appended.some(({ turn }) => turn.id === queuedTurn.id)
              ? [input]
              : [],
          next: null,
        };
      if (call.method === 'session/timeline' && call.params.turn_id === 'live-turn')
        return {
          range: { ...range('live-timeline', 0, 1), turn_id: 'live-turn' },
          rows: [{ kind: 'item', item: live }],
        };
      if (call.method === 'session/timeline' && call.params.turn_id === 'queued-turn')
        return {
          range: { ...range('queued-timeline', 0, 1), turn_id: 'queued-turn' },
          rows: [{ kind: 'item', item: input }],
        };
      if (call.method === 'session/timeline')
        return {
          range: range('timeline-range', 0, 3),
          rows: [
            {
              kind: 'group',
              ...group,
              item_count: 2,
              stats: turn.stats,
              active: false,
              tool_preview: null,
              failed: false,
            },
            { kind: 'item', item: answer },
          ],
        };
      if (call.method === 'session/groupItems')
        return { range: range('group-range', 0, 2), items: [tool, thought] };
      if (call.method === 'session/itemDetail') {
        return {
          ...tool,
          body: {
            kind: 'tool',
            call_id: 'call-read',
            name: 'bash',
            input: { command: 'pwd' },
            result: { Ok: { text: 'fixture', attachments: [] } },
          },
        };
      }
      throw new Error(`Unexpected stability RPC: ${call.method}`);
    },
    { initialize: false, queue: true, history: true },
  );
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  await page.locator('[data-item="output-text"] .markdown p').first().waitFor();
  await page.getByRole('button', { name: '展开执行过程' }).first().click();
  await page.getByRole('button', { name: '展开过程分组' }).first().click();
  await page.locator('.tool-block').waitFor();
  await frames(page);
  async function emit(event) {
    for (const socket of sockets)
      notifyChange(
        socket,
        event.kind === 'session_changed' ? projectSubscription : detailSubscription,
        event,
      );
    await frames(page);
  }
  const emitSession = async (view) => {
    sockets.metadata.sessions.set(view.id, view);
    await emit({ kind: 'session_changed', session_id: view.id });
  };
  const emitBranch = async (branch) => {
    setFixtureBranch(sockets.metadata, branch);
    await emit({ kind: 'branches_changed', session_id: branch.session_id });
  };
  const append = async (turn, item) => {
    appended.push({ turn, item });
    await emit({ kind: 'history_changed', session_id: 'root' });
    await emit({ kind: 'queue_changed', session_id: 'root' });
  };
  return { page, sessions, input, live, calls, errors, emit, emitSession, emitBranch, append };
}
/** @type {Array<[string, (state: Awaited<ReturnType<typeof fixture>>) => Promise<void>]>} */
const tests = [
  [
    'clicking the current session keeps its subscription and reading position',
    async ({ page, calls }) => {
      await page.locator('#conversation').evaluate((node) => {
        node.scrollTop = 200;
      });
      await frames(page);
      const subscriptions = calls.filter((method) => method === 'subscription/subscribe').length;
      await page.locator('.session-row.selected').first().click();
      await frames(page);
      assert.equal(calls.filter((method) => method === 'subscription/subscribe').length, subscriptions);
      assert.equal(await page.locator('#conversation').evaluate((node) => node.scrollTop), 200);
    },
  ],
  [
    'Agent status updates retain the focused member row',
    async ({ page, sessions, emitSession }) => {
      const button = page.locator('.agent-member .agent-row').first();
      await button.focus();
      const original = await button.elementHandle();
      sessions[0] = { ...sessions[0], revision: '2', usage: { ...zeroUsage, input_tokens: 123 } };
      await emitSession(sessions[0]);
      await page.locator('.agent-meta').filter({ hasText: '123' }).waitFor();
      assert.ok(await original.evaluate((node) => node.isConnected && node === document.activeElement));
    },
  ],
  [
    'Agent folds retain descendant state',
    async ({ page, emitSession }) => {
      await emitSession(
        makeTurnSession('grandchild', 'project', { parent_id: 'child', root_id: 'root', name: 'nova' }),
      );
      const root = page.locator('[data-collaboration="root"]');
      const child = page.locator('[data-collaboration="child"]');
      const toggle = (node) => node.locator(':scope > .agent-member > .agent-fold-toggle');
      const grandchild = await page.locator('[data-collaboration="grandchild"]').elementHandle();
      await toggle(child).click();
      await toggle(root).click();
      assert.ok(await grandchild.evaluate((node) => node.isConnected));
      await toggle(root).click();
      assert.equal(
        await toggle(child).getAttribute('aria-expanded'),
        'false',
        'Reopening an ancestor retains the manually collapsed child',
      );
      assert.equal(await page.locator('[data-collaboration="grandchild"]').isVisible(), false);
      await toggle(child).click();
      assert.ok(
        await grandchild.evaluate(
          (node) => node === document.querySelector('[data-collaboration="grandchild"]'),
        ),
      );
    },
  ],
  [
    'archived metadata updates retain the focused action',
    async ({ page, sessions, emitSession }) => {
      await openSettings(page, '归档会话');
      for (const width of [1440, 375])
        for (const theme of ['light', 'dark']) {
          await page.setViewportSize({ width, height: 960 });
          await page.evaluate(
            (theme) => window.dispatchEvent(new CustomEvent('ash-set-theme', { detail: theme })),
            theme,
          );
          const button = page.getByRole('button', { name: '取消归档', exact: true });
          await button.focus();
          const original = await button.elementHandle();
          sessions[2] = {
            ...sessions[2],
            revision: String(Number(sessions[2].revision) + 1),
            title: `归档名称 ${width} ${theme}`,
          };
          await emitSession(sessions[2]);
          await page.getByText(sessions[2].title, { exact: true }).waitFor();
          assert.ok(await original.evaluate((node) => node.isConnected && node === document.activeElement));
        }
    },
  ],
  [
    'command results survive background session updates',
    async ({ page, sessions, emitSession }) => {
      await page.locator('#show-commands').click();
      const search = page.getByRole('combobox', { name: '搜索命令或会话' });
      await search.fill('新建会话');
      const option = page.getByRole('option', { name: /新建会话/ });
      const original = await option.elementHandle();
      sessions[0] = { ...sessions[0], revision: '2', usage: { ...zeroUsage, input_tokens: 123 } };
      await emitSession(sessions[0]);
      assert.ok(await original.evaluate((node) => node.isConnected));
      assert.ok(await search.evaluate((node) => node === document.activeElement));
    },
  ],
  [
    'claiming a queued input moves it into history and retains existing content',
    async ({ page, input, emitBranch, append }) => {
      await page.locator('[data-pending-entry="queued-input"]').waitFor();
      assert.equal(await page.locator('[data-item="queued-input"]').count(), 0);
      const output = await page.locator('[data-item="output-text"] .markdown p').first().elementHandle();
      const running = {
        id: input.turn_id,
        session_id: 'root',
        branch_id: 'root-branch',
        created_at: '2026-10-16T00:00:00.000000000Z',
        has_output: false,
        state: {
          kind: 'running',
          execution: 'conversation',
          parent: { kind: 'end_of_turn', turn_id: 'root-turn' },
          started_at: '2026-10-16T00:00:00.000000000Z',
          usage: zeroUsage,
          consumed_through: null,
        },
      };
      await emitBranch({
        id: 'root-branch',
        session_id: 'root',
        fork: null,
        head: { kind: 'running', turn_id: running.id },
      });
      await append(running, input);
      await page.locator('[data-item="queued-input"]').waitFor();
      await page.locator('[data-pending-entry="queued-input"]').waitFor({ state: 'detached' });
      assert.ok(
        await output.evaluate((node) => node.isConnected),
        'Existing history stays mounted when queued input starts',
      );
    },
  ],
  [
    'returning to the tab preserves history, disclosures and selection',
    async ({ page, calls }) => {
      await page.locator('.tool-block').click();
      await page.locator('.tool-card-body').waitFor();
      await page.locator('#conversation').evaluate((node) => {
        node.scrollTop = 200;
      });
      await frames(page);
      await page
        .locator('[data-item="output-text"] .markdown p')
        .first()
        .evaluate((node) => {
          window.savedParagraph = node;
          const range = document.createRange();
          range.selectNodeContents(node);
          const selection = window.getSelection();
          selection.removeAllRanges();
          selection.addRange(range);
        });
      const selected = await page.evaluate(() => window.getSelection().toString());
      const before = calls.filter((method) => method === 'initialize').length;
      await page.evaluate(() => {
        Object.defineProperty(document, 'hidden', { configurable: true, value: true });
        document.dispatchEvent(new Event('visibilitychange'));
      });
      await page.evaluate(() => {
        Object.defineProperty(document, 'hidden', { configurable: true, value: false });
        document.dispatchEvent(new Event('visibilitychange'));
      });
      await page.waitForFunction(() => !document.getElementById('message-input').disabled);
      await frames(page);
      assert.equal(
        calls.filter((method) => method === 'initialize').length,
        before,
        'Tab visibility does not reconnect',
      );
      assert.ok(
        await page.evaluate(() => window.savedParagraph.isConnected),
        'Snapshots keep committed content nodes',
      );
      assert.equal(await page.locator('.tool-block').getAttribute('aria-expanded'), 'true');
      assert.equal(await page.locator('#conversation').evaluate((node) => node.scrollTop), 200);
      assert.equal(await page.evaluate(() => window.getSelection().toString()), selected);
    },
  ],
  [
    'streaming respects a selection while following the bottom',
    async ({ page, emitBranch, live, append }) => {
      await page.locator('#conversation').evaluate((node) => {
        node.scrollTop = node.scrollHeight;
      });
      await frames(page);
      const before = await page.locator('#conversation').evaluate((node) => node.scrollTop);
      await page
        .locator('[data-item="output-text"] .markdown p')
        .last()
        .evaluate((node) => {
          const range = document.createRange();
          range.selectNodeContents(node);
          const selection = window.getSelection();
          selection.removeAllRanges();
          selection.addRange(range);
        });
      const selected = await page.evaluate(() => window.getSelection().toString());
      const liveTurn = {
        id: 'live-turn',
        session_id: 'root',
        branch_id: 'root-branch',
        created_at: '2026-10-16T00:00:00.000000000Z',
        has_output: true,
        state: {
          kind: 'running',
          execution: 'conversation',
          parent: { kind: 'end_of_turn', turn_id: 'root-turn' },
          started_at: '2026-10-16T00:00:00.000000000Z',
          usage: zeroUsage,
          consumed_through: null,
        },
      };
      await emitBranch({
        id: 'root-branch',
        session_id: 'root',
        fork: null,
        head: { kind: 'running', turn_id: liveTurn.id },
      });
      await append(liveTurn, live);
      await page.locator('[data-item="live-text"] .markdown p').nth(29).waitFor();
      await frames(page);
      assert.equal(await page.locator('#conversation').evaluate((node) => node.scrollTop), before);
      assert.equal(await page.evaluate(() => window.getSelection().toString()), selected);
    },
  ],
];
const failures = [];
try {
  for (const [name, test] of tests) {
    const state = await fixture();
    try {
      await test(state);
      assert.deepEqual(state.errors, []);
      console.log(`PASS ${name}`);
    } catch (error) {
      failures.push(name);
      console.error(`FAIL ${name}\n${error.stack}`);
    } finally {
      await state.page.close();
    }
  }
  assert.deepEqual(failures, []);
} finally {
  await browser.close();
}
