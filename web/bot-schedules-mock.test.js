import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { fileURLToPath } from 'node:url';
import { botRestView, makeTurnSession, mockTurnRpc, turnFixture, waitForApp } from './test-helpers.js';

// The entire API is intercepted; no writes or scripts reach a real backend.
const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false, watch: null },
});
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const session = makeTurnSession('schedule-bot', 'schedule-project', {
  title: 'Schedule Bot',
  bot_enabled: true,
  workspace_id: 'schedule-project',
  revision: '1',
  profile: 'bot',
  model: 'fixture/coding',
});
const bot = {
  session,
  configuration: {
    name: 'Schedule Bot',
    model: 'fixture/coding',
    profile: { description: '', instructions: '', tools: [], skills: [], mcp_servers: [] },
    allowed_projects: [],
    enabled: true,
  },
  workspace: { id: 'schedule-project', name: 'Fixture', directory: '/fixture', archived: false },
};
const run = {
  scheduled_at: 123456789,
  started_at: null,
  finished_at: null,
  status: 'succeeded',
  notification: 'none',
  delivered: null,
  branch_id: null,
  exit_code: 0,
  signal: null,
  duration_ms: 5,
  error: null,
  stdout_truncated: false,
  stderr_truncated: true,
};
try {
  await server.listen();
  for (const viewport of [
    { width: 1440, height: 960 },
    { width: 375, height: 812 },
  ]) {
    const page = await browser.newPage({ viewport });
    let saved;
    let revision = 0;
    let details = 0;
    let detailStarted;
    const detailRequest = new Promise((resolve) => (detailStarted = resolve));
    let releaseDetail;
    const detailGate = new Promise((resolve) => (releaseDetail = resolve));
    const writes = [];
    await mockTurnRpc(page, (call, _socket, metadata) => {
      switch (call.method) {
        case 'model/list':
          return { current: session.model, choices: [] };
        case 'terminal/list':
          return [];
        case 'subscription/unsubscribe':
          return null;
        case 'subscription/subscribe':
          metadata.seed(turnFixture(call.params.scope, [bot.workspace], [session]));
          return null;
        default:
          throw new Error(`Unexpected RPC: ${call.method}`);
      }
    });
    await page.route('**/api/**', async (route) => {
      const request = route.request();
      const path = new URL(request.url()).pathname;
      if (path.endsWith('/schedules')) {
        if (request.method() === 'POST') {
          writes.push(request);
          saved = {
            id: 'task',
            bot_id: session.id,
            revision: ++revision,
            config: request.postDataJSON(),
            next_at: 123456789,
            running_at: null,
            last_run: run,
          };
          return route.fulfill({ json: saved });
        }
        return route.fulfill({ json: { schedules: saved ? [saved] : [] } });
      }
      if (path.endsWith('/schedules/task/runs/123456789')) {
        details++;
        if (details === 2) {
          detailStarted();
          await detailGate;
          return route.fulfill({ status: 500, json: { error: 'Fixture detail failed' } });
        }
        return route.fulfill({ json: { ...run, stdout: 'fixture stdout', stderr: 'fixture stderr' } });
      }
      if (path.endsWith('/schedules/task/runs'))
        return route.fulfill({ json: { runs: [run], next_before: null } });
      if (path.endsWith('/schedules/task')) {
        writes.push(request);
        if (request.method() === 'PUT') {
          const body = request.postDataJSON();
          assert.equal(body.expected_revision, revision);
          saved = { ...saved, revision: ++revision, config: body.config };
          return route.fulfill({ json: saved });
        }
        saved = undefined;
        return route.fulfill({ status: 204 });
      }
      return route.fulfill({
        json:
          path === '/api/bots'
            ? { bots: [botRestView(bot)] }
            : path.endsWith('/accounts')
              ? { accounts: [] }
              : path === '/api/channels'
                ? []
                : {},
      });
    });
    await page.goto(`${server.resolvedUrls.local[0]}bots`);
    await waitForApp(page);
    if (viewport.width <= 700) await page.locator('#toggle-projects').click();
    await page.locator('[data-bot="schedule-bot"]').click();
    if (viewport.width <= 1050) await page.locator('#toggle-agents').click();
    await page.getByRole('tab', { name: '信息', exact: true }).click();
    const section = page.getByRole('region', { name: '定时任务', exact: true });
    await section.getByRole('button', { name: '添加任务' }).click();
    await section.getByRole('textbox', { name: '名称', exact: true }).fill('Fixture script');
    await section.getByRole('button', { name: '任务类型' }).click();
    await page.getByRole('option', { name: '脚本', exact: true }).click();
    await section.getByRole('textbox', { name: '脚本', exact: true }).fill('echo fixture');
    await section.getByRole('button', { name: '保存', exact: true }).click();
    await section.getByRole('alert').filter({ hasText: '确认脚本风险' }).waitFor();
    assert.equal(writes.length, 0);
    await section.getByText('我确认以宿主权限执行此脚本及其通知设置', { exact: true }).click();
    await section.getByRole('button', { name: '保存', exact: true }).click();
    const row = section.locator('li').filter({ hasText: 'Fixture script' });
    await row.waitFor();
    assert.equal(writes[0].headers()['x-ash-confirm-script'], 'true');
    assert.equal('interpreter' in writes[0].postDataJSON().action, false);
    assert.equal(writes[0].postDataJSON().action.script, 'echo fixture');
    await row.getByRole('button', { name: '历史' }).click();
    await section.getByRole('button', { name: '查看输出' }).waitFor();
    assert.equal(details, 0);
    await section.getByRole('button', { name: '查看输出' }).click();
    await section.getByText('fixture stdout', { exact: true }).waitFor();
    await section.getByText('stderr（已截断）', { exact: true }).waitFor();
    assert.equal(details, 1);
    await section.getByRole('button', { name: '查看输出' }).click();
    await detailRequest;
    assert.equal(await section.getByText('fixture stdout', { exact: true }).isVisible(), true);
    assert.equal(await section.getByRole('button', { name: '查看输出' }).isDisabled(), true);
    releaseDetail();
    await section.getByRole('alert').waitFor();
    assert.equal(await section.getByText('fixture stdout', { exact: true }).isVisible(), true);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    await row.getByRole('button', { name: '编辑' }).click();
    await section.getByRole('textbox', { name: '名称', exact: true }).fill('Edited fixture');
    await section.getByText('我确认以宿主权限执行此脚本及其通知设置', { exact: true }).click();
    await section.getByRole('button', { name: '保存', exact: true }).click();
    const edited = section.locator('li').filter({ hasText: 'Edited fixture' });
    await edited.waitFor();
    assert.equal('interpreter' in writes[1].postDataJSON().config.action, false);
    assert.equal(writes[1].postDataJSON().config.action.script, 'echo fixture');
    await edited.getByRole('button', { name: '删除' }).click();
    await section.getByText(/同时删除运行记录/).waitFor();
    await section.getByRole('button', { name: '确认删除' }).click();
    await edited.waitFor({ state: 'detached' });
    await page.close();
  }
  console.log('Mock transport Bot schedule Chromium regression passed');
} finally {
  await browser.close();
  await server.close();
}
