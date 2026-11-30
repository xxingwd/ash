import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { conversationTurn, messageItem, mockTurnConversation, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  for (const width of [1440, 375]) {
    const page = await browser.newPage({ viewport: { width, height: 960 } });
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    const sessionId = 'input-session';
    const turn = conversationTurn('execution', { sessionId });
    if (width === 375) turn.state.result = { kind: 'failed', error: 'fixture failure' };
    const agentSource = {
      kind: 'agent_finished',
      execution: { session_id: 'child', turn_id: 'child-exec' },
      result: { kind: 'stopped', reason: 'end_turn' },
    };
    const submission = (mode, order) => ({
      original_branch_id: `${sessionId}-branch`,
      original_mode: mode,
      queue_order: String(order),
      created_at: turn.created_at,
    });
    const items = [
      messageItem(turn.id, 'anchor', 0, 'start', {
        source: width === 375 ? agentSource : { kind: 'user' },
        submission: submission(width === 375 ? 'inject' : 'followup', 1),
      }),
      messageItem(turn.id, 'before', 1, 'Existing answer'),
      messageItem(turn.id, 'report', 2, '**Raw report**\nSecond line', {
        source: agentSource,
        submission: submission('inject', 2),
      }),
      messageItem(turn.id, 'after', 3, 'Final answer'),
    ];
    const { sockets } = await mockTurnConversation(page, { id: sessionId, turns: [turn], items });
    await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
    await waitForApp(page);
    const final = page.locator('[data-item="after"] .markdown');
    await final.waitFor();
    const answer = await final.elementHandle();
    assert.ok(answer);
    assert.equal(
      await page.getByRole('button', { name: '重新生成', exact: true }).count(),
      width === 375 ? 0 : 1,
    );
    assert.equal(await page.getByRole('button', { name: '重试输入', exact: true }).count(), 0);
    if (width === 375) {
      const anchor = page.locator('[data-item="anchor"]');
      await anchor.waitFor();
      assert.equal(await anchor.locator('a.input-source').getAttribute('href'), '/sessions/child');
      assert.match(await anchor.innerText(), /start/);
    } else {
      assert.equal(
        await page.locator('[data-item="anchor"]').innerText(),
        'start',
        'Human followup has no steer label',
      );
    }
    assert.equal(
      await page.locator('[data-item="report"]').count(),
      0,
      'Collapsed process does not mount its report',
    );
    await page.getByRole('button', { name: '展开执行过程', exact: true }).click();
    const report = page.locator('[data-item="report"]');
    await report.waitFor();
    assert.equal(
      sockets.calls.filter((call) => call.method === 'session/itemDetail').length,
      0,
      'The complete input overview does not trigger a detail fetch',
    );
    assert.match(
      await report.locator('.input-body').innerText(),
      /\*\*Raw report\*\*\nSecond line/,
      'The report remains unchanged plain text',
    );
    assert.equal(await report.locator('a.input-source').getAttribute('href'), '/sessions/child');
    assert.equal(await report.locator('strong').count(), 0);
    assert.ok(
      await answer.evaluate(
        (node) => node.isConnected && node === document.querySelector('[data-item="after"] .markdown'),
      ),
      'The final answer survives input rendering as the same node',
    );
    await page.getByRole('button', { name: '收起执行过程', exact: true }).click();
    assert.equal(await report.isVisible(), false);
    assert.ok(
      await answer.evaluate(
        (node) => node.isConnected && node === document.querySelector('[data-item="after"] .markdown'),
      ),
    );
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    assert.deepEqual(errors, []);
    await page.close();
  }
  console.log('Unified input source, plain text, disclosure and DOM continuity passed');
} finally {
  await browser.close();
}
