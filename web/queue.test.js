import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { makeTurnSession, mockTurnRpc, turnFixture, waitForApp, zeroUsage } from './test-helpers.js';
import { fixtureMetadata, setFixtureBranch, notifyChange } from './test-fixtures/rpc.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = { id: 'queue-project', directory: '/fixture/queue', name: 'Queue', archived: false };
let session = makeTurnSession('queue-session', project.id, {
  active_turn_id: 'queue-session-turn',
  queued: 45,
  dispatch_enabled: true,
});
const pending = (id, order, text) => ({
  item: {
    id,
    turn_id: `turn-${id}`,
    position: 0,
    durability: 'confirmed',
    body: {
      kind: 'message',
      source: { kind: 'user' },
      content: [{ kind: 'text', text, truncated: false }],
      submission: {
        original_branch_id: session.selected_branch_id,
        original_mode: 'followup',
        queue_order: order,
        created_at: session.created_at,
      },
      reply_to: null,
      has_detail: false,
    },
  },
  turn: {
    id: `turn-${id}`,
    session_id: session.id,
    branch_id: session.selected_branch_id,
    created_at: session.created_at,
    state: { kind: 'pending', first_item: id },
    has_output: false,
  },
});
const entries = new Map(
  Array.from({ length: 45 }, (_, i) => {
    const id = `queued-${i}`;
    return [
      id,
      pending(id, String(9007199254740992n + BigInt(i)), i < 2 ? '相同内容\n保留换行' : `排队任务 ${i}`),
    ];
  }).reverse(),
);
let finishCancel,
  finishPromote,
  finishMore,
  queueLoaded = false,
  cancelError = false;
const claimedHistory = [];
const subscriptions = new Map(),
  cancelled = [],
  promoted = [];
const emit = (event) => {
  for (const [scopeKey, { socket, scope }] of subscriptions)
    if (scope.kind === 'session') notifyChange(socket, scopeKey, event);
};
const emitSession = (view) => {
  for (const { socket } of subscriptions.values()) fixtureMetadata(socket).sessions.set(view.id, view);
  emit({ kind: 'session_changed', session_id: view.id });
};
const snapshot = (scope) => {
  const value = turnFixture(
    scope,
    [project],
    [session],
    scope.kind === 'session' ? '已有回复保持原位' : undefined,
  );
  if (scope.kind === 'session') {
    const history = value.history?.turns[0];
    if (history) {
      history.state = {
        kind: 'running',
        execution: 'conversation',
        parent: null,
        started_at: session.created_at,
        usage: zeroUsage,
        consumed_through: null,
      };
      value.branches[0].head = { kind: 'running', turn_id: history.id };
      value.history.range.visible_cursor = null;
      value.history.range.visible_ends = [null];
    }
  }
  if (scope.kind === 'session') {
    for (const entry of claimedHistory) {
      value.history.turns.push(entry.turn);
      value.history.items.push(entry.item);
      value.history.range.turn_ids.push(entry.turn.id);
      value.history.range.visible_ends.push(null);
    }
  }
  return value;
};
await page.addInitScript(
  ({ session }) => localStorage.setItem('ash.last-session', JSON.stringify({ id: session.id })),
  { session },
);
await mockTurnRpc(
  page,
  async (call, socket, rpcState) => {
    switch (call.method) {
      case 'model/list':
        return {
          current: 'fixture/coding',
          choices: [
            { id: 'fixture/coding', name: 'Fixture', provider: 'fixture', current: true, recent: true },
          ],
        };
      case 'subscription/subscribe': {
        const scope = call.params.scope,
          scopeKey = JSON.stringify(scope);
        subscriptions.set(scopeKey, { socket, scope });
        rpcState.seed(snapshot(scope));
        return null;
      }
      case 'subscription/unsubscribe':
        subscriptions.delete(JSON.stringify(call.params.scope));
        return null;
      case 'session/history':
        return snapshot({ kind: 'session', session_id: session.id }).history;
      case 'session/queue': {
        assert.equal(call.params.session_id, session.id);
        assert.equal(call.params.branch_id, session.selected_branch_id);
        if (call.params.after != null && !queueLoaded) {
          assert.equal(call.params.after, '9007199254741035');
          await new Promise((resolve) => {
            finishMore = resolve;
          });
          queueLoaded = true;
        }
        const visible = [...entries.values()].filter(
          ({ item, turn }) =>
            turn.state.kind === 'pending' &&
            (call.params.after != null
              ? BigInt(item.body.submission.queue_order) > 9007199254741035n
              : BigInt(item.body.submission.queue_order) <= 9007199254741035n),
        );
        return {
          branch_id: session.selected_branch_id,
          after: call.params.after ?? null,
          turns: visible.map(({ turn }) => turn),
          items: visible.map(({ item }) => item),
          next: call.params.after != null ? null : '9007199254741035',
        };
      }
      case 'session/timeline': {
        const entry =
          [...entries.values()].find(({ turn }) => turn.id === call.params.turn_id) ??
          (() => {
            const value = turnFixture(
              { kind: 'session', session_id: session.id },
              [project],
              [session],
              '已有回复保持原位',
            );
            return value.history?.turns[0].id === call.params.turn_id
              ? { turn: value.history?.turns[0], item: value.history.items[0] }
              : undefined;
          })();
        assert.ok(entry);
        return {
          range: {
            session_id: session.id,
            turn_id: entry.turn.id,
            start: 0,
            end: 1,
            before: null,
            after: null,
          },
          rows: [{ kind: 'item', item: entry.item }],
        };
      }
      case 'session/send': {
        assert.equal(call.params.mode, 'followup');
        const entry = pending(
          call.params.input_item_id,
          '9007199254741037',
          call.params.input.content[0].text,
        );
        entries.set(entry.item.id, entry);
        emit({ kind: 'queue_changed', session_id: session.id });
        session = { ...session, queued: session.queued + 1 };
        emitSession(session);
        return null;
      }
      case 'session/promote':
        promoted.push(call.params);
        await new Promise((resolve) => {
          finishPromote = resolve;
        });
        return null;
      case 'session/withdraw': {
        cancelled.push(call.params.input_item_id);
        assert.equal(call.params.session_id, session.id);
        await new Promise((resolve) => {
          finishCancel = resolve;
        });
        if (cancelError) throw new Error('取消失败，请重试');
        const entry = entries.get(call.params.input_item_id);
        entry.turn = {
          ...entry.turn,
          state: { kind: 'withdrawn', first_item: entry.item.id, at: session.created_at },
        };
        emit({ kind: 'queue_changed', session_id: session.id });
        session = { ...session, queued: session.queued - 1 };
        emitSession(session);
        return null;
      }
      default:
        throw new Error(`Unexpected queue RPC: ${call.method}`);
    }
  },
  { queue: true, history: true },
);
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  const queue = page.getByRole('region', { name: '待执行消息', exact: true });
  await queue.locator('li').nth(43).waitFor({ state: 'attached' });
  const collapse = queue.getByRole('button', { name: '收起待执行消息', exact: true });
  await collapse.click();
  await queue.getByRole('button', { name: '展开待执行消息', exact: true }).waitFor();
  assert.equal(await queue.locator('.pending-list').isVisible(), false, 'The pending queue can be collapsed');
  await queue.getByRole('button', { name: '展开待执行消息', exact: true }).click();
  await queue.getByRole('button', { name: '收起待执行消息', exact: true }).waitFor();
  assert.equal(await queue.locator('.pending-list').isVisible(), true, 'The pending queue can be reopened');
  assert.equal(
    await queue.locator('li').count(),
    44,
    'The full queue is independent of the 40-entry history window',
  );
  await page.setViewportSize({ width: 375, height: 812 });
  const more = queue.locator(':scope > button');
  assert.equal(await more.textContent(), '更多待执行消息');
  assert.equal(await more.evaluate((node) => node.classList.contains('text-button')), true);
  const moreSize = await more.boundingBox();
  assert.ok(moreSize.width >= 44 && moreSize.height >= 44, 'Queue pagination stays touch-sized');
  await more.click();
  await page.waitForFunction(() => document.querySelector('.pending-inputs > button')?.disabled);
  assert.equal(await more.textContent(), '读取中…');
  finishMore();
  await queue.locator('li').nth(44).waitFor({ state: 'attached' });
  await more.waitFor({ state: 'detached' });
  assert.equal(await queue.locator('li').count(), 45);
  assert.deepEqual(
    await queue.locator('li').evaluateAll((nodes) => nodes.map((node) => node.dataset.pendingEntry)),
    Array.from({ length: 45 }, (_, i) => `queued-${i}`),
    'Queue order uses exact decimal sequences',
  );
  assert.equal(
    await page.locator('#conversation .user-step').count(),
    0,
    'Queued inputs are not sent-message bubbles',
  );
  assert.equal(await queue.locator('.pending-text').first().textContent(), '相同内容\n保留换行');
  assert.ok(
    await queue
      .locator('.pending-text')
      .first()
      .evaluate((node) => {
        const line = parseFloat(getComputedStyle(node).lineHeight);
        return node.getClientRects().length === 1 && node.scrollHeight <= line + 1;
      }),
    'Each queued input stays on one line',
  );

  await mkdir('../tmp/ui-review', { recursive: true });
  for (const theme of ['light', 'dark']) {
    await page.evaluate(
      (theme) => window.dispatchEvent(new CustomEvent('ash-set-theme', { detail: theme })),
      theme,
    );
    for (const viewport of [
      { width: 1440, height: 960 },
      { width: 375, height: 812 },
      { width: 320, height: 568 },
      { width: 700, height: 812 },
      { width: 701, height: 812 },
      { width: 1050, height: 812 },
      { width: 1051, height: 812 },
      { width: 812, height: 375 },
    ]) {
      await page.setViewportSize(viewport);
      const geometry = await queue.evaluate((node) => {
        const list = node.querySelector('ol'),
          scrollport = node.querySelector('.pending-list'),
          button = list.querySelector('button'),
          composer = document.getElementById('composer');
        return {
          queue: node.getBoundingClientRect().bottom,
          composer: composer.getBoundingClientRect().top,
          bottom: composer.getBoundingClientRect().bottom,
          scrollable:
            scrollport.scrollHeight > scrollport.clientHeight &&
            getComputedStyle(scrollport).overflowY === 'auto',
          width: button.getBoundingClientRect().width,
          height: button.getBoundingClientRect().height,
          rows: [...list.children].map((row) => {
            const rect = row.getBoundingClientRect(),
              text = row.querySelector('.pending-text').getBoundingClientRect(),
              mode = row.querySelector('.pending-mode');
            const modeBox = mode?.getBoundingClientRect();
            return {
              width: rect.width,
              textWidth: text.width,
              textBottom: text.bottom,
              modeTop: modeBox && modeBox.height ? modeBox.top : null,
              overflow: row.scrollWidth - row.clientWidth,
              buttons: [...row.querySelectorAll('button')].map((button) => {
                const control = button.getBoundingClientRect();
                return {
                  width: control.width,
                  height: control.height,
                  left: control.left,
                  right: control.right,
                };
              }),
              left: list.getBoundingClientRect().left,
              right: list.getBoundingClientRect().right,
            };
          }),
          overflow: document.documentElement.scrollWidth > innerWidth,
        };
      });
      assert.ok(
        geometry.queue <= geometry.composer && geometry.bottom <= viewport.height && !geometry.overflow,
        'Queue stays above the composer without overflowing',
      );
      assert.ok(geometry.scrollable, 'Every queued message is reachable without displacing the composer');
      if (viewport.width <= 1050) {
        assert.ok(geometry.width >= 44 && geometry.height >= 44);
        for (const row of geometry.rows) {
          assert.ok(row.overflow <= 1, `Queue row has no internal overflow at ${viewport.width}px`);
          for (const button of row.buttons) {
            assert.ok(button.width >= 44 && button.height >= 44, 'Every queue action is touch-sized');
            assert.ok(
              button.left >= row.left - 1 && button.right <= row.right + 1,
              'Queue actions remain fully visible inside the scroll region',
            );
          }
          if (viewport.width <= 700) {
            assert.ok(row.textWidth >= row.width / 2, 'Queue text keeps a readable share of the row');
            if (row.modeTop != null)
              assert.ok(row.textBottom <= row.modeTop, 'Narrow queue text and metadata use separate lines');
          }
        }
      }
      if (viewport.width === 1440 || viewport.width === 375)
        await page.screenshot({ path: `../tmp/ui-review/queue-${theme}-${viewport.width}.png` });
    }
  }
  await page.setViewportSize({ width: 375, height: 812 });
  await page.locator('#message-input').fill('加入下一条');
  await page.getByRole('button', { name: '添加到执行队列', exact: true }).click();
  await queue.getByText('加入下一条', { exact: true }).waitFor({ state: 'attached' });
  await page.waitForFunction(() => document.querySelector('#message-input').value === '');
  assert.equal(await queue.locator('li').count(), 46);
  assert.equal(await page.locator('#conversation .user-step').count(), 0);

  await page.locator('#message-input').fill('保留当前草稿');
  const first = queue.locator('[data-pending-entry="queued-0"]');
  const promote = first.getByRole('button', { name: '补充当前任务' });
  await promote.click();
  await page.waitForFunction(
    () => document.querySelector('[data-pending-entry="queued-0"] .pending-promote')?.disabled,
  );
  assert.deepEqual(promoted, [
    { branch_id: `${session.id}-branch`, input_item_id: 'queued-0', turn_id: 'queue-session-turn' },
  ]);
  assert.equal(await first.locator('.pending-mode').textContent(), '');
  finishPromote();
  await page.waitForFunction(
    () => !document.querySelector('[data-pending-entry="queued-0"] .pending-promote')?.disabled,
  );
  assert.equal(await first.count(), 1, 'Accepted promotion remains queued until consumption');

  const second = queue.locator('[data-pending-entry="queued-1"]');
  const original = await second.elementHandle();
  const cancel = queue
    .locator('[data-pending-entry="queued-0"]')
    .getByRole('button', { name: '取消待执行消息' });
  await cancel.click();
  await page.waitForFunction(() => document.querySelector('[data-pending-entry="queued-0"] button').disabled);
  assert.equal(await cancel.isDisabled(), true);
  assert.equal(await cancel.locator('.loading-spinner').count(), 1);
  assert.deepEqual(cancelled, ['queued-0']);
  finishCancel();
  await queue.locator('[data-pending-entry="queued-0"]').waitFor({ state: 'detached' });
  assert.ok(
    await original.evaluate((node) => node.isConnected),
    'Cancelling one of two identical messages preserves the other row',
  );
  assert.equal(await page.locator('#message-input').inputValue(), '保留当前草稿');

  cancelError = true;
  await page.setViewportSize({ width: 320, height: 568 });
  await second.getByRole('button', { name: '取消待执行消息' }).click();
  await page.waitForFunction(
    () => document.querySelector('[data-pending-entry="queued-1"] [aria-label="取消待执行消息"]').disabled,
  );
  finishCancel();
  await page.getByText('取消失败，请重试', { exact: true }).waitFor();
  assert.equal(
    await second.getByRole('button', { name: '取消待执行消息' }).isEnabled(),
    true,
    'A failed cancellation remains available for retry',
  );
  assert.equal(await second.locator('.pending-text').textContent(), '相同内容\n保留换行');
  await page.locator('#dismiss-notice').click();

  const history = await page.getByText('已有回复保持原位', { exact: true }).elementHandle();
  const claimed = entries.get('queued-1');
  claimed.turn = {
    ...claimed.turn,
    state: {
      kind: 'running',
      execution: 'conversation',
      parent: { kind: 'end_of_turn', turn_id: 'queue-session-turn' },
      started_at: session.created_at,
      usage: zeroUsage,
      consumed_through: null,
    },
  };
  (() => {
    const branch = {
      id: session.selected_branch_id,
      session_id: session.id,
      fork: null,
      head: { kind: 'running', turn_id: claimed.turn.id },
    };
    for (const metadata of [...subscriptions.values()].map(({ socket }) => fixtureMetadata(socket)))
      setFixtureBranch(metadata, branch);
    return emit({ kind: 'branches_changed', session_id: branch.session_id });
  })();
  claimedHistory.push(claimed);
  emit({ kind: 'history_changed', session_id: session.id });
  emit({ kind: 'queue_changed', session_id: session.id });
  await second.waitFor({ state: 'detached' });
  await page.getByText('相同内容\n保留换行', { exact: true }).last().waitFor();
  assert.ok(
    await history.evaluate((node) => node.isConnected),
    'Claiming input preserves committed history nodes',
  );
  assert.equal(await page.locator('#message-input').inputValue(), '保留当前草稿');

  await page.reload();
  await waitForApp(page);
  await queue.locator('li').nth(41).waitFor({ state: 'attached' });
  assert.equal(await queue.locator('li').count(), 42, 'Reload reads only the first queue page');
  await queue.getByRole('button', { name: '更多待执行消息' }).click();
  await queue.locator('li').nth(43).waitFor({ state: 'attached' });
  assert.equal(
    await queue.locator('li').count(),
    44,
    'Queue pages restore the remaining entries after reload',
  );
  assert.equal(await page.locator('#message-input').inputValue(), '保留当前草稿');
  for (const entry of entries.values()) {
    if (entry.turn.state.kind !== 'pending') continue;
    entry.turn = {
      ...entry.turn,
      state: { kind: 'withdrawn', first_item: entry.item.id, at: session.created_at },
    };
  }
  emit({ kind: 'queue_changed', session_id: session.id });
  await queue.waitFor({ state: 'detached' });
  assert.deepEqual(errors, []);
  console.log(
    'Complete ordered queue above composer, responsive themes, enqueue, identity-based cancellation, draft preservation, failures, claim and reload pass',
  );
} finally {
  await browser.close();
}
