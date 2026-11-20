import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { chromium } from 'playwright';
import { botRestView, makeSession, mockRpc, waitForApp } from './test-helpers.js';

// Every HTTP request is intercepted. Saves exercise real handlers but can never reach a backend.
const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5301';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const session = makeSession('feedback-bot', 'render-project', {
  title: 'Feedback Bot',
  bot_enabled: true,
  workspace_id: 'render-project',
  revision: '1',
  profile: 'bot',
  model: 'fixture/coding',
});
const bot = {
  session,
  configuration: {
    name: 'Feedback Bot',
    model: 'fixture/coding',
    profile: { description: '', instructions: '', tools: [], skills: [], mcp_servers: [] },
    allowed_projects: [],
    enabled: true,
  },
  workspace: {
    id: 'render-project',
    name: 'Render fixture',
    directory: '/fixture/render',
    archived: false,
  },
};
const errors = [];

async function visibleFeedback(dialog, role, text) {
  const feedback = dialog.getByRole(role).filter({ hasText: text });
  await feedback.waitFor();
  const visible = await feedback.evaluate((node) => {
    const rect = node.getBoundingClientRect();
    const dialog = node.closest('[role="dialog"]').getBoundingClientRect();
    const hit = document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2);
    return (
      !node.closest('.scroll-viewport') &&
      rect.y >= dialog.y &&
      rect.bottom <= dialog.bottom &&
      (hit === node || node.contains(hit))
    );
  });
  assert.ok(visible, `${text}: feedback is visible outside the body scroller, not merely mounted`);
  const dialogBox = await dialog.boundingBox();
  for (const control of [dialog.getByRole('heading').first(), dialog.locator('.dialog-actions')]) {
    const box = await control.boundingBox();
    assert.ok(
      box.y >= dialogBox.y && box.y + box.height <= dialogBox.y + dialogBox.height,
      'Showing feedback keeps both the title and complete actions inside the dialog',
    );
  }
}

async function keyboard(page, height) {
  await page.evaluate((height) => {
    Object.defineProperties(visualViewport, {
      height: { configurable: true, value: height },
      offsetTop: { configurable: true, value: 18 },
    });
    visualViewport.dispatchEvent(new Event('resize'));
  }, height);
  await page.waitForFunction(() => document.documentElement.hasAttribute('data-keyboard'));
}

async function restoreViewport(page) {
  await page.evaluate(() => {
    delete visualViewport.height;
    delete visualViewport.offsetTop;
    visualViewport.dispatchEvent(new Event('resize'));
  });
  await page.waitForFunction(() => !document.documentElement.hasAttribute('data-keyboard'));
}

async function assertFeedback(page, dialog, touch, viewport, writes) {
  const label = 'Bot 名称';
  const input = dialog.getByRole('textbox', { name: label, exact: true });
  const save = dialog.getByRole('button', { name: '保存 Bot', exact: true });
  const fieldNode = await input.elementHandle();
  const saveNode = await save.elementHandle();
  const before = writes.length;
  await input.fill('');
  if (touch) await keyboard(page, Math.min(420, viewport.height - 190));
  // Count native submissions to catch a lost first tap (a second tap must not be needed).
  await dialog.locator('form').evaluate((form) => {
    window.feedbackSubmits = 0;
    form.addEventListener('submit', () => window.feedbackSubmits++);
  });
  if (touch) await save.tap();
  else await save.click();
  assert.equal(
    await page.evaluate(() => window.feedbackSubmits),
    1,
    'The first save interaction submits once',
  );
  assert.equal(writes.length, before, 'Local name validation never attempts a request');
  await visibleFeedback(dialog, 'alert', `${label}不能为空。`);
  if (touch) {
    assert.ok(
      await page.evaluate(() => document.documentElement.hasAttribute('data-keyboard')),
      'Moving focus to Save retains the keyboard frame until the viewport recovers',
    );
    const box = await dialog.boundingBox();
    assert.ok(
      box.y + box.height <= 18 + Math.min(420, viewport.height - 190),
      'Failed save stays above the keyboard',
    );
  }
  const body = dialog.locator('[aria-label$="配置"].scroll-viewport');
  await body.evaluate((node) => {
    node.scrollTop = node.scrollHeight;
  });
  await visibleFeedback(dialog, 'alert', '名称不能为空');
  await body.evaluate((node) => {
    node.scrollTop = 0;
  });
  // A rejected HTTP save also reports its result without moving focus or replacing the draft.
  await input.fill('Retained feedback draft');
  const response = page.waitForResponse((response) => response.request().method() === 'PUT');
  if (touch) await save.tap();
  else await save.click();
  await response;
  await visibleFeedback(dialog, 'alert', 'Fixture save rejected');
  assert.equal(writes.length, before + 1, 'Exactly one mocked save is attempted');
  assert.equal(await input.inputValue(), 'Retained feedback draft');
  assert.ok(await fieldNode.evaluate((node) => node.isConnected), 'Failed save retains the input node');
  assert.ok(await saveNode.evaluate((node) => node.isConnected), 'Failed save retains the save button');
  if (touch) await restoreViewport(page);
}

try {
  await mkdir('../tmp/ui-review', { recursive: true });
  for (const theme of ['light', 'dark']) {
    for (const viewport of [
      { width: 1440, height: 960 },
      { width: 375, height: 812 },
      { width: 320, height: 568 },
      { width: 812, height: 375 },
    ]) {
      console.log(`Checking form feedback: ${viewport.width}px ${theme}`);
      const touch = viewport.width < 1050;
      const context = await browser.newContext({ viewport, hasTouch: touch, colorScheme: theme });
      const page = await context.newPage();
      page.on('pageerror', (error) => errors.push(error.message));
      const writes = [];
      let subscription = 0;
      await mockRpc(page, (call) => {
        switch (call.method) {
          case 'initialize':
            return { protocol_version: 15, instance_id: 'bot-feedback-fixture' };
          case 'model/list':
            return { current: session.model, choices: [] };
          case 'terminal/list':
            return [];
          case 'subscription/unsubscribe':
            return null;
          case 'subscription/subscribe': {
            const scope = call.params.scope;
            return {
              subscription_id: String(++subscription),
              snapshot: {
                scope,
                projects: [],
                sessions: scope.kind === 'projects' ? [] : [session],
                turns: [],
                items: [],
                history: null,
                queue_range_id: null,
                queue_next: null,
                communications: { entries: [], before: null },
                branches:
                  scope.kind === 'session'
                    ? [{ id: `${session.id}-branch`, session_id: session.id, fork: null, head: null }]
                    : [],
              },
            };
          }
          default:
            throw new Error(`Unexpected feedback RPC: ${call.method}`);
        }
      });
      await page.route('**/api/**', async (route) => {
        const request = route.request();
        const path = new URL(request.url()).pathname;
        if (request.method() !== 'GET') {
          const data = request.postDataJSON();
          writes.push({ path, method: request.method(), data });
          assert.ok(path === '/api/bots' || path === '/api/bots/feedback-bot');
          return route.fulfill({
            status: request.method() === 'POST' ? 500 : 422,
            json: { error: 'Fixture save rejected' },
          });
        }
        const json =
          path === '/api/bots'
            ? { bots: [botRestView(bot)] }
            : path.endsWith('/accounts')
              ? { accounts: [] }
              : path === '/api/channels'
                ? []
                : {};
        return route.fulfill({ json });
      });
      await page.goto(`${base}/bots`);
      await waitForApp(page);
      if (viewport.width <= 700) await page.locator('#toggle-projects').click();
      await page.locator(`[data-bot="${session.id}"]`).click();
      if (viewport.width <= 1050) await page.locator('#toggle-agents').click();
      await page.getByRole('tab', { name: '信息', exact: true }).click();
      const detail = page.getByRole('region', { name: 'Bot 详情', exact: true });
      await detail.getByRole('button', { name: '编辑 Bot 配置' }).click();
      const dialog = page.locator('#bot-dialog');
      await dialog.waitFor();
      await dialog.evaluate((node) =>
        Promise.all(node.getAnimations().map((animation) => animation.finished)),
      );
      await assertFeedback(page, dialog, touch, viewport, writes);
      await page.screenshot({ path: `../tmp/ui-review/form-feedback-bot-${viewport.width}-${theme}.png` });
      await dialog.getByRole('button', { name: '取消', exact: true }).click();
      await dialog.waitFor({ state: 'hidden' });
      await page.goto(`${base}/bots`);
      await waitForApp(page);
      if (viewport.width <= 700) await page.locator('#toggle-projects').click();
      // An unconfirmed creation must keep its recovery explanation visible alongside Retry.
      await page.getByRole('button', { name: '新建 Bot', exact: true }).click();
      const creation = page.locator('#bot-dialog');
      await creation.getByRole('button', { name: '保存 Bot', exact: true }).click();
      await visibleFeedback(creation, 'alert', 'Fixture save rejected');
      await visibleFeedback(creation, 'status', '创建结果尚未确认');
      await creation.getByRole('button', { name: '重试创建 Bot', exact: true }).waitFor();
      assert.equal(writes.at(-1).method, 'POST');
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      await context.close();
    }
  }
  assert.deepEqual(errors, []);
  console.log('Bot configuration form feedback passed');
} finally {
  await browser.close();
}
