import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { turnSnapshot, makeTurnSession, mockTurnRpc } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const project = {
  id: 'board-navigation-project',
  directory: '/fixture/board-navigation',
  name: '看板导航',
  archived: false,
};

async function fixture(viewport = { width: 1440, height: 960 }) {
  const page = await browser.newPage({ viewport });
  page.setDefaultTimeout(5000);
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const sessions = [
    makeTurnSession('board-a', project.id, { title: 'Agent A' }),
    makeTurnSession('board-b', project.id, { title: 'Agent B' }),
  ];
  const subscriptions = new Map();
  const calls = [];
  const create = { started: Promise.withResolvers(), release: Promise.withResolvers() };
  const copy = { started: Promise.withResolvers(), release: Promise.withResolvers() };
  const sendStarted = Promise.withResolvers();
  let serial = 0;
  function publish(session) {
    sessions.push(session);
    for (const [subscription_id, { socket, scope }] of subscriptions) {
      if (scope.kind === 'projects') continue;
      socket.send(
        JSON.stringify({
          jsonrpc: '2.0',
          method: 'event',
          params: { subscription_id, event: { kind: 'session', view: session } },
        }),
      );
    }
  }
  await mockTurnRpc(page, async (call, socket) => {
    calls.push(call);
    switch (call.method) {
      case 'model/list':
        return {
          current: 'fixture/coding',
          choices: [
            {
              id: 'fixture/coding',
              name: 'Fixture coding',
              provider: 'fixture',
              current: true,
              recent: true,
            },
          ],
        };
      case 'subscription/subscribe': {
        const scope = call.params.scope;
        const subscription_id = String(++serial);
        subscriptions.set(subscription_id, { socket, scope });
        return {
          subscription_id,
          snapshot: turnSnapshot(scope, [project], sessions),
        };
      }
      case 'subscription/unsubscribe':
        subscriptions.delete(call.params.subscription_id);
        return null;
      case 'session/start':
        create.started.resolve(call.params);
        await create.release.promise;
        publish(makeTurnSession(call.params.session_id, project.id));
        sendStarted.resolve(call.params);
        return {
          session_id: call.params.session_id,
          branch_id: `${call.params.session_id}-branch`,
          input_item_id: call.params.input_item_id,
        };
      case 'session/copy':
        copy.started.resolve(call.params);
        await copy.release.promise;
        publish(
          makeTurnSession(call.params.session_id, project.id, {
            title: 'Agent A copy',
            origin: { session_id: call.params.source_session_id },
          }),
        );
        return null;
      default:
        throw new Error(`Unexpected board navigation RPC: ${call.method}`);
    }
  });
  const card = (id) => page.locator(`[data-board-project="${project.id}"] .agent-card[data-session="${id}"]`);
  return { page, errors, calls, create, copy, card, sendStarted };
}

async function waitForSend(page, id) {
  await page.waitForFunction(async (id) => {
    const { sessionViews } = await import('/src/session-view.ts');
    return sessionViews.get(id)?.inflight.send === null;
  }, id);
}

/** @type {Array<[string, (context: Awaited<ReturnType<typeof fixture>>) => Promise<void>, { width: number, height: number }?]>} */
const scenarios = [
  [
    'narrow board projects expose a usable preview composer',
    async ({ page, create }) => {
      await page.goto(`${base}/board`, { waitUntil: 'commit' });

      await page
        .locator('.board-scroll')
        .getByRole('button', { name: `在 ${project.name} 中新建会话`, exact: true })
        .click();
      await page.waitForURL(`**/board/projects/${project.id}`);
      await page.evaluate(
        () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
      );
      const input = page.locator('#message-input-preview');
      await input.waitFor({ state: 'visible' });
      await input.fill('手机看板项目草稿');
      const geometry = await input.evaluate((node) => ({
        fontSize: parseFloat(getComputedStyle(node).fontSize),
        width: node.getBoundingClientRect().width,
        pageWidth: document.documentElement.scrollWidth,
        viewport: innerWidth,
      }));
      assert.ok(geometry.fontSize >= 16, `Mobile preview text is at least 16px: ${JSON.stringify(geometry)}`);
      assert.ok(geometry.width > 0, 'The actual preview input is open, not just the board project heading');
      assert.ok(geometry.pageWidth <= geometry.viewport, 'The open preview does not overflow horizontally');
      const send = await page.locator('#send-preview').boundingBox();
      assert.ok(send.width >= 44 && send.height >= 44, 'The preview send button has a touch-sized target');
      await page.locator('.drawer-agents').waitFor({ state: 'visible' });
      await input.press('Enter');
      const request = await create.started.promise;
      create.release.resolve();
      await page.waitForURL(`**/board/sessions/${request.session_id}`);
      assert.equal(new URL(page.url()).pathname, `/board/sessions/${request.session_id}`);
      assert.ok(await input.isVisible(), 'First-send promotion keeps the narrow preview input visible');
      assert.ok(
        await page.locator('.drawer-agents').isVisible(),
        'First-send promotion keeps the workspace drawer open',
      );
    },
    { width: 375, height: 812 },
  ],
  [
    'preview creation follows the same draft into the primary pane and survives reload',
    async ({ page, create, calls, sendStarted }) => {
      await page.goto(`${base}/board/projects/${project.id}`, { waitUntil: 'commit' });

      await page.locator('.model-trigger').waitFor();
      const text = '首次发送期间切换到正式会话的草稿';
      await page.locator('#message-input-preview').fill(text);
      await page.locator('#message-input-preview').press('Enter');
      const request = await create.started.promise;
      await page.getByRole('link', { name: '项目', exact: true }).click();
      const add = page.getByRole('button', { name: `在 ${project.name} 中新建会话`, exact: true });
      await add.locator('..').hover();
      await add.click();
      await page.waitForURL(`**/projects/${project.id}`);
      assert.equal(await page.locator('#message-input').inputValue(), text);
      const primary = await page.locator('#message-input').elementHandle();
      await page.locator('#message-input').fill(`${text} (edited)`);
      create.release.resolve();
      await sendStarted.promise;
      await page.waitForURL(`**/sessions/${request.session_id}`);
      await waitForSend(page, request.session_id);
      assert.equal(
        new URL(page.url()).pathname,
        `/sessions/${request.session_id}`,
        'Promotion updates the pane currently showing the shared draft',
      );
      assert.ok(
        await primary.evaluate((node) => node.isConnected),
        'Promotion retains the primary input node',
      );
      assert.equal(await page.locator('#message-input').inputValue(), `${text} (edited)`);
      await page.evaluate(() => window.dispatchEvent(new Event('pagehide')));
      await page.reload({ waitUntil: 'commit' });

      assert.equal(new URL(page.url()).pathname, `/sessions/${request.session_id}`);
      await page.locator('#message-input').waitFor();
      assert.equal(
        await page.locator('#message-input').inputValue(),
        `${text} (edited)`,
        'Reload restores the promoted session draft, not an empty project draft',
      );
      assert.equal(calls.filter((call) => call.method === 'session/start').length, 1);
      assert.equal(
        calls.filter((call) => call.method === 'session/send').length,
        0,
        'Reload does not resend',
      );
    },
  ],
  [
    'primary creation follows the same draft into the board preview',
    async ({ page, create, calls, sendStarted }) => {
      await page.goto(`${base}/projects/${project.id}`, { waitUntil: 'commit' });

      await page.locator('.model-trigger').waitFor();
      const text = '首次发送期间切换到看板的草稿';
      await page.locator('#message-input').fill(text);
      await page.locator('#message-input').press('Enter');
      const request = await create.started.promise;
      await page.getByRole('link', { name: '看板', exact: true }).click();
      const add = page
        .locator('.board-scroll')
        .getByRole('button', { name: `在 ${project.name} 中新建会话`, exact: true });
      await add.locator('..').hover();
      await add.click();
      await page.waitForURL(`**/board/projects/${project.id}`);
      const input = page.locator('#message-input-preview');
      assert.equal(await input.inputValue(), text);
      const preview = await input.elementHandle();
      await input.fill(`${text} (edited)`);
      create.release.resolve();
      await sendStarted.promise;
      await page.waitForURL(`**/board/sessions/${request.session_id}`);
      await waitForSend(page, request.session_id);
      assert.equal(
        new URL(page.url()).pathname,
        `/board/sessions/${request.session_id}`,
        'Promotion follows the shared draft into the board preview',
      );
      assert.ok(
        await preview.evaluate((node) => node.isConnected),
        'Promotion retains the preview input node',
      );
      assert.equal(await input.inputValue(), `${text} (edited)`);
      assert.equal(
        await page.locator('.conversation-pane[data-pane="preview"]').getAttribute('data-session'),
        request.session_id,
      );
      assert.equal(calls.filter((call) => call.method === 'session/start').length, 1);
      assert.equal(calls.filter((call) => call.method === 'session/send').length, 0);
    },
  ],
  [
    'a delayed board copy does not steal a newly selected preview or its draft',
    async ({ page, copy, card }) => {
      await page.goto(`${base}/board/sessions/board-a`, { waitUntil: 'commit' });

      await card('board-a').click({ button: 'right' });
      await page.getByRole('menuitem', { name: '复制会话', exact: true }).click();
      const request = await copy.started.promise;
      await card('board-b').click();
      await page.waitForURL('**/board/sessions/board-b');
      const input = page.locator('#message-input-preview');
      await input.fill('保留 Agent B 的输入草稿');
      const node = await input.elementHandle();
      const selectedUrl = page.url();
      copy.release.resolve();
      await card(request.session_id).waitFor();
      await page.waitForFunction(async () => {
        const { ui } = await import('/src/store.ts');
        return ui.busy === null;
      });
      assert.equal(page.url(), selectedUrl, 'The copy result must not navigate away from Agent B');
      assert.equal(
        await page.locator('.conversation-pane[data-pane="preview"]').getAttribute('data-session'),
        'board-b',
      );
      assert.equal(await input.inputValue(), '保留 Agent B 的输入草稿');
      assert.ok(await node.evaluate((node) => node.isConnected), 'Background copy retains Agent B input');
    },
  ],
];

const failures = [];
try {
  for (const [name, run, viewport] of scenarios) {
    const context = await fixture(viewport);
    try {
      await run(context);
      assert.deepEqual(context.errors, []);
      console.log(`PASS ${name}`);
    } catch (error) {
      failures.push(new Error(name, { cause: error }));
      console.error(`FAIL ${name}: ${error.stack}`);
    } finally {
      context.create.release.resolve();
      context.copy.release.resolve();
      await context.page.close();
    }
  }
  if (failures.length) throw new AggregateError(failures, 'Board navigation regressions');
} finally {
  await browser.close();
}
