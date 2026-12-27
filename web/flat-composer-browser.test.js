import assert from 'node:assert/strict';
import { test } from 'node:test';
import { launchBrowser } from './test-fixtures/browser.js';

const date = '2026-12-08T00:00:00Z';
const scope = { session_id: 'session', branch_id: 'branch' };
const session = {
  id: scope.session_id,
  project_id: 'project',
  root_id: scope.session_id,
  parent_id: null,
  selected_branch_id: scope.branch_id,
  name: 'Composer fixture',
  title: null,
  model: 'fixture/model',
  archived: false,
  created_at: date,
  updated_at: date,
  usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
  queued: 0,
  child_count: 0,
  current_step: null,
  status: 'idle',
  active_started_at: null,
  last_result: null,
};
const execution = (id) => ({ execution_id: id, held_input_ids: [], retry: null });
const png = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a1V0AAAAASUVORK5CYII=';
const queued = {
  id: 'queued-input',
  source: { kind: 'user' },
  submission: {
    original_branch_id: scope.branch_id,
    original_mode: 'followup',
    queue_order: '1',
    created_at: date,
  },
  content: [{ kind: 'text', text: 'Queued followup', truncated: false }],
  mode: 'followup',
};
const held = {
  source: queued.source,
  submission: queued.submission,
  id: 'held-input',
  kind: 'message',
  position: '1',
  content: [{ kind: 'text', text: 'Already admitted input', truncated: false }],
};
const queue = (entry, version) => ({ paused: false, total: 1, version, next: null, entries: [entry] });

await test('flat composer preserves the draft during cancel and explicitly retries the same send', async () => {
  const { browser, page, serve } = await launchBrowser('test-fixtures/composer-browser.tsx');
  try {
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    await serve();
    const sockets = [];
    const sends = [];
    const cancellations = [];
    const promotions = [];
    const notify = (socket, seq, events) =>
      socket.send(
        JSON.stringify({ jsonrpc: '2.0', method: 'watch.events', params: { watch_id: '1', seq, events } }),
      );
    await page.routeWebSocket('**/*', (socket) => {
      assert.equal(new URL(socket.url()).pathname, '/rpc');
      sockets.push(socket);
      socket.onMessage((raw) => {
        const call = JSON.parse(raw);
        const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
        switch (call.method) {
          case 'initialize':
            return reply({ instance_id: 'fixture', protocol_version: 25 });
          case 'watch/open':
            assert.deepEqual(call.params, { kind: 'session', ...scope });
            return reply({
              watch_id: '1',
              seq: '0',
              live_items: [],
              state: {
                session,
                revision: '1',
                history_head: '1',
                tail_closed: true,
                members: [],
                tasks: [],
                queue: queue(queued, '0'),
                ...execution(null),
              },
            });
          case 'session/history':
            return reply({ items: [held], more: false, through: '1' });
          case 'session/promote':
            promotions.push(call.params);
            notify(socket, '3', [{ type: 'queue.updated', queue: queue({ ...queued, mode: 'steer' }, '1') }]);
            return reply(null);
          case 'session/cancel':
            cancellations.push(call.params);
            notify(socket, '4', [
              { type: 'execution.updated', ...execution(null) },
              { type: 'session.updated', session, revision: '3' },
            ]);
            return reply(null);
          case 'session/send':
            sends.push(call.params);
            return sends.length === 1 ? socket.close() : reply(null);
          default:
            assert.fail(`Unexpected composer RPC ${call.method}`);
        }
      });
    });
    async function connect() {
      await page.goto('https://flat.test/');
      await page.evaluate(() => window.fixture.connect());
    }
    await page.setViewportSize({ width: 1440, height: 960 });
    await connect();
    const composer = page.locator('form.composer');
    const input = composer.getByRole('textbox', { name: '向 Ash 发送消息' });
    const model = composer.locator('.model-trigger');
    assert.equal(await model.textContent(), 'Fixture model');
    assert.ok(await model.isDisabled(), 'a nonempty queue locks model switching');
    assert.equal(await composer.getByLabel('发送模式').count(), 0);
    const modelNode = await model.elementHandle();
    const pending = page.getByRole('region', { name: '待执行消息' });
    await pending.getByText('Queued followup').waitFor();
    const promote = pending.getByRole('button', { name: '补充当前任务' });
    assert.equal(await promote.count(), 0, 'idle queue has no steer action');
    const queueRow = pending.locator(`[data-pending-entry="${queued.id}"]`);
    const mountedEntry = await queueRow.elementHandle();
    assert.equal(await queueRow.locator('.pending-order').textContent(), '1');
    await pending.getByRole('button', { name: '收起待执行消息' }).click();
    await queueRow.waitFor({ state: 'hidden' });
    assert.ok(await mountedEntry.evaluate((node) => node.isConnected));
    await input.fill('Keep my draft');
    await input.press('Shift+Enter');
    await input.press('End');
    await input.pressSequentially('second line');
    const text = 'Keep my draft\nsecond line';
    assert.equal(await input.inputValue(), text);
    const composingEnter = await input.evaluate((node) =>
      node.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', isComposing: true, bubbles: true, cancelable: true }),
      ),
    );
    assert.ok(composingEnter, 'IME confirmation is not intercepted');
    assert.equal(sends.length, 0);

    await input.evaluate((node, data) => {
      const transfer = new DataTransfer();
      transfer.items.add(
        new File([Uint8Array.from(atob(data), (ch) => ch.charCodeAt(0))], 'fixture.png', {
          type: 'image/png',
        }),
      );
      node.dispatchEvent(
        new ClipboardEvent('paste', { bubbles: true, cancelable: true, clipboardData: transfer }),
      );
    }, png);
    await composer.getByRole('img', { name: '待发送图片' }).waitFor();
    const attachment = { name: 'notes.txt', mimeType: 'text/plain', buffer: Buffer.from('说明\n第二行') };
    await composer.getByRole('button', { name: '添加文件' }).waitFor();
    await composer.locator('input[type=file]').setInputFiles(attachment);
    await composer.getByRole('button', { name: '移除 notes.txt' }).waitFor();
    await input.focus();
    const field = await input.elementHandle();
    notify(sockets[0], '1', [
      { type: 'execution.updated', ...execution('active'), held_input_ids: [held.id] },
      {
        type: 'session.updated',
        session: {
          ...session,
          status: 'running',
          active_started_at: new Date(Date.now() - 2000).toISOString(),
        },
        revision: '2',
      },
    ]);
    const stop = composer.getByRole('button', { name: '停止执行' });
    await stop.waitFor();
    const status = page.locator('.message-status');
    await status.getByText('Working', { exact: true }).waitFor();
    assert.ok(await status.getByRole('timer').textContent());
    const statusNode = await status.elementHandle();
    notify(sockets[0], '2', [
      {
        type: 'message.started',
        item: {
          id: 'live-reply',
          position: '2',
          kind: 'message',
          source: { kind: 'assistant' },
          submission: null,
          open_text: [0],
          content: [{ kind: 'text', text: 'Streaming reply', truncated: false }],
        },
      },
    ]);
    await page.locator('[data-item="live-reply"]').getByText('Streaming reply').waitFor();
    assert.ok(
      await statusNode.evaluate(
        (node) =>
          node.isConnected &&
          (node.compareDocumentPosition(document.querySelector('[data-item="live-reply"]')) &
            Node.DOCUMENT_POSITION_FOLLOWING) !==
            0,
      ),
    );
    const heldRow = page.locator(`[data-user-section="${held.id}"]`);
    await heldRow.getByText('Already admitted input').waitFor();
    assert.equal(await heldRow.getByRole('button', { name: '取消此消息的执行' }).count(), 0);
    assert.ok(await field.evaluate((node) => node.isConnected && node === document.activeElement));
    assert.ok(await composer.getByRole('button', { name: '添加到执行队列' }).isEnabled());
    assert.ok(await modelNode.evaluate((node) => node.isConnected));
    await pending.getByRole('button', { name: '展开待执行消息' }).click();
    assert.ok(await mountedEntry.evaluate((node) => node.isConnected));
    await promote.click();
    await promote.waitFor({ state: 'detached' });
    assert.deepEqual(promotions, [
      { branch_id: scope.branch_id, input_item_id: queued.id, execution_id: 'active' },
    ]);
    assert.equal(await pending.getByText('补充', { exact: true }).count(), 1);
    await stop.click();
    await stop.waitFor({ state: 'detached' });
    assert.equal(await status.getByRole('timer').count(), 0);
    assert.deepEqual(cancellations, [{ session_id: scope.session_id, execution_id: 'active' }]);
    assert.equal(await input.inputValue(), text);
    await input.fill('中'.repeat(2800000));
    await input.press('Enter');
    await page.getByRole('alert').getByText('文字和附件合计不能超过 8 MiB。').waitFor();
    assert.equal(sends.length, 0, 'an oversized input must not become an uncertain write');
    await input.fill(text);
    await input.press('Enter');
    await page.getByRole('alert').waitFor();
    assert.equal(sends.length, 1);
    assert.equal(sends[0].branch_id, scope.branch_id);
    assert.equal(sends[0].mode, 'followup');
    assert.deepEqual(sends[0].input.content, [
      { kind: 'text', text },
      { kind: 'image', media_type: 'image/png', data: png },
      { kind: 'text', text: `文件：${attachment.name}\n${attachment.buffer.toString()}` },
    ]);

    await page.setViewportSize({ width: 375, height: 812 });
    await connect();
    const retry = composer.getByRole('button', { name: '确认上次发送' });
    await retry.waitFor();
    await composer.getByRole('button', { name: '移除 notes.txt' }).waitFor();
    await composer.getByRole('img', { name: '待发送图片' }).waitFor();
    assert.equal(await input.inputValue(), text);
    assert.equal(sends.length, 1, 'restoring the pane must never replay a write');
    assert.ok((await retry.boundingBox()).width >= 44, 'the shared send control retains its touch target');
    await retry.click();
    await page.waitForFunction(() => document.querySelector('textarea')?.value === '');
    assert.deepEqual(sends, [sends[0], sends[0]]);
    assert.equal(await composer.getByRole('img', { name: '待发送图片' }).count(), 0);
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});

await test('idle session model switching waits for the observed revision without replacing composer controls', async () => {
  const { browser, page, serve } = await launchBrowser('test-fixtures/composer-browser.tsx');
  try {
    await serve();
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    const mutations = [];
    let socket;
    let result;
    let seq = 0;
    const notify = (...events) =>
      socket.send(
        JSON.stringify({
          jsonrpc: '2.0',
          method: 'watch.events',
          params: { watch_id: '1', seq: String(++seq), events },
        }),
      );
    const emptyQueue = { paused: false, total: 0, version: '0', next: null, entries: [] };
    await page.routeWebSocket('**/*', (connection) => {
      socket = connection;
      socket.onMessage((raw) => {
        const call = JSON.parse(raw);
        const reply = (value) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result: value }));
        switch (call.method) {
          case 'initialize':
            return reply({ instance_id: 'fixture', protocol_version: 25 });
          case 'watch/open':
            assert.deepEqual(call.params, { kind: 'session', ...scope });
            return reply({
              watch_id: '1',
              seq: '0',
              live_items: [],
              state: {
                session,
                revision: '1',
                history_head: null,
                tail_closed: true,
                members: [],
                tasks: [],
                queue: emptyQueue,
                ...execution(null),
              },
            });
          case 'session/setChildModel':
          case 'session/setModel':
            assert.equal(call.method, mutations.length < 2 ? 'session/setModel' : 'session/setChildModel');
            mutations.push(call.params);
            result = reply;
            return;
          default:
            assert.fail(`Unexpected composer RPC ${call.method}`);
        }
      });
    });
    await page.setViewportSize({ width: 1440, height: 960 });
    await page.goto('https://flat.test/');
    await page.evaluate(() => window.fixture.connect());
    const composer = page.locator('form.composer');
    const input = composer.getByRole('textbox', { name: '向 Ash 发送消息' });
    const picker = composer.getByRole('button', { name: '切换模型' });
    const send = composer.getByRole('button', { name: '发送消息' });
    await input.fill('Preserve an unsent draft');
    const modelNode = await picker.elementHandle();
    const inputNode = await input.elementHandle();
    assert.ok(modelNode && inputNode);
    const select = async (name) => {
      await picker.click();
      await page.getByRole('option', { name }).click();
    };
    const waitForMutation = async (count) => {
      for (let index = 0; index < 100 && mutations.length < count; index++)
        await new Promise((resolve) => setTimeout(resolve, 50));
      assert.equal(mutations.length, count);
    };
    await select('Other model');
    await waitForMutation(1);
    assert.deepEqual(mutations[0], {
      session_id: scope.session_id,
      model: 'fixture/other',
      expected_revision: '1',
    });
    assert.equal(await picker.textContent(), 'Fixture model', 'no optimistic selection');
    assert.ok(await picker.isDisabled());
    assert.ok(await send.isDisabled());
    result(null);
    await page.waitForTimeout(50);
    assert.equal(await picker.textContent(), 'Fixture model', 'acknowledgement is not session state');
    assert.ok(await picker.isDisabled());
    const other = { ...session, model: 'fixture/other' };
    notify({ type: 'session.updated', session: other, revision: '2' });
    await page.waitForFunction(
      () =>
        document.querySelector('.model-trigger')?.textContent === 'Other model' &&
        !document.querySelector('.model-trigger')?.disabled,
    );
    assert.ok(await send.isEnabled());
    assert.equal(await input.inputValue(), 'Preserve an unsent draft');
    assert.ok(await modelNode.evaluate((node) => node.isConnected));
    assert.ok(await inputNode.evaluate((node) => node.isConnected));
    // An observed mutation may precede its response. Keep the guard until both have arrived.
    await select('Fixture model');
    await waitForMutation(2);
    assert.deepEqual(mutations[1], {
      session_id: scope.session_id,
      model: 'fixture/model',
      expected_revision: '2',
    });
    notify({ type: 'session.updated', session, revision: '3' });
    await page.waitForFunction(
      () => document.querySelector('.model-trigger')?.textContent === 'Fixture model',
    );
    assert.ok(await picker.isDisabled());
    result(null);
    await page.waitForFunction(() => !document.querySelector('.model-trigger')?.disabled);
    await input.focus();
    notify(
      { type: 'execution.updated', ...execution('active') },
      { type: 'session.updated', session: { ...session, status: 'running' }, revision: '4' },
    );
    await picker.waitFor();
    await page.waitForFunction(() => document.querySelector('.model-trigger')?.disabled);
    assert.ok(await inputNode.evaluate((node) => node.isConnected && document.activeElement === node));
    notify(
      { type: 'execution.updated', ...execution(null) },
      { type: 'session.updated', session, revision: '5' },
      { type: 'queue.updated', queue: queue(queued, '1') },
    );
    await page.getByRole('region', { name: '待执行消息' }).waitFor();
    assert.ok(await picker.isDisabled());
    assert.ok(await modelNode.evaluate((node) => node.isConnected));
    notify({ type: 'queue.updated', queue: { ...emptyQueue, version: '2' } });
    await page.waitForFunction(() => !document.querySelector('.model-trigger')?.disabled);
    assert.equal(await input.inputValue(), 'Preserve an unsent draft');
    const report = {
      ...queued,
      id: 'completion',
      source: {
        kind: 'agent_finished',
        session_id: 'child',
        execution_id: 'child-run',
        result: { kind: 'stopped', reason: 'end_turn' },
      },
      submission: { ...queued.submission, original_mode: 'inject', queue_order: '2' },
      mode: 'inject',
    };
    const idle = { ...session, queued: 1 };
    notify(
      { type: 'session.updated', session: idle, revision: '6' },
      { type: 'queue.updated', queue: queue(report, '3') },
    );
    await page.getByRole('region', { name: '待执行消息' }).waitFor();
    for (const [index, name, model] of [
      [0, 'Other model', 'fixture/other'],
      [1, '跟随默认设置', null],
    ]) {
      await picker.click();
      await page.getByRole('tab', { name: '子 Agent 模型' }).click();
      await page.getByRole('option', { name }).click();
      await waitForMutation(3 + index);
      assert.deepEqual(mutations[2 + index], {
        session_id: scope.session_id,
        model,
        expected_revision: String(6 + index),
      });
      result(null);
      notify({
        type: 'session.updated',
        session: model ? { ...idle, child_model: model } : idle,
        revision: String(7 + index),
      });
      await page.waitForFunction(() => !document.querySelector('.model-trigger')?.disabled);
      assert.equal(await picker.textContent(), 'Fixture model');
    }
    assert.equal(await input.inputValue(), 'Preserve an unsent draft');
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});
