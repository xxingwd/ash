import assert from 'node:assert/strict';
import { chromium } from 'playwright';

const [origin] = process.argv.slice(2);
assert.ok(origin, 'Pass the isolated Axum fixture origin');

const browser = await chromium.launch({
  channel: 'chromium',
  args: [
    '--disable-background-networking',
    '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
    '--no-proxy-server',
  ],
});

const until = async (check, message) => {
  const end = Date.now() + 5000;
  while (!check() && Date.now() < end) await new Promise((resolve) => setTimeout(resolve, 25));
  assert.ok(check(), message);
};

const catalogEvents = (page) => {
  const events = [];
  page.on('websocket', (socket) => {
    if (new URL(socket.url()).pathname !== '/rpc') return;
    socket.on('framereceived', ({ payload }) => {
      const frame = JSON.parse(typeof payload === 'string' ? payload : payload.toString('utf8'));
      if (frame.method === 'watch.events') events.push(...(frame.params?.events ?? []));
    });
  });
  return events;
};

const watchErrors = (page, errors) => {
  const unavailableSettings = new Set([
    '/api/settings/models',
    '/api/settings/extensions',
    '/api/settings/skills',
  ]);
  page.on('pageerror', (error) => errors.push(error.message));
  page.on('response', (response) => {
    const status = response.status();
    if (status < 400) return;
    const path = new URL(response.url()).pathname;
    if (status === 503 && unavailableSettings.has(path)) return;
    if (status === 404 && path === '/favicon.ico') return;
    errors.push(`${status} ${path}`);
  });
  page.on('websocket', (socket) => {
    socket.on('socketerror', (error) => errors.push(`${new URL(socket.url()).pathname}: ${error}`));
  });
};

const waitForReady = async (page, errors) => {
  try {
    await page.getByText('还没有 Bot。点击 + 新建 Bot。', { exact: true }).waitFor();
  } catch (cause) {
    throw new Error(`${await page.locator('body').innerText()}\n${errors.join('\n')}`, { cause });
  }
};

try {
  const context = await browser.newContext({ serviceWorkers: 'block', reducedMotion: 'reduce' });
  context.setDefaultTimeout(5000);
  const first = await context.newPage();
  const second = await context.newPage();
  const errors = [];
  const secondEvents = catalogEvents(second);
  watchErrors(first, errors);
  watchErrors(second, errors);

  await Promise.all([first.goto(`${origin}/bots`), second.goto(`${origin}/bots`)]);
  await Promise.all([waitForReady(first, errors), waitForReady(second, errors)]);

  await first.getByRole('button', { name: '新建 Bot', exact: true }).click();
  const createDialog = first.getByRole('dialog', { name: '新建 Bot' });
  await createDialog.getByRole('textbox', { name: 'Bot 名称' }).fill('Cross-window Bot');
  await createDialog.getByRole('button', { name: '保存 Bot' }).click();
  await createDialog.waitFor({ state: 'hidden' });
  await first.waitForURL((url) => /^\/sessions\/[^/]+$/.test(url.pathname));
  const botId = new URL(first.url()).pathname.split('/').at(-1);
  assert.ok(botId);

  const secondRow = second.locator(`[data-bot="${botId}"]`);
  await secondRow.waitFor();
  await secondRow.getByText('Cross-window Bot', { exact: true }).waitFor();
  await until(
    () =>
      secondEvents.some(
        (event) =>
          event.type === 'bot_sessions.updated' && event.sessions.some((row) => row.session.id === botId),
      ),
    'the second Catalog watch receives the committed Bot session',
  );
  const botInvalidations = () => secondEvents.filter((event) => event.type === 'bots.updated').length;
  await until(() => botInvalidations() >= 1, 'the second Catalog watch receives Bot creation');

  const rowNode = await secondRow.elementHandle();
  await secondRow.click();
  const secondInfo = second.getByRole('region', { name: 'Bot 详情' });
  await secondInfo.waitFor();
  const secondSchedules = second.getByRole('region', { name: '定时任务' });
  await secondSchedules.getByText('暂无定时任务。', { exact: true }).waitFor();

  const firstInfo = first.getByRole('region', { name: 'Bot 详情' });
  await firstInfo.waitFor();
  await secondRow.focus();
  const invalidationsBeforeEdit = botInvalidations();
  await firstInfo.getByRole('button', { name: '编辑 Bot 配置' }).click();
  const editDialog = first.getByRole('dialog', { name: '编辑 Bot' });
  await editDialog.getByRole('textbox', { name: 'Bot 名称' }).fill('Cross-window Bot Renamed');
  await editDialog.getByRole('button', { name: '保存 Bot' }).click();
  await editDialog.waitFor({ state: 'hidden' });
  await secondRow.getByText('Cross-window Bot Renamed', { exact: true }).waitFor();
  await until(
    () => botInvalidations() > invalidationsBeforeEdit,
    'the second Catalog watch receives the configuration edit',
  );
  assert.ok(
    await rowNode.evaluate(
      (node) => node.isConnected && node === document.querySelector(`[data-bot="${node.dataset.bot}"]`),
    ),
    'the existing Bot row survives the remote configuration refresh',
  );
  assert.equal(
    await rowNode.evaluate((node) => node === document.activeElement),
    true,
    'the remote configuration refresh preserves Bot row focus',
  );

  const firstSchedules = first.getByRole('region', { name: '定时任务' });
  await firstSchedules.getByRole('button', { name: '添加任务' }).click();
  await firstSchedules.getByRole('textbox', { name: '名称' }).fill('Cross-window schedule');
  await firstSchedules.getByRole('spinbutton', { name: '间隔（秒）', exact: true }).fill('3600');
  await firstSchedules.getByRole('textbox', { name: '提示词' }).fill('scheduled prompt');
  await firstSchedules.getByRole('button', { name: '保存', exact: true }).click();
  await firstSchedules.locator('form').waitFor({ state: 'hidden' });
  await firstSchedules.getByText('Cross-window schedule', { exact: true }).waitFor();
  await secondSchedules.getByText('Cross-window schedule', { exact: true }).waitFor();
  await until(
    () => secondEvents.some((event) => event.type === 'schedules.updated' && event.bot_id === botId),
    'the second Catalog watch receives the schedule commit',
  );

  await first.locator('form.composer textarea').fill('cross-window run');
  await first.getByRole('button', { name: '发送消息', exact: true }).click();
  await secondRow.getByRole('img', { name: '运行中' }).waitFor();
  await secondInfo.getByText('运行中', { exact: true }).waitFor();
  await until(
    () =>
      secondEvents.some(
        (event) =>
          event.type === 'bot_sessions.updated' &&
          event.sessions.some((row) => row.session.id === botId && row.session.status === 'running'),
      ),
    'the second Catalog watch receives the real Bot running state',
  );
  assert.ok(await rowNode.evaluate((node) => node.isConnected));

  assert.deepEqual(errors, [], `Browser errors: ${errors.join('\n')}`);
  console.log(
    'Bot Catalog: create, configuration, schedule, and running state propagate to a second real WebSocket window',
  );
} finally {
  await browser.close();
}
