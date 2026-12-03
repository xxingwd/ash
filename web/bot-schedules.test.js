import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdir } from 'node:fs/promises';
import { chromium } from 'playwright';
import { waitForApp } from './test-helpers.js';

// This test writes and runs a harmless script. Only run against browser_fixture's temporary data directory.
const base = process.env.ASH_WEB_TEST_URL;
const api = process.env.ASH_WEB_API_URL || base;
assert.ok(
  base && api && process.env.ASH_WEB_TEST_PROJECT?.startsWith('/tmp/ash-browser-'),
  'Set fixture URL and its isolated /tmp/ash-browser-* project',
);
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const errors = [];
async function json(request, path, options) {
  const response = await request.fetch(`${api}${path}`, options);
  assert.ok(
    response.ok(),
    `${options?.method ?? 'GET'} ${path}: ${response.status()} ${await response.text()}`,
  );
  return response.status() === 204 ? null : response.json();
}
async function waitForRun(request, path) {
  const until = Date.now() + 20000;
  while (Date.now() < until) {
    const page = await json(request, `${path}/runs`);
    if (page.runs.some((run) => run.status === 'succeeded')) return page;
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
  throw new Error('Fixture script did not finish successfully');
}
try {
  await mkdir('../tmp/ui-review', { recursive: true });
  for (const viewport of [
    { width: 1440, height: 960 },
    { width: 375, height: 812 },
  ]) {
    const context = await browser.newContext({
      viewport,
      colorScheme: viewport.width === 375 ? 'dark' : 'light',
    });
    const page = await context.newPage();
    page.on('pageerror', (error) => errors.push(error.message));
    const id = randomUUID();
    await json(page.request, '/api/bots', {
      method: 'POST',
      data: {
        id,
        config: { name: `Schedule ${viewport.width}`, model: null, allowed_projects: [], enabled: true },
      },
    });
    const writes = [];
    page.on('request', (request) => {
      if (request.url().includes('/schedules') && request.method() !== 'GET')
        writes.push({ method: request.method(), headers: request.headers(), body: request.postDataJSON() });
    });
    await page.goto(`${base}/bots`);
    await waitForApp(page);
    if (viewport.width <= 700) await page.locator('#toggle-projects').click();
    await page.locator(`[data-bot="${id}"]`).click();
    if (viewport.width <= 1050) await page.locator('#toggle-agents').click();
    await page.getByRole('tab', { name: '信息', exact: true }).click();
    const section = page.getByRole('region', { name: '定时任务', exact: true });
    await section.getByRole('button', { name: '添加任务' }).click();
    await section.getByRole('textbox', { name: '名称', exact: true }).fill('Browser script');
    await section.getByRole('spinbutton', { name: '间隔（秒）' }).fill('1');
    await section.getByRole('button', { name: '任务类型' }).click();
    await page.getByRole('option', { name: '脚本', exact: true }).click();
    await section
      .getByRole('textbox', { name: '脚本', exact: true })
      .fill("printf 'schedule fixture stdout'; printf 'schedule fixture stderr' >&2");
    await section.getByRole('button', { name: '保存', exact: true }).click();
    await section.getByRole('alert').filter({ hasText: '确认脚本风险' }).waitFor();
    assert.equal(writes.length, 0, 'Unconfirmed script never reaches REST');
    await section.getByText('我确认以宿主权限执行此脚本及其通知设置', { exact: true }).click();
    await section.getByRole('button', { name: '保存', exact: true }).click();
    const row = section.locator('li').filter({ hasText: 'Browser script' });
    await row.waitFor();
    assert.equal(writes[0].headers['x-ash-confirm-script'], 'true');
    assert.equal('interpreter' in writes[0].body.action, false);
    const path = `/api/bots/${id}/schedules/${(await json(page.request, `/api/bots/${id}/schedules`)).schedules[0].id}`;
    const runPage = await waitForRun(page.request, path);
    assert.equal('stdout' in runPage.runs[0], false, 'History list does not contain outputs');
    const rowNode = await row.elementHandle();
    await section.getByRole('button', { name: '刷新任务' }).click();
    await row.getByText(/最近：成功/).waitFor();
    assert.ok(await rowNode.evaluate((node) => node.isConnected), 'Refresh retains the schedule row');
    await row.getByRole('button', { name: '历史' }).click();
    await section.getByRole('button', { name: '查看输出' }).first().click();
    await section.getByText('schedule fixture stdout', { exact: true }).waitFor();
    await section.getByText('schedule fixture stderr', { exact: true }).waitFor();
    assert.ok(await section.getByText('通知：未请求通知（入队不代表 AI 已处理）').isVisible());
    await page.screenshot({ path: `../tmp/ui-review/schedules-${viewport.width}.png` });
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth > innerWidth),
      false,
      'No horizontal page overflow',
    );
    await row.getByRole('button', { name: '编辑' }).click();
    await section.getByRole('textbox', { name: '名称', exact: true }).fill('Edited browser script');
    await section.getByRole('button', { name: '保存', exact: true }).click();
    await section.getByRole('alert').filter({ hasText: '确认脚本风险' }).waitFor();
    await section.getByText('我确认以宿主权限执行此脚本及其通知设置', { exact: true }).click();
    await section.getByRole('button', { name: '保存', exact: true }).click();
    const edited = section.locator('li').filter({ hasText: 'Edited browser script' });
    await edited.waitFor();
    assert.equal(writes[1].headers['x-ash-confirm-script'], 'true');
    assert.equal(writes[1].body.expected_revision, 1);
    assert.equal('interpreter' in writes[1].body.config.action, false);
    assert.equal(
      writes[1].body.config.action.script,
      "printf 'schedule fixture stdout'; printf 'schedule fixture stderr' >&2",
    );
    await edited.getByRole('button', { name: '删除' }).click();
    await section.getByText(/同时删除运行记录/).waitFor();
    await section.getByRole('button', { name: '确认删除' }).click();
    await edited.waitFor({ state: 'detached' });
    assert.deepEqual((await json(page.request, `/api/bots/${id}/schedules`)).schedules, []);
    const deletedRuns = await page.request.get(`${api}${path}/runs`);
    assert.equal(deletedRuns.status(), 404);
    await context.close();
  }
  assert.deepEqual(errors, []);
  console.log('Real backend Bot schedule Chromium regression passed');
} finally {
  await browser.close();
}
