// Real App with the current JSON-RPC boundary; no production backend is modified.
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { notify } from './test-fixtures/rpc.js';
import { waitForApp } from './test-helpers.js';
import {
  conversationItem,
  conversationTurn,
  messageItem,
  mockTurnConversation,
} from './test-fixtures/conversation.js';
import { makeTurnSession } from './test-fixtures/turn.js';

const id = 'render-session',
  turnId = 'review-turn',
  nextTurnId = 'child-triggered-turn',
  child = 'review-child';
const ref = { kind: 'turn', target: { session_id: child, turn_id: 'child-turn' } };
const turn = conversationTurn(turnId);
const nextTurn = conversationTurn(nextTurnId, { parent: { kind: 'end_of_turn', turn_id: turnId } });
const submission = (mode, order) => ({
  original_branch_id: `${id}-branch`,
  original_mode: mode,
  queue_order: String(order),
  created_at: '2026-10-16T00:00:00Z',
});
const agentSource = { kind: 'agent', source: ref };
const childSession = makeTurnSession(child, 'render-project', {
  name: '测试助手',
  root_id: id,
  parent_id: id,
});
const summary = (name, position, phase, text = '') =>
  conversationItem(turnId, name, position, { kind: 'summary', phase, text });
const collaboratorPreview = '登录流程已验证，移动端还需要调整两处提示文案。';
const collaboratorFull = `${collaboratorPreview}\n完整记录：已复测空输入、网络超时和重试。`;
const image = { kind: 'image', content_index: 0, media_type: 'image/png', alt: '协作附件' };
const items = [
  messageItem(turnId, 'user', 0, '请验证登录流程。', {
    source: { kind: 'user' },
    submission: submission('followup', 0),
  }),
  messageItem(turnId, 'agent', 1, '', {
    source: agentSource,
    submission: submission('inject', 1),
    content: [{ kind: 'text', text: collaboratorPreview, truncated: true }],
    has_detail: true,
  }),
  messageItem(turnId, 'agent-finished', 2, '已完成', {
    source: {
      kind: 'agent_finished',
      execution: ref.target,
      result: { kind: 'stopped', reason: 'end_turn' },
    },
    submission: submission('inject', 2),
  }),
  messageItem(turnId, 'cancelled-request', 3, '请求已取消', {
    source: { kind: 'request_cancelled', request: ref },
    submission: submission('inject', 3),
  }),
  messageItem(turnId, 'agent-image', 9, '', {
    source: agentSource,
    submission: submission('steer', 4),
    content: [image],
  }),
  messageItem(turnId, 'unknown-agent', 10, '补充：请保留原始复测记录。', {
    source: { kind: 'agent', source: { kind: 'turn', target: { session_id: 'removed', turn_id: 'old' } } },
    submission: submission('inject', 5),
  }),
  summary('success', 4, 'finished', 'preview'),
  summary('running', 5, 'running'),
  summary('failed', 6, 'failed', 'short error'),
  summary('cancelled', 7, 'cancelled'),
  messageItem(turnId, 'answer', 11, '登录验证完成。'),
];
const openingInput = messageItem(nextTurnId, 'child-opener', 0, '请继续验证密码重置流程。', {
  source: agentSource,
  submission: submission('inject', 6),
});
const nextAnswer = messageItem(nextTurnId, 'next-answer', 1, '已复测密码重置流程。');
const members = items.slice(1, -1).sort((a, b) => a.position - b.position);
const cursor = (item) => ({ turn_id: turnId, item_id: item.id, position: item.position });
const range = {
  range_id: 'review-range',
  session_id: id,
  turn_id: turnId,
  start: 0,
  end: 12,
  before: null,
  after: null,
};
const details = [
  conversationItem(turnId, 'agent', 1, {
    kind: 'message',
    source: agentSource,
    content: [{ kind: 'text', text: collaboratorFull, truncated: false }],
    submission: submission('inject', 1),
    reply_to: null,
  }),
  conversationItem(turnId, 'success', 4, {
    kind: 'summary',
    progress: {
      kind: 'finished',
      text: 'Full summary details',
      covered: { kind: 'end_of_turn', turn_id: turnId },
      elapsed_seconds: 1,
    },
  }),
  conversationItem(turnId, 'failed', 6, {
    kind: 'summary',
    progress: { kind: 'failed', error: 'Full error <plain> details', elapsed_seconds: 1 },
  }),
];
const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false },
});
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  await mkdir('tmp/ui-review', { recursive: true });
  for (const [width, height, theme] of [
    [1440, 960, 'light'],
    [375, 812, 'dark'],
  ]) {
    const page = await browser.newPage({
      viewport: { width, height },
      colorScheme: theme,
      hasTouch: width < 400,
      reducedMotion: 'reduce',
    });
    page.setDefaultTimeout(10000);
    const errors = [],
      calls = [];
    page.on('pageerror', (error) => errors.push(error.message));
    await mockTurnConversation(page, {
      relatedSessions: [childSession],
      turns: [turn, nextTurn],
      items: [...items, openingInput, nextAnswer],
      details,
      handle(call, socket) {
        calls.push(call);
        if (call.params?.turn_id !== turnId) return;
        if (call.method !== 'session/timeline' && call.method !== 'session/groupItems') return;
        const page =
          call.method === 'session/timeline'
            ? {
                kind: 'timeline',
                page: {
                  range,
                  rows: [
                    { kind: 'item', item: items[0] },
                    {
                      kind: 'group',
                      start: cursor(members[0]),
                      end: cursor(members.at(-1)),
                      item_count: members.length,
                      stats: { tool_calls: 0, edited_files: 0, coverage: 'complete' },
                      active: true,
                      failed: true,
                    },
                    { kind: 'item', item: items.at(-1) },
                  ],
                },
              }
            : {
                kind: 'items',
                page: { range: { ...range, range_id: 'review-members', start: 1, end: 11 }, items: members },
              };
        notify(socket, 'page', {
          request_id: call.params.request_id,
          subscription_id: call.params.subscription_id,
          page,
        });
        return null;
      },
    });
    await page.goto(`${server.resolvedUrls.local[0]}sessions/${id}`, { waitUntil: 'commit' });
    try {
      await waitForApp(page);
    } catch (error) {
      console.error(
        'Page errors:',
        errors,
        'RPC:',
        calls.map((call) => call.method),
        'body:',
        (await page.locator('body').innerText()).slice(0, 1500),
      );
      throw error;
    }
    await page.evaluate((value) => {
      document.documentElement.dataset.theme = value;
      window.dispatchEvent(new Event('ash-theme-change'));
    }, theme);
    const entry = page.locator(`[data-turn="${turnId}"]`).first();
    await entry.getByText('请验证登录流程。', { exact: true }).waitFor();
    await entry.getByRole('button', { name: '展开执行过程', exact: true }).press('Enter');
    await entry.getByRole('button', { name: '展开过程分组', exact: true }).click();
    const agent = entry.locator('[data-item="agent"]');
    const trigger = agent.getByRole('button', { name: `${collaboratorPreview}…`, exact: true });
    await trigger.waitFor();
    for (const name of ['agent', 'agent-finished', 'agent-image']) {
      const row = entry.locator(`[data-item="${name}"]`);
      assert.equal(
        await row
          .locator('xpath=ancestor::*[contains(concat(" ", normalize-space(@class), " "), " user-step ")]')
          .count(),
        0,
      );
      const link = row.locator('a.input-source');
      assert.equal(await link.getAttribute('href'), `/sessions/${child}`);
      assert.equal(
        await link.locator('xpath=ancestor::button').count(),
        0,
        'the link is separate from expansion',
      );
    }
    assert.equal(await trigger.getAttribute('aria-expanded'), 'false');
    assert.equal(
      await agent.getByText(/完整记录/).count(),
      0,
      'collapsed messages do not mount the full text',
    );
    const imageRow = entry.locator('[data-item="agent-image"]');
    const imageTrigger = imageRow.getByRole('button', { name: '图片', exact: true });
    await imageTrigger.waitFor();
    assert.equal(await imageRow.locator('img').count(), 0, 'collapsed attachments are not mounted');
    for (const [name, label, text] of [
      ['user', null, '请验证登录流程。'],
      ['cancelled-request', '系统', '请求已取消'],
      ['unknown-agent', 'Agent', '补充：请保留原始复测记录。'],
      ['child-opener', '测试助手', '请继续验证密码重置流程。'],
    ]) {
      const row = page.locator(`.user-step [data-item="${name}"]`);
      await row.getByText(text).waitFor();
      assert.equal(await row.locator('button[aria-expanded]').count(), 0);
      if (label) await row.getByText(label, { exact: true }).waitFor();
      if (name === 'cancelled-request') assert.equal(await row.locator('a.input-source').count(), 0);
    }
    const success = entry.getByRole('button', { name: '上下文摘要', exact: true });
    await success.waitFor();
    assert.equal(await success.getAttribute('aria-expanded'), 'false');
    assert.equal(await success.locator('svg').count(), 1);
    assert.equal(
      calls.filter((call) => call.method === 'session/itemDetail').length,
      0,
      'collapsed summaries and collaboration messages do not read details',
    );
    await entry.getByText('正在压缩上下文…', { exact: true }).waitFor();
    await entry.getByText('上下文压缩已取消', { exact: true }).waitFor();
    assert.equal(await entry.getByRole('button', { name: '正在压缩上下文…' }).count(), 0);
    assert.equal(await entry.getByRole('button', { name: '上下文压缩已取消' }).count(), 0);
    await page.screenshot({ path: `tmp/ui-review/collaboration-${width}-${theme}-collapsed.png` });
    const button = await trigger.elementHandle();
    await trigger.press('Enter');
    await agent.getByText(/完整记录：已复测空输入、网络超时和重试/).waitFor();
    assert.equal(await trigger.getAttribute('aria-expanded'), 'true');
    assert.ok(await button.evaluate((node) => node.isConnected && document.activeElement === node));
    assert.deepEqual(
      calls.filter((call) => call.method === 'session/itemDetail').map((call) => call.params.item_id),
      ['agent'],
    );
    await trigger.blur();
    await page.screenshot({ path: `tmp/ui-review/collaboration-${width}-${theme}-expanded.png` });
    await trigger.press('Enter');
    assert.equal(await trigger.getAttribute('aria-expanded'), 'false');
    await agent.getByText(/完整记录/).waitFor({ state: 'detached' });
    await imageTrigger.press('Enter');
    await imageRow.locator('img[alt="协作附件"]').waitFor({ state: 'attached' });
    await imageTrigger.press('Enter');
    await success.focus();
    await success.press('Enter');
    await entry.getByText('Full summary details', { exact: true }).waitFor();
    assert.equal(await success.getAttribute('aria-expanded'), 'true');
    assert.deepEqual(
      calls.filter((call) => call.method === 'session/itemDetail').map((call) => call.params.item_id),
      ['agent', 'success'],
    );
    await success.blur();
    const failed = entry.getByRole('button', { name: '上下文压缩失败', exact: true });
    await failed.press('Enter');
    await entry.getByText('Full error <plain> details', { exact: true }).waitFor();
    assert.equal(await entry.locator('plain').count(), 0, 'errors render as text');
    assert.ok(
      await page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth),
      'no page horizontal overflow',
    );
    assert.deepEqual(errors, []);
    await page.close();
    console.log(`Conversation regression passed: ${width}px ${theme}`);
  }
  // Read the same relationship in the opposite direction, from the child session.
  const page = await browser.newPage();
  page.setDefaultTimeout(10000);
  const parentSource = {
    kind: 'agent',
    source: { kind: 'turn', target: { session_id: id, turn_id: turnId } },
  };
  const childTurn = conversationTurn(ref.target.turn_id, { sessionId: child });
  await mockTurnConversation(page, {
    id: child,
    session: childSession,
    relatedSessions: [makeTurnSession(id, 'render-project', { name: '主助手' })],
    turns: [childTurn],
    items: [
      messageItem(childTurn.id, 'parent-opener', 0, '验证登录流程。', {
        source: parentSource,
        submission: { ...submission('followup', 0), original_branch_id: childTurn.branch_id },
      }),
      messageItem(childTurn.id, 'parent-input', 1, '请同时验证超时场景。', {
        source: parentSource,
        submission: { ...submission('inject', 1), original_branch_id: childTurn.branch_id },
      }),
      messageItem(childTurn.id, 'child-answer', 2, '已验证。'),
    ],
  });
  await page.goto(`${server.resolvedUrls.local[0]}sessions/${child}`, { waitUntil: 'commit' });
  await waitForApp(page);
  await page.getByRole('button', { name: '展开执行过程', exact: true }).press('Enter');
  const parentInput = page.locator('.user-step [data-item="parent-input"]');
  await parentInput.getByText('请同时验证超时场景。').waitFor();
  assert.equal(
    await parentInput.getByRole('link', { name: '主助手' }).getAttribute('href'),
    `/sessions/${id}`,
  );
  assert.equal(await parentInput.locator('button[aria-expanded]').count(), 0);
  await page.close();
  console.log('Parent Agent input in the receiving child session retains its bubble');
} finally {
  await browser?.close();
  await server.close();
}
