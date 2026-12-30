import assert from 'node:assert/strict';
import { launchBrowser } from './test-fixtures/browser.js';

const date = '2026-12-08T00:00:00Z';
const project = { id: 'project', directory: '/fixture', name: 'Fixture project', archived: false };
const session = {
  id: 'session',
  root_id: 'session',
  parent_id: null,
  project_id: project.id,
  selected_branch_id: 'branch',
  name: 'Fixture session',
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
async function observeSession(page) {
  await page.routeWebSocket('**/rpc', (socket) => {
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
              { id: session.model, name: 'Fixture model', provider: 'fixture', current: true, recent: false },
            ],
          });
        case 'session/read':
          return reply(session);
        case 'watch/open':
          if (call.params.kind === 'catalog')
            return reply({
              watch_id: 'catalog',
              seq: '0',
              bots: [],
              projects: [project],
              sessions: [session],
            });
          return reply({
            watch_id: 'session',
            seq: '0',
            live_items: [],
            state: {
              session,
              revision: '1',
              history_head: '1',
              tail_closed: true,
              execution_id: null,
              held_input_ids: [],
              retry: null,
              members: [],
              tasks: [],
              queue: { paused: false, total: 0, version: '0', next: null, entries: [] },
            },
          });
        case 'session/history':
          return reply({
            items: [
              {
                id: 'reply',
                position: '1',
                kind: 'message',
                source: { kind: 'assistant' },
                submission: null,
                content: [
                  {
                    kind: 'text',
                    text: 'Resize panels without replacing this conversation.',
                    truncated: false,
                  },
                ],
              },
            ],
            through: '1',
            more: false,
          });
        case 'watch/close':
          return reply(null);
        default:
          assert.fail(`Unexpected RPC ${call.method}`);
      }
    });
  });
}
for (const colorScheme of ['light', 'dark']) {
  const { browser, page, serve } = await launchBrowser('src/main.tsx');
  try {
    await serve();
    await page.emulateMedia({ colorScheme });
    await page.setViewportSize({ width: 2560, height: 960 });
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    await observeSession(page);
    await page.goto('https://flat.test/sessions/session');
    await page.waitForFunction((theme) => document.documentElement.dataset.theme === theme, colorScheme);
    const input = page.locator('#message-input');
    await input.fill('Keep this draft');
    assert.equal(await page.locator('.window-controls, .desktop-update').count(), 0);
    const left = page.getByRole('separator', { name: '调整项目侧栏宽度' });
    const right = page.getByRole('separator', { name: '调整工作区侧栏宽度' });
    const width = async (handle) => Number(await handle.getAttribute('aria-valuenow'));
    const maximum = async (handle) => Number(await handle.getAttribute('aria-valuemax'));
    assert.equal(await maximum(left), 896);
    assert.equal(await maximum(right), 1280);

    // A large pointer drag must stop at the percentage cap rather than the old pixel cap.
    const box = await left.boundingBox();
    await page.mouse.move(box.x + 4, box.y + 100);
    await page.mouse.down();
    await page.mouse.move(1800, box.y + 100, { steps: 8 });
    await page.mouse.up();
    assert.equal(await width(left), 896);
    for (let i = 0; i < 30; i++) await right.press('Shift+ArrowLeft');
    assert.equal(await width(right), 1280);
    assert.deepEqual(
      await page
        .locator('.workspace-grid')
        .evaluate((node) => getComputedStyle(node).gridTemplateColumns.split(' ').map(parseFloat)),
      [896, 384, 1280],
      'The rendered columns use viewport shares and retain conversation space',
    );
    assert.equal(await page.evaluate(() => localStorage.getItem('ash:width:left')), '896');
    assert.equal(await page.evaluate(() => localStorage.getItem('ash:width:right')), '1280');
    await page.reload();
    await page.getByText('Resize panels without replacing this conversation.').waitFor();
    assert.equal(await width(left), 896);
    assert.equal(await width(right), 1280);
    await input.fill('Keep this draft');
    const reloaded = await input.elementHandle();

    await page.setViewportSize({ width: 1440, height: 960 });
    await page.waitForFunction(
      () => document.querySelector('.resize-left').getAttribute('aria-valuemax') === '504',
    );
    assert.ok((await width(left)) <= 504);
    assert.ok((await width(right)) <= 720);
    assert.ok(1440 - (await width(left)) - (await width(right)) >= 360);
    await right.press('Home');
    await left.press('Home');
    assert.equal(await width(left), 240);
    assert.equal(await width(right), 360);
    assert.ok(await reloaded.evaluate((node) => node.isConnected));
    assert.equal(await input.inputValue(), 'Keep this draft');

    await page.locator('#show-settings').click();
    const settings = page.getByRole('dialog', { name: '全局设置' });
    const scale = settings.getByLabel('界面缩放百分比');
    await scale.fill('150');
    await scale.press('Enter');
    await page.waitForFunction(
      () => document.documentElement.style.getPropertyValue('--text-scale') === '150%',
    );
    await page.locator('#close-settings').click();
    await settings.waitFor({ state: 'hidden' });
    assert.ok(await reloaded.evaluate((node) => node.isConnected));
    assert.equal(await input.inputValue(), 'Keep this draft');
    assert.equal(await page.evaluate(() => localStorage.getItem('ash.text-scale')), '1.5');
    for (const viewport of [
      { width: 1051, height: 960 },
      { width: 1050, height: 960 },
      { width: 701, height: 812 },
      { width: 700, height: 812 },
      { width: 375, height: 812 },
      { width: 320, height: 568 },
      { width: 812, height: 375 },
    ]) {
      await page.setViewportSize(viewport);
      await left.waitFor({ state: viewport.width <= 700 ? 'hidden' : 'visible' });
      await right.waitFor({ state: viewport.width <= 1050 ? 'hidden' : 'visible' });
      assert.ok(
        await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth),
        `overflow at ${JSON.stringify(viewport)}`,
      );
      const box = await input.boundingBox();
      assert.ok(box.width > 0 && box.x >= 0 && box.x + box.width <= viewport.width + 1);
      assert.ok(await reloaded.evaluate((node) => node.isConnected));
      assert.equal(await input.inputValue(), 'Keep this draft');
    }
    assert.equal(await page.evaluate(() => localStorage.getItem('ash:width:left')), '240');
    assert.equal(await page.evaluate(() => localStorage.getItem('ash:width:right')), '360');
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    assert.ok(await reloaded.evaluate((node) => node.isConnected));
    assert.equal(await input.inputValue(), 'Keep this draft');
    assert.deepEqual(errors, []);
    console.log(
      `PASS panel widths: percentage caps, persistence, keyboard reset, responsive continuity (${colorScheme})`,
    );
  } finally {
    await browser.close();
  }
}

async function checkDesktop() {
  const { browser, page, serve } = await launchBrowser('src/main.tsx');
  try {
    await serve();
    await observeSession(page);
    await page.addInitScript(() => {
      window.isTauri = true;
      window.__TAURI_INTERNALS__ = {
        metadata: { currentWindow: { label: 'main' } },
        transformCallback: () => 1,
        invoke: async (command, args) => {
          if (command === 'desktop_ready') window.updates = args.updates;
          if (command === 'request_update')
            window.updates.onmessage({ phase: 'downloading', label: '下载 20%' });
          if (command === 'plugin:window|is_maximized') return false;
        },
      };
    });
    await page.goto('https://flat.test/sessions/session');
    await page.waitForFunction(() => window.updates);
    const controls = page.locator('.window-controls button');
    assert.equal(await controls.count(), 3);
    const update = page.locator('.desktop-update');
    assert.equal(await update.count(), 0);
    await page.evaluate(() => window.updates.onmessage({ phase: 'available' }));
    const settings = await page.locator('#show-settings').boundingBox();
    assert.ok((await update.boundingBox()).x >= settings.x + settings.width - 1);
    await update.click();
    assert.ok(await update.isDisabled());
    assert.equal(await update.textContent(), '下载 20%');
    await page.evaluate(() => window.updates.onmessage({ phase: 'ready' }));
    assert.equal(await update.textContent(), '重启更新');
    await page.evaluate(() => window.updates.onmessage({ phase: 'hidden' }));
    assert.equal(await update.count(), 0);
    await page.setViewportSize({ width: 360, height: 440 });
    await page.locator('#toggle-projects').click();
    await page.locator('.drawer-panel').waitFor();
    await controls.last().click({ trial: true });
    console.log('PASS desktop window controls and update states');
  } finally {
    await browser.close();
  }
}
await checkDesktop();

// Mobile emulation uses the production viewport metadata and coarse-pointer styles.
const { browser, page, serve } = await launchBrowser('src/main.tsx', {
  viewport: { width: 375, height: 812 },
  isMobile: true,
  hasTouch: true,
});
try {
  await serve();
  await observeSession(page);
  await page.goto('https://flat.test/sessions/session');
  const input = page.locator('#message-input');
  await input.fill('Mobile draft');
  const body = await page.locator('[data-item="reply"] .markdown p').elementHandle();
  assert.equal(await page.evaluate(() => innerWidth), 375);
  assert.equal(await page.evaluate(() => matchMedia('(pointer: coarse)').matches), true);
  assert.ok(await input.evaluate((node) => parseFloat(getComputedStyle(node).fontSize) >= 16));
  for (const control of [
    page.getByRole('button', { name: '发送消息' }),
    page.getByRole('button', { name: '添加文件' }),
    page.locator('#toggle-projects'),
  ]) {
    const box = await control.boundingBox();
    assert.ok(box.width >= 44 && box.height >= 44, `touch control: ${JSON.stringify(box)}`);
  }
  await page.locator('#toggle-projects').tap();
  const drawer = page.getByRole('dialog', { name: '项目与会话导航' });
  await drawer.getByRole('button', { name: '关闭项目侧栏' }).tap();
  await drawer.waitFor({ state: 'hidden' });
  assert.equal(await input.inputValue(), 'Mobile draft');
  assert.ok(await body.evaluate((node) => node.isConnected));
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  console.log('PASS simulated touch layout and target sizes');
} finally {
  await browser.close();
}
