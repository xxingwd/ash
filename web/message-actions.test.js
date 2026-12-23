import assert from 'node:assert/strict';
import { test } from 'node:test';
import { launchBrowser } from './test-fixtures/browser.js';

const date = '2026-12-08T00:00:00Z';
const project = { id: 'project', name: 'Fixture project', directory: '/fixture', archived: false };
const session = {
  id: 'session',
  root_id: 'session',
  parent_id: null,
  project_id: project.id,
  selected_branch_id: 'branch',
  name: 'Fixture conversation',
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
const scope = { session_id: session.id, branch_id: session.selected_branch_id };
const message = (id, position, text, user = false) => ({
  id,
  position: String(position),
  kind: 'message',
  source: { kind: user ? 'user' : 'assistant' },
  content: [{ kind: 'text', text, truncated: false }],
  submission: user
    ? {
        original_branch_id: 'branch',
        original_mode: 'followup',
        queue_order: String(position),
        created_at: date,
      }
    : null,
  ...(user ? { break_before: true } : {}),
});

await test('standard session keeps completed copy actions and selected text during live updates', async () => {
  const { browser, page, serve } = await launchBrowser('src/main.tsx');
  try {
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    await serve();
    await page.addInitScript(() => {
      Object.defineProperty(navigator, 'clipboard', {
        value: {
          writeText: async (text) => {
            window.copiedText = text;
          },
        },
      });
    });
    let notify;
    let seq = 0;
    const watches = [];
    const initial = [message('question', 1, 'First question', true), message('answer', 2, 'First answer')];
    await page.routeWebSocket('**/rpc', (socket) => {
      notify = (...events) =>
        socket.send(
          JSON.stringify({
            jsonrpc: '2.0',
            method: 'watch.events',
            params: { watch_id: 'session', seq: String(++seq), events },
          }),
        );
      socket.onMessage((raw) => {
        const call = JSON.parse(raw);
        const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
        switch (call.method) {
          case 'initialize':
            return reply({ instance_id: 'fixture', protocol_version: 25 });
          case 'model/list':
            return reply({
              current: session.model,
              choices: [
                {
                  id: session.model,
                  name: 'Fixture model',
                  provider: 'fixture',
                  current: true,
                  recent: false,
                },
              ],
            });
          case 'session/read':
            return reply(session);
          case 'watch/open':
            watches.push(call.params);
            if (call.params.kind === 'catalog')
              return reply({
                watch_id: 'catalog',
                seq: '0',
                bots: [],
                projects: [project],
                sessions: [session],
              });
            assert.deepEqual(call.params, { kind: 'session', ...scope });
            return reply({
              watch_id: 'session',
              seq: '0',
              live_items: [],
              state: {
                session,
                revision: '1',
                members: [],
                tasks: [],
                history_head: '2',
                tail_closed: true,
                execution_id: null,
                held_input_ids: [],
                retry: null,
                queue: { paused: false, total: 0, version: '0', next: null, entries: [] },
              },
            });
          case 'session/history':
            return reply({ items: initial, more: false, through: '2' });
          case 'session/input':
            assert.deepEqual(call.params, { ...scope, anchor_item_id: 'next' });
            return reply({ content: [{ kind: 'text', text: 'Next question' }] });
          case 'session/copyTarget':
            assert.deepEqual(call.params, { ...scope, anchor_item_id: 'answer' });
            return reply({ item_id: 'answer', index: 0 });
          case 'watch/close':
            return reply(null);
          default:
            assert.fail(`Unexpected RPC ${call.method}`);
        }
      });
    });
    await page.setViewportSize({ width: 1440, height: 960 });
    await page.goto('https://flat.test/sessions/session');
    const input = page.locator('.composer textarea');
    await input.fill('Keep the draft');
    const copy = (id) =>
      page.locator(`[data-item="${id}"]`).getByRole('button', { name: '复制', exact: true });
    const answer = page.locator('[data-item="answer"] .markdown p');
    await answer.waitFor();
    const old = await answer.elementHandle();
    await copy('answer').focus();
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.copiedText === 'First answer');
    const oldCopy = await copy('answer').elementHandle();
    const live = message('reply', 4, 'Streaming prefix');
    notify(
      { type: 'message.added', item: message('next', 3, 'Next question', true) },
      { type: 'execution.updated', execution_id: 'work', held_input_ids: [], retry: null },
      {
        type: 'session.updated',
        session: { ...session, status: 'running', active_started_at: date },
        revision: '2',
      },
      { type: 'tail.updated', closed: false },
      { type: 'message.started', item: { ...live, open_text: [0] } },
    );
    const text = page.locator('[data-item="reply"] .markdown p');
    await text.getByText('Streaming prefix').waitFor();
    assert.ok(await old.evaluate((node) => node.isConnected));
    assert.ok(await oldCopy.evaluate((node) => node.isConnected && document.activeElement === node));
    assert.equal(await copy('reply').count(), 0);
    const streaming = await text.elementHandle();
    await streaming.evaluate((node) => {
      const range = document.createRange();
      range.setStart(node.firstChild, 0);
      range.setEnd(node.firstChild, 9);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
    });
    notify({ type: 'message.delta', item_id: 'reply', index: 0, from_bytes: 16, delta: ' continued' });
    await page.waitForFunction(
      () =>
        document.querySelector('[data-item="reply"] .markdown p')?.textContent ===
        'Streaming prefix continued',
    );
    assert.ok(await streaming.evaluate((node) => node.isConnected));
    assert.equal(await page.evaluate(() => window.getSelection().toString()), 'Streaming');
    notify(
      { type: 'message.ended', item: message('reply', 4, 'Streaming prefix continued') },
      { type: 'tail.updated', closed: true },
      { type: 'execution.updated', execution_id: null, held_input_ids: [], retry: null },
      { type: 'session.updated', session, revision: '3' },
    );
    await copy('reply').waitFor();
    assert.ok(await streaming.evaluate((node) => node.isConnected));
    assert.equal(await page.evaluate(() => window.getSelection().toString()), 'Streaming');
    await copy('reply').focus();
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.copiedText === 'Streaming prefix continued');
    assert.equal(await input.inputValue(), 'Keep the draft');
    const regenerate = page.getByRole('button', { name: '重新生成', exact: true });
    assert.equal(await regenerate.count(), 1);
    assert.ok(await regenerate.isDisabled());
    const next = page.locator('[data-item="next"]');
    await next.hover();
    await next.getByRole('button', { name: '撤回输入' }).click();
    await next.waitFor({ state: 'detached' });
    await page.waitForFunction(() => document.activeElement === document.querySelector('.composer textarea'));
    assert.equal(await input.inputValue(), 'Next question\n\nKeep the draft');
    assert.ok(await input.evaluate((node) => node.selectionStart === node.value.length));
    assert.equal(await page.locator('.composer .notice').count(), 0);
    assert.equal(await text.count(), 0);
    assert.ok(await old.evaluate((node) => node.isConnected));
    await input.fill('');
    await text.waitFor();
    assert.ok(await regenerate.isEnabled());
    assert.deepEqual(watches, [{ kind: 'catalog' }, { kind: 'session', ...scope }]);
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});
