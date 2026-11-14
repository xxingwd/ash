import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  makeBranch,
  makeMessage,
  makeSession,
  mockRpc,
  textPart,
  waitForApp,
  expandProcesses,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  for (const width of [1440, 375]) {
    const page = await browser.newPage({ viewport: { width, height: 960 } });
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    const project = { id: 'input-project', directory: '/fixture/input', name: 'Input', archived: false };
    const session = makeSession('input-session', project.id);
    const anchor = makeMessage('anchor', session.id, [textPart('anchor-text', 'start')], {
      role: 'user',
      execution: null,
      queue_order: '1',
      queue: { kind: 'claimed', by: 'execution' },
    });
    const output = makeMessage(
      'execution',
      session.id,
      [
        textPart('before', 'Existing answer'),
        { id: 'receipt', body: { kind: 'received', input_ids: ['report'] } },
        textPart('after', 'Final answer'),
      ],
      { parent_id: anchor.id, reply_to: { session_id: session.id, message_id: anchor.id, part_id: null } },
    );
    const report = makeMessage(
      'report',
      session.id,
      [textPart('report-text', '**Raw report**\nSecond line')],
      {
        role: 'user',
        mode: 'inject',
        execution: null,
        queue_order: '2',
        origin: {
          kind: 'agent_finished',
          execution: { session_id: 'child', message_id: 'child-exec', part_id: null },
          result: { kind: 'stopped', reason: 'end_turn' },
        },
        queue: {
          kind: 'consumed',
          by: { session_id: session.id, message_id: output.id, part_id: 'receipt' },
        },
      },
    );
    if (width === 375) {
      anchor.mode = 'inject';
      anchor.origin = report.origin;
      output.execution.result = { kind: 'failed', error: 'fixture failure' };
    }
    let serial = 0;
    await page.addInitScript(
      ({ project, session }) =>
        localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id })),
      { project, session },
    );
    const sockets = await mockRpc(page, (call, socket) => {
      switch (call.method) {
        case 'initialize':
          return { protocol_version: 12, instance_id: 'unified-input' };
        case 'model/list':
          return { current: '', choices: [] };
        case 'subscription/unsubscribe':
        case 'subscription/releaseRange':
          return null;
        case 'subscription/subscribe':
          return {
            subscription_id: String(++serial),
            snapshot: {
              scope: call.params.scope,
              projects: call.params.scope.kind === 'projects' ? [project] : [],
              sessions: call.params.scope.kind === 'projects' ? [] : [session],
              messages: call.params.scope.kind === 'session' ? [anchor, output] : [],
              branches: call.params.scope.kind === 'session' ? [makeBranch(session.id, output.id)] : [],
            },
          };
        case 'session/inputs':
          assert.deepEqual(call.params.input_ids, [report.id]);
          return [sockets.messageView(report)];
        case 'session/detail':
          assert.equal(call.params.message_id, report.id);
          socket.send(
            JSON.stringify({
              jsonrpc: '2.0',
              method: 'page',
              params: {
                subscription_id: call.params.subscription_id,
                request_id: call.params.request_id,
                page: { kind: 'message', range_id: 'report-detail', message: sockets.messageView(report) },
              },
            }),
          );
          return null;
        default:
          throw new Error(`Unexpected ${call.method}`);
      }
    });
    await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
    await waitForApp(page);
    await expandProcesses(page);
    assert.equal(
      await page.getByRole('button', { name: '重新生成', exact: true }).count(),
      width === 375 ? 0 : 1,
    );
    assert.equal(await page.getByRole('button', { name: '重试输入', exact: true }).count(), 0);
    if (width === 375) {
      const anchor = page.locator('#message-anchor .user-step');
      await anchor.waitFor();
      assert.equal(await anchor.locator('a.input-source').getAttribute('href'), '/sessions/child');
      assert.match(await anchor.innerText(), /start/);
    }
    const reportBubble = page.locator('.user-step').filter({ has: page.locator('[data-input="report"]') });
    await reportBubble.waitFor();
    assert.equal(
      sockets.calls.filter((call) => call.method === 'session/detail').length,
      0,
      'A role input renders from session/inputs, not a collapsed detail fetch',
    );
    const answer = await page.locator('[data-step="text"] .markdown').first().elementHandle();
    assert.equal(
      await reportBubble.locator('.prose').textContent(),
      '完成 **Raw report**\nSecond line',
      'The completion source label precedes the unchanged plain-text input',
    );
    assert.equal(await reportBubble.locator('a.input-source').getAttribute('href'), '/sessions/child');
    assert.equal(await reportBubble.locator('strong').count(), 0);
    assert.ok(await answer.evaluate((node) => node.isConnected), 'Unrelated answer survives input rendering');
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    assert.deepEqual(errors, []);
    await page.close();
  }
  console.log('Unified input lazy details, trusted origin, collapse cleanup and DOM continuity passed');
} finally {
  await browser.close();
}
