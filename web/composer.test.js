import assert from 'node:assert/strict';
import { test } from 'node:test';
import { launchBrowser } from './test-fixtures/browser.js';

await test('a project draft starts exactly one session with its selected model', async () => {
  const { browser, page, serve } = await launchBrowser('src/main.tsx');
  try {
    const project = { id: 'project', directory: '/fixture', name: 'Fixture project', archived: false };
    const date = '2026-12-08T00:00:00Z';
    const queue = { paused: false, total: 0, version: '0', next: null, entries: [] };
    const models = Promise.withResolvers();
    const start = Promise.withResolvers();
    const calls = [];
    const errors = [];
    let session;
    let catalog;
    let startedInput;
    page.on('pageerror', (error) => errors.push(error.message));
    await serve();
    await page.routeWebSocket('**/rpc', (socket) => {
      socket.onMessage((raw) => {
        const call = JSON.parse(raw);
        calls.push(call);
        const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
        switch (call.method) {
          case 'initialize':
            return reply({ instance_id: 'fixture', protocol_version: 25 });
          case 'model/list':
            return models.resolve(reply);
          case 'watch/open':
            if (call.params.kind === 'catalog') {
              catalog = socket;
              return reply({ watch_id: 'catalog', seq: '0', projects: [project], sessions: [], bots: [] });
            }
            assert.deepEqual(call.params, { kind: 'session', session_id: session.id, branch_id: 'branch' });
            return reply({
              watch_id: 'session',
              seq: '0',
              live_items: [],
              state: {
                session,
                revision: '1',
                history_head: '1',
                tail_closed: false,
                members: [],
                tasks: [],
                queue,
                execution_id: 'execution',
                held_input_ids: [startedInput.id],
                retry: null,
              },
            });
          case 'session/read':
            assert.equal(call.params.session_id, session.id);
            return reply(session);
          case 'session/history':
            return reply({ items: [startedInput], through: '1', more: false });
          case 'session/start': {
            const { session_id, model, input, input_item_id } = call.params;
            session = {
              id: session_id,
              root_id: session_id,
              parent_id: null,
              project_id: project.id,
              selected_branch_id: 'branch',
              name: 'root',
              title: input.content[0].text,
              model,
              archived: false,
              created_at: date,
              updated_at: date,
              usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
              queued: 0,
              child_count: 0,
              current_step: null,
              status: 'running',
              active_started_at: date,
              last_result: null,
            };
            startedInput = {
              id: input_item_id,
              position: '1',
              kind: 'message',
              source: { kind: 'user' },
              content: input.content.map((part) => ({ ...part, truncated: false })),
              submission: {
                original_branch_id: 'branch',
                original_mode: 'followup',
                queue_order: '1',
                created_at: date,
              },
            };
            return start.resolve(() => {
              catalog.send(
                JSON.stringify({
                  jsonrpc: '2.0',
                  method: 'watch.events',
                  params: {
                    watch_id: 'catalog',
                    seq: '1',
                    events: [{ type: 'sessions.updated', sessions: [session], removed: [] }],
                  },
                }),
              );
              reply({ session_id, branch_id: 'branch', input_item_id });
            });
          }
          case 'watch/close':
            return reply(null);
          default:
            assert.fail(`Unexpected RPC ${call.method}`);
        }
      });
    });
    await page.setViewportSize({ width: 1440, height: 960 });
    await page.goto('https://flat.test/projects/project');
    const input = page.locator('.composer textarea');
    await input.fill('Keep my project draft');
    const send = page.getByRole('button', { name: '发送消息' });
    assert.ok(await send.isDisabled(), 'a concrete model is required before starting');
    await input.press('Enter');
    assert.equal(calls.filter(({ method }) => method === 'session/start').length, 0);
    (await models.promise)({
      current: 'fixture/first',
      choices: [
        { id: 'fixture/first', name: 'First model', provider: 'fixture', current: true, recent: false },
        { id: 'fixture/other', name: 'Other model', provider: 'fixture', current: false, recent: false },
      ],
    });
    const picker = page.getByRole('button', { name: '切换模型' });
    await picker.click();
    await page.getByRole('option', { name: 'Other model' }).click();
    await page.waitForFunction(() => document.querySelector('.model-trigger')?.textContent === 'Other model');
    assert.equal(await input.inputValue(), 'Keep my project draft');
    await send.click();
    const finish = await start.promise;
    assert.equal(new URL(page.url()).pathname, '/projects/project');
    assert.ok(await send.isDisabled());
    const [request] = calls.filter(({ method }) => method === 'session/start');
    assert.deepEqual(request.params, {
      session_id: session.id,
      project_id: project.id,
      model: 'fixture/other',
      input_item_id: startedInput.id,
      input: { content: [{ kind: 'text', text: 'Keep my project draft' }] },
    });
    await input.press('Enter');
    assert.equal(calls.filter(({ method }) => method === 'session/start').length, 1);
    finish();
    await page.waitForURL(`**/sessions/${session.id}`);
    const sidebar = page.locator('[data-sidebar-projects]');
    await sidebar.getByText('Keep my project draft', { exact: true }).waitFor();
    await sidebar.getByRole('img', { name: '运行中' }).waitFor();
    assert.equal(await sidebar.locator('.session-counts').count(), 0);
    await page.locator(`[data-item="${startedInput.id}"]`).getByText('Keep my project draft').waitFor();
    await page.waitForFunction(() => document.querySelector('.composer textarea')?.value === '');
    assert.equal(calls.filter(({ method }) => method === 'session/send').length, 0);
    assert.deepEqual(
      calls.filter(({ method }) => method === 'watch/open').map(({ params }) => params.kind),
      ['catalog', 'session'],
    );
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});
