import assert from 'node:assert/strict';
import { test } from 'node:test';
import { launchBrowser } from './test-fixtures/browser.js';

await test('queue paging ignores stale revisions and withdrawal preserves a separate draft', async () => {
  const { browser, page, serve } = await launchBrowser('test-fixtures/composer-browser.tsx');
  try {
    const date = '2026-12-08T00:00:00Z';
    const scope = { session_id: 'session', branch_id: 'branch' };
    const session = {
      id: scope.session_id,
      root_id: scope.session_id,
      parent_id: null,
      project_id: 'project',
      selected_branch_id: scope.branch_id,
      name: 'Queue fixture',
      title: null,
      model: 'fixture/model',
      archived: false,
      created_at: date,
      updated_at: date,
      usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
      queued: 21,
      child_count: 0,
      current_step: null,
      status: 'idle',
      active_started_at: null,
      last_result: null,
    };
    const entries = Array.from({ length: 21 }, (_, i) => ({
      id: `pending-${i}`,
      source: { kind: 'user' },
      mode: 'followup',
      submission: {
        original_branch_id: scope.branch_id,
        original_mode: 'followup',
        queue_order: (9007199254740992n + BigInt(i)).toString(),
        created_at: date,
      },
      content: [{ kind: 'text', text: `Queued ${i}`, truncated: i === 0 }],
    }));
    const initialVersion = '9007199254740992';
    const nextVersion = '9007199254740993';
    const current = (version, list) => ({
      paused: true,
      version,
      total: list.length,
      entries: list.slice(0, 20),
      next: list.length > 20 ? `cursor-${version}` : null,
    });
    const firstPage = Promise.withResolvers();
    const withdrawal = Promise.withResolvers();
    const requests = [];
    const fullInput = {
      content: [
        { kind: 'text', text: 'Queued 0\nFull original text' },
        { kind: 'text', text: '文件：notes.txt\noriginal attachment' },
      ],
    };
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    let notify;
    let seq = 0;
    await serve();
    await page.routeWebSocket('**/rpc', (socket) => {
      notify = (...events) =>
        socket.send(
          JSON.stringify({
            jsonrpc: '2.0',
            method: 'watch.events',
            params: { watch_id: '1', seq: String(++seq), events },
          }),
        );
      socket.onMessage((raw) => {
        const call = JSON.parse(raw);
        requests.push(call);
        const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
        switch (call.method) {
          case 'initialize':
            return reply({ protocol_version: 25, instance_id: 'queue-fixture' });
          case 'watch/open':
            assert.deepEqual(call.params, { kind: 'session', ...scope });
            return reply({
              watch_id: '1',
              seq: '0',
              live_items: [],
              state: {
                session,
                revision: '1',
                members: [],
                tasks: [],
                history_head: null,
                tail_closed: true,
                execution_id: null,
                held_input_ids: [],
                retry: null,
                queue: current(initialVersion, entries),
              },
            });
          case 'session/queue':
            if (call.params.version === initialVersion) {
              assert.deepEqual(call.params, {
                ...scope,
                version: initialVersion,
                after: `cursor-${initialVersion}`,
              });
              return firstPage.resolve(() =>
                reply({ version: initialVersion, entries: [entries[20]], next: null }),
              );
            }
            assert.deepEqual(call.params, { ...scope, version: nextVersion, after: `cursor-${nextVersion}` });
            return reply({
              version: nextVersion,
              entries: [
                { ...entries[20], content: [{ kind: 'text', text: 'Updated last entry', truncated: false }] },
              ],
              next: null,
            });
          case 'session/withdraw':
            assert.deepEqual(call.params, { session_id: scope.session_id, input_item_id: entries[0].id });
            return withdrawal.resolve(() => reply({ input: fullInput, mode: 'followup' }));
          case 'session/send':
            assert.deepEqual(call.params.input, fullInput);
            assert.equal(call.params.mode, 'followup');
            return reply(null);
          default:
            assert.fail(`Unexpected RPC ${call.method}`);
        }
      });
    });
    await page.setViewportSize({ width: 1440, height: 960 });
    await page.goto('https://flat.test/');
    await page.evaluate(() => window.fixture.connect());
    const region = page.getByRole('region', { name: '待执行消息' });
    const first = region.locator('[data-pending-entry="pending-0"]');
    await first.waitFor();
    const node = await first.elementHandle();
    const more = region.getByRole('button', { name: '更多待执行消息' });
    await more.click();
    const deliverOld = await firstPage.promise;
    const input = page.getByRole('textbox', { name: '向 Ash 发送消息' });
    await input.fill('Keep my separate draft');
    const composer = await input.elementHandle();
    await composer.evaluate((node) => node.setSelectionRange(2, 7));
    notify({ type: 'queue.updated', queue: current(nextVersion, entries) });
    deliverOld();
    await page.waitForFunction(
      () =>
        !Array.from(document.querySelectorAll('button')).find((b) => b.textContent.includes('更多待执行消息'))
          ?.disabled,
    );
    assert.equal(await region.locator('[data-pending-entry="pending-20"]').count(), 0);
    assert.ok(
      await composer.evaluate(
        (node) =>
          node.isConnected &&
          document.activeElement === node &&
          node.selectionStart === 2 &&
          node.selectionEnd === 7,
      ),
    );
    await more.click();
    await region.getByText('Updated last entry').waitFor();
    assert.ok(await node.evaluate((n) => n.isConnected));
    await first.getByRole('button', { name: '撤回排队消息' }).click();
    const finish = await withdrawal.promise;
    assert.equal(await page.getByRole('button', { name: '确认上次撤回' }).count(), 0);
    notify(
      { type: 'queue.updated', queue: current('9007199254740994', entries.slice(1)) },
      { type: 'session.updated', session: { ...session, queued: 20 }, revision: '2' },
    );
    finish();
    await first.waitFor({ state: 'detached' });
    const restore = page.getByRole('button', { name: '恢复到草稿' });
    await restore.waitFor();
    assert.ok(await restore.isDisabled());
    assert.equal(await input.inputValue(), 'Keep my separate draft');
    await input.fill('');
    await restore.click();
    await page.waitForFunction(
      () => document.querySelector('textarea').value === 'Queued 0\nFull original text',
    );
    await page.getByRole('button', { name: '移除 notes.txt' }).waitFor();
    await page.waitForFunction(() => document.activeElement === document.querySelector('.composer textarea'));
    assert.equal(await page.locator('.composer .notice').count(), 0);
    await input.press('Enter');
    await page.waitForFunction(() => document.querySelector('textarea').value === '');
    assert.equal(requests.filter((r) => r.method === 'session/withdraw').length, 1);
    assert.equal(requests.filter((r) => r.method === 'session/send').length, 1);
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});
