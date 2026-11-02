import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import {
  makeMessage,
  makeBranch,
  textPart,
  makeSession,
  mockRpc,
  waitForApp,
  zeroUsage,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = { id: 'queue-project', directory: '/fixture/queue', name: 'Queue', archived: false };
let session = makeSession('queue-session', project.id, {
  active_message_id: 'history',
  queued: 45,
  dispatch_enabled: true,
});
const pending = (id, order, text) =>
  makeMessage(id, session.id, [textPart(`text-${id}`, text)], {
    role: 'user',
    queue_order: order,
    queue: { kind: 'queued' },
    execution: null,
  });
const entries = new Map(
  Array.from({ length: 45 }, (_, i) => {
    const entry = pending(
      `queued-${i}`,
      String(9007199254740992n + BigInt(i)),
      i < 2 ? '相同内容\n保留换行' : `排队任务 ${i}`,
    );
    return [entry.id, entry];
  }).reverse(),
);
entries.set('discarded', {
  ...pending('discarded', '1', '已取消'),
  queue: { kind: 'withdrawn', at: '2026-10-19T00:00:00.000000000Z' },
});
entries.set('other-session', { ...pending('other-session', '2', '其他会话'), session_id: 'other' });
entries.set('history', makeMessage('history', session.id, [textPart('history-text', '已有回复保持原位')]));
let registration = 0,
  finishCancel,
  cancelError = false;
const subscriptions = new Map(),
  cancelled = [];
const emit = (event) => {
  for (const [subscription_id, { socket, scope }] of subscriptions)
    if (scope.kind === 'session')
      socket.send(JSON.stringify({ jsonrpc: '2.0', method: 'event', params: { subscription_id, event } }));
};
await page.addInitScript(
  ({ project, session }) =>
    localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id })),
  { project, session },
);
await mockRpc(page, async (call, socket) => {
  switch (call.method) {
    case 'initialize':
      return { protocol_version: 8, instance_id: 'fixture-instance' };
    case 'model/list':
      return {
        current: 'fixture/coding',
        choices: [
          { id: 'fixture/coding', name: 'Fixture', provider: 'fixture', current: true, recent: true },
        ],
      };
    case 'subscription/subscribe': {
      const scope = call.params.scope,
        subscription_id = String(++registration);
      subscriptions.set(subscription_id, { socket, scope });
      return {
        subscription_id,
        snapshot: {
          scope,
          projects: scope.kind === 'projects' ? [project] : [],
          sessions: scope.kind === 'projects' ? [] : [session],
          messages: scope.kind === 'session' ? [...entries.values()] : [],
          branches: scope.kind === 'session' ? [makeBranch(session.id, 'history')] : [],
        },
      };
    }
    case 'subscription/unsubscribe':
      subscriptions.delete(call.params.subscription_id);
      return null;
    case 'session/send': {
      const entry = pending(call.params.message_id, '9007199254741037', call.params.input.content[0].text);
      entries.set(entry.id, entry);
      emit({ kind: 'message_baseline', range_id: 'fixture-live', message: entry });
      session = { ...session, queued: session.queued + 1 };
      emit({ kind: 'session', view: session });
      return null;
    }
    case 'session/withdraw': {
      cancelled.push(call.params.message_id);
      assert.equal(call.params.session_id, session.id);
      await new Promise((resolve) => {
        finishCancel = resolve;
      });
      if (cancelError) throw new Error('取消失败，请重试');
      const entry = {
        ...entries.get(call.params.message_id),
        queue: { kind: 'withdrawn', at: '2026-10-19T00:00:00.000000000Z' },
      };
      entries.set(entry.id, entry);
      emit({ kind: 'message_baseline', range_id: 'fixture-live', message: entry });
      session = { ...session, queued: session.queued - 1 };
      emit({ kind: 'session', view: session });
      return null;
    }
    default:
      throw new Error(`Unexpected queue RPC: ${call.method}`);
  }
});
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  const queue = page.getByRole('region', { name: '待执行消息', exact: true });
  await queue.locator('li').nth(44).waitFor({ state: 'attached' });
  assert.equal(
    await queue.locator('li').count(),
    45,
    'The full queue is independent of the 40-entry history window',
  );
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
      { width: 320, height: 812 },
      { width: 812, height: 375 },
    ]) {
      await page.setViewportSize(viewport);
      const geometry = await queue.evaluate((node) => {
        const list = node.querySelector('ol'),
          button = node.querySelector('button'),
          composer = document.getElementById('composer');
        return {
          queue: node.getBoundingClientRect().bottom,
          composer: composer.getBoundingClientRect().top,
          bottom: composer.getBoundingClientRect().bottom,
          scrollable: list.scrollHeight > list.clientHeight,
          width: button.getBoundingClientRect().width,
          height: button.getBoundingClientRect().height,
          overflow: document.documentElement.scrollWidth > innerWidth,
        };
      });
      assert.ok(
        geometry.queue <= geometry.composer && geometry.bottom <= viewport.height && !geometry.overflow,
        'Queue stays above the composer without overflowing',
      );
      assert.ok(geometry.scrollable, 'Every queued message is reachable without displacing the composer');
      if (viewport.width <= 1050) assert.ok(geometry.width >= 44 && geometry.height >= 44);
      if (viewport.width === 1440 || viewport.width === 375)
        await page.screenshot({ path: `../tmp/ui-review/queue-${theme}-${viewport.width}.png` });
    }
  }
  await page.setViewportSize({ width: 1440, height: 960 });
  await page.locator('#message-input').fill('加入下一条');
  await page.getByRole('button', { name: '添加到执行队列', exact: true }).click();
  await queue.getByText('加入下一条', { exact: true }).waitFor({ state: 'attached' });
  await page.waitForFunction(() => document.querySelector('#message-input').value === '');
  assert.equal(await queue.locator('li').count(), 46);
  assert.equal(await page.locator('#conversation .user-step').count(), 0);

  await page.locator('#message-input').fill('保留当前草稿');
  const second = queue.locator('[data-pending-entry="queued-1"]');
  const original = await second.elementHandle();
  const cancel = queue.locator('[data-pending-entry="queued-0"] button');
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
  await second.getByRole('button').click();
  await page.waitForFunction(() => document.querySelector('[data-pending-entry="queued-1"] button').disabled);
  finishCancel();
  await page.getByText('取消失败，请重试', { exact: true }).waitFor();
  assert.equal(
    await second.getByRole('button').isEnabled(),
    true,
    'A failed cancellation remains available for retry',
  );
  assert.equal(await second.locator('.pending-text').textContent(), '相同内容\n保留换行');
  await page.locator('#dismiss-notice').click();

  const history = await page.locator('#message-history .step-content').elementHandle();
  const claimed = entries.get('queued-1');
  entries.set(claimed.id, { ...claimed, parent_id: 'history', queue: { kind: 'claimed', by: 'next' } });
  emit({ kind: 'message_baseline', range_id: 'fixture-live', message: entries.get(claimed.id) });
  emit({ kind: 'branch', branch: makeBranch(session.id, claimed.id) });
  await second.waitFor({ state: 'detached' });
  await page.locator('#message-queued-1 .user-step').waitFor();
  assert.ok(
    await history.evaluate((node) => node.isConnected),
    'Claiming input preserves committed history nodes',
  );
  assert.equal(await page.locator('#message-input').inputValue(), '保留当前草稿');

  await page.reload();
  await waitForApp(page);
  await queue.locator('li').nth(43).waitFor({ state: 'attached' });
  assert.equal(await queue.locator('li').count(), 44, 'Snapshots restore the remaining queue');
  assert.equal(await page.locator('#message-input').inputValue(), '保留当前草稿');
  for (const entry of entries.values()) {
    if (entry.session_id !== session.id || entry.role !== 'user' || entry.queue?.kind !== 'queued') continue;
    emit({
      kind: 'message_baseline',
      range_id: `withdrawn-${entry.id}`,
      message: { ...entry, queue: { kind: 'withdrawn', at: '2026-10-19T00:00:00.000000000Z' } },
    });
  }
  await queue.waitFor({ state: 'detached' });
  assert.deepEqual(errors, []);
  console.log(
    'Complete ordered queue above composer, responsive themes, enqueue, identity-based cancellation, draft preservation, failures, claim and reload pass',
  );
} finally {
  await browser.close();
}
