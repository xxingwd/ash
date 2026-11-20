import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  makeMessage,
  makeBranch,
  textPart,
  toolPart,
  makeSession,
  mockRpc,
  openSettings,
  waitForApp,
  zeroUsage,
  expandProcesses,
  toolPreview,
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
    makeSession('root', project.id),
    makeSession('child', project.id, { parent_id: 'root', root_id: 'root', name: 'atlas' }),
    makeSession('archived', project.id, { archived: true, title: '归档检查' }),
  ];
  const input = makeMessage('queued-input', 'root', [textPart('input-text', '检查状态更新')], {
    role: 'user',
    queue_order: '1',
    queue: { kind: 'queued' },
    execution: null,
  });
  const output = makeMessage('output', 'root', [
    toolPart({
      id: 'read',
      name: 'bash',
      preview: toolPreview('pwd'),
      input: { command: 'pwd' },
      result: { kind: 'ok', text: 'fixture', attachments: [] },
    }),
    { id: 'thought', body: { kind: 'reasoning', text: '保留展开状态', elapsed_seconds: 1, finished: true } },
    textPart(
      'output-text',
      Array.from({ length: 80 }, (_, i) => `历史段落 ${i}，选区、阅读位置和内容节点应保持稳定。`).join(
        '\n\n',
      ),
    ),
  ]);
  let registration = 0,
    projectSubscription,
    detailSubscription;
  await page.addInitScript(
    (project) =>
      localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: 'root' })),
    project,
  );
  const sockets = await mockRpc(page, (call) => {
    calls.push(call.method);
    if (call.method === 'initialize') return { protocol_version: 15, instance_id: 'fixture-instance' };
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
        id = String(++registration);
      if (scope.kind === 'project') projectSubscription = id;
      if (scope.kind === 'session' && scope.session_id === 'root') detailSubscription = id;
      return {
        subscription_id: id,
        snapshot: {
          scope,
          projects: scope.kind === 'projects' ? [project] : [],
          sessions: scope.kind === 'projects' ? [] : sessions,
          messages: scope.kind === 'session' ? [input, output] : [],
          branches: scope.kind === 'session' ? [makeBranch('root', 'output')] : [],
        },
      };
    }
    throw new Error(`Unexpected stability RPC: ${call.method}`);
  });
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  await expandProcesses(page);
  await page.locator('#message-output [data-step="text"] .markdown p').first().waitFor();
  await frames(page);
  async function emit(event) {
    if (event.kind === 'message_baseline') {
      event = { ...event, message: sockets.messageView(event.message) };
      if (event.message.origin?.kind === 'agent')
        await emit({
          kind: 'communication',
          preview: {
            id: event.message.id,
            session_id: event.message.session_id,
            source: event.message.origin.source,
            queue: event.message.queue,
            created_at: event.message.created_at,
            text: [...(event.message.parts.find((part) => part.body.kind === 'text')?.body.text ?? '')]
              .slice(0, 160)
              .join(''),
          },
        });
    }
    for (const socket of sockets)
      socket.send(
        JSON.stringify({
          jsonrpc: '2.0',
          method: 'event',
          params: {
            subscription_id: event.kind === 'session' ? projectSubscription : detailSubscription,
            event,
          },
        }),
      );
    await frames(page);
  }
  return { page, sessions, input, output, calls, errors, emit };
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
    async ({ page, sessions, emit }) => {
      const button = page.locator('.agent-member .agent-row').first();
      await button.focus();
      const original = await button.elementHandle();
      sessions[0] = { ...sessions[0], revision: '2', usage: { ...zeroUsage, input_tokens: 123 } };
      await emit({ kind: 'session', view: sessions[0] });
      await page.locator('.agent-meta').filter({ hasText: '123' }).waitFor();
      assert.ok(await original.evaluate((node) => node.isConnected && node === document.activeElement));
    },
  ],
  [
    'Agent folds retain descendant state and sent-message nodes',
    async ({ page, input, emit }) => {
      await emit({
        kind: 'session',
        view: makeSession('grandchild', 'project', { parent_id: 'child', root_id: 'root', name: 'nova' }),
      });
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
      const communication = {
        ...input,
        id: 'fold-message',
        origin: { kind: 'agent', source: { session_id: 'root', message_id: 'output', part_id: 'send' } },
      };
      await emit({ kind: 'message_baseline', range_id: 'fixture-live', message: communication });
      const message = await page.locator('[data-communication="fold-message"]').elementHandle();
      const sender = page.locator('[data-sent="root"] .agent-sent-row');
      await sender.click();
      assert.ok(await message.evaluate((node) => node.isConnected));
      assert.equal(await page.locator('[data-communication="fold-message"]').isVisible(), false);
      await sender.click();
      assert.ok(
        await message.evaluate(
          (node) => node === document.querySelector('[data-communication="fold-message"]'),
        ),
      );
    },
  ],
  [
    'archived metadata updates retain the focused action',
    async ({ page, sessions, emit }) => {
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
          await emit({ kind: 'session', view: sessions[2] });
          await page.getByText(sessions[2].title, { exact: true }).waitFor();
          assert.ok(await original.evaluate((node) => node.isConnected && node === document.activeElement));
        }
    },
  ],
  [
    'command results survive background session updates',
    async ({ page, sessions, emit }) => {
      await page.locator('#show-commands').click();
      const search = page.getByRole('combobox', { name: '搜索命令或会话' });
      await search.fill('新建会话');
      const option = page.getByRole('option', { name: /新建会话/ });
      const original = await option.elementHandle();
      sessions[0] = { ...sessions[0], revision: '2', usage: { ...zeroUsage, input_tokens: 123 } };
      await emit({ kind: 'session', view: sessions[0] });
      assert.ok(await original.evaluate((node) => node.isConnected));
      assert.ok(await search.evaluate((node) => node === document.activeElement));
    },
  ],
  [
    'claiming a queued input moves it into history and retains existing content',
    async ({ page, input, emit }) => {
      await page.locator('[data-pending-entry="queued-input"]').waitFor();
      assert.equal(await page.locator('#message-queued-input').count(), 0);
      const output = await page.locator('#message-output .step-content').first().elementHandle();
      await emit({
        kind: 'message_baseline',
        range_id: 'fixture-live',
        message: { ...input, parent_id: 'output', queue: { kind: 'claimed', by: 'next' } },
      });
      await emit({ kind: 'branch', branch: makeBranch('root', input.id) });
      await page.locator('#message-queued-input .step-content').waitFor();
      await page.locator('[data-pending-entry="queued-input"]').waitFor({ state: 'detached' });
      assert.ok(
        await output.evaluate((node) => node.isConnected),
        'Existing history stays mounted when queued input starts',
      );
    },
  ],
  [
    'Agent message processing updates retain the focused message',
    async ({ page, sessions, input, emit }) => {
      const communication = {
        ...input,
        id: 'communication',
        origin: { kind: 'agent', source: { session_id: 'root', message_id: 'output', part_id: 'send' } },
      };
      await emit({ kind: 'message_baseline', range_id: 'fixture-live', message: communication });
      const fold = page.locator('[data-collaboration="root"]');
      assert.equal(
        await page.locator('[data-collaboration="child"]').count(),
        1,
        'Child Agents start expanded',
      );
      assert.equal(
        await page.locator('[data-communication="communication"]').count(),
        1,
        'Sent messages start expanded',
      );
      const sent = page.locator('[data-sent="root"]');
      const row = page.locator('[data-communication="communication"]');
      sessions[0] = { ...sessions[0], revision: '3', name: '一个很长的发送方名称不应该把方向拆成多行' };
      await emit({ kind: 'session', view: sessions[0] });
      assert.equal(
        await fold.locator('.agent-fold-toggle').getAttribute('aria-expanded'),
        'true',
        'Status updates keep a manual fold',
      );
      assert.equal(
        await sent.locator('.agent-sent-row').getAttribute('aria-expanded'),
        'true',
        'Status updates keep sent messages open',
      );
      for (const id of ['communication-2', 'communication-3', 'communication-4']) {
        await emit({ kind: 'message_baseline', range_id: 'fixture-live', message: { ...communication, id } });
      }
      const fit = await sent.locator('.agent-sent-messages').evaluate((node) => {
        const visible = [...node.children]
          .slice(0, 3)
          .reduce((sum, item) => sum + item.getBoundingClientRect().height, 0);
        return {
          count: node.children.length,
          overflow: node.scrollHeight - node.clientHeight,
          delta: Math.abs(node.clientHeight - visible),
        };
      });
      assert.equal(fit.count, 4, 'All sent messages stay mounted');
      assert.ok(fit.overflow > 1, 'Messages beyond three scroll inside the sender list');
      assert.ok(fit.delta <= 1, `Sender list should show three messages, off by ${fit.delta}px`);
      const route = row.locator('.agent-route');
      await route.getByRole('button', { name: sessions[0].name }).first().waitFor();
      const geometry = await route.evaluate((node) => ({
        wrap: getComputedStyle(node).flexWrap,
        overflow: node.scrollWidth - node.clientWidth,
        ends: [...node.querySelectorAll('.agent-route-end')].map((end) => getComputedStyle(end).whiteSpace),
      }));
      assert.equal(geometry.wrap, 'nowrap', 'Agent routes stay on one line');
      assert.ok(geometry.overflow <= 1, `Agent route overflows by ${geometry.overflow}px`);
      assert.ok(geometry.ends.every((value) => value === 'nowrap'));
      const button = row.getByRole('button').first();
      await button.focus();
      const original = await row.elementHandle();
      const focused = await button.elementHandle();
      await emit({
        kind: 'message_baseline',
        range_id: 'fixture-live',
        message: {
          ...communication,
          queue: { kind: 'consumed', by: { session_id: 'root', message_id: 'output', part_id: 'read' } },
        },
      });
      await row.getByText('已消费', { exact: true }).waitFor();
      assert.ok(await original.evaluate((node) => node.isConnected));
      assert.ok(await focused.evaluate((node) => node.isConnected && node === document.activeElement));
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
        .locator('#message-output [data-step="text"] .markdown p')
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
    async ({ page, emit }) => {
      await page.locator('#conversation').evaluate((node) => {
        node.scrollTop = node.scrollHeight;
      });
      await frames(page);
      const before = await page.locator('#conversation').evaluate((node) => node.scrollTop);
      await page
        .locator('#message-output [data-step="text"] .markdown p')
        .last()
        .evaluate((node) => {
          const range = document.createRange();
          range.selectNodeContents(node);
          const selection = window.getSelection();
          selection.removeAllRanges();
          selection.addRange(range);
        });
      const selected = await page.evaluate(() => window.getSelection().toString());
      await emit({
        kind: 'message_baseline',
        range_id: 'fixture-live',
        message: makeMessage(
          'live',
          'root',
          [textPart('live-text', Array(30).fill('正在输出新的内容').join('\n\n'))],
          { parent_id: 'output', execution: { kind: 'running', started_at: '', usage: zeroUsage } },
        ),
      });
      await emit({ kind: 'branch', branch: makeBranch('root', 'live') });
      await page.locator('#message-live .markdown p').nth(29).waitFor();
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
