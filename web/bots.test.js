import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { randomUUID } from 'node:crypto';
import { rpcCall, setTheme, waitForApp, selectField, makeSession, mockRpc } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const api = process.env.ASH_WEB_API_URL || base;
const directory = process.env.ASH_WEB_TEST_PROJECT;
if (process.argv.includes('--mock')) {
  await mockRegression();
  process.exit(0);
}
assert.ok(directory?.startsWith('/tmp/'), 'Set ASH_WEB_TEST_PROJECT to an isolated browser fixture');

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
let botId = null;
let otherBotId = null;
let channelId = null;
let stalePage = null;

async function request(path, options) {
  const response = await page.request.fetch(`${api}${path}`, options);
  return response;
}
async function json(path, options) {
  const response = await request(path, options);
  assert.ok(response.ok(), `${options?.method ?? 'GET'} ${path} -> ${response.status()}`);
  return response.status() === 204 ? null : response.json();
}
async function stopBot(id) {
  await rpcCall(api, 'session/stop', { root_id: id }).catch(() => {});
}

try {
  const projects = await rpcCall(api, 'project/list');
  const project =
    projects.find((item) => item.directory === directory) ??
    (await rpcCall(api, 'project/create', { directory }));
  const before = await json('/api/bots');
  assert.equal(before.bots.length, 0, 'The Bots browser fixture must start without Bots');
  assert.equal(
    (await json('/api/channels')).length,
    0,
    'The Bots browser fixture must start without channels',
  );

  await page.goto(`${base}/bots`);
  await waitForApp(page);
  await page.getByRole('button', { name: '新建 Bot', exact: true }).click();
  const botDialog = page.locator('#bot-dialog');
  await botDialog.waitFor();
  const dialogLayout = await botDialog.evaluate((node) => {
    const style = getComputedStyle(node);
    return {
      width: node.getBoundingClientRect().width,
      padding: style.padding,
      overflow: style.overflow,
    };
  });
  assert.equal(dialogLayout.width, 760, 'The shared long-form dialog keeps its desktop width');
  assert.equal(dialogLayout.padding, '0px', 'Long forms own their header/body/footer spacing');
  assert.equal(dialogLayout.overflow, 'hidden', 'Only the form body scrolls');
  await page.getByRole('textbox', { name: 'Bot 名称', exact: true }).fill('Browser Bot');
  const creations = [];
  await page.route('**/api/bots', async (route) => {
    if (route.request().method() !== 'POST') return route.continue();
    creations.push(route.request().postDataJSON());
    const response = await route.fetch();
    assert.equal(response.status(), 200, 'Creation is committed before the first reply is lost');
    botId = creations[0].id;
    if (creations.length === 1) await route.abort('failed');
    else await route.fulfill({ response });
  });
  await page.getByRole('button', { name: '保存 Bot', exact: true }).click();
  const retryCreation = page.getByRole('button', { name: '重试创建 Bot', exact: true });
  await retryCreation.waitFor();
  assert.equal(await page.getByRole('textbox', { name: 'Bot 名称', exact: true }).isDisabled(), true);
  assert.equal(await botDialog.getByRole('button', { name: '取消', exact: true }).isDisabled(), true);
  await page.keyboard.press('Escape');
  assert.equal(await botDialog.isVisible(), true, 'Unconfirmed creation retains its exact request');
  await retryCreation.click();
  await botDialog.waitFor({ state: 'hidden' });
  assert.equal(creations.length, 2);
  assert.deepEqual(creations[1], creations[0], 'Creation retry keeps ID, project, and complete payload');
  await page.unroute('**/api/bots');
  await page.locator('[data-bot]').filter({ hasText: 'Browser Bot' }).waitFor();

  let bots = (await json('/api/bots')).bots;
  assert.equal(bots.length, 1);
  botId = bots[0].session.id;
  assert.equal(bots[0].session.title, 'Browser Bot');
  assert.equal(bots[0].enabled, true);
  assert.equal(bots[0].session.config.profile.name, 'bot');
  assert.ok(Array.isArray(bots[0].session.config.profile.tools));
  assert.equal(bots[0].session.config.profile.strict_tools, true, 'Unknown Profile markers round-trip');

  await page.getByRole('button', { name: '暂停 Bot', exact: true }).click();
  await page.getByRole('button', { name: '恢复 Bot', exact: true }).waitFor();
  bots = (await json('/api/bots')).bots;
  assert.equal(bots[0].enabled, false);
  await page.getByRole('button', { name: '恢复 Bot', exact: true }).click();
  await page.getByRole('button', { name: '暂停 Bot', exact: true }).waitFor();
  assert.equal((await json('/api/bots')).bots[0].enabled, true);

  await page.getByRole('button', { name: '编辑 Bot 配置', exact: true }).click();
  await botDialog.waitFor();
  const toolOptions = page.locator('[aria-label="工具白名单选项"]');
  const firstTool = toolOptions.getByRole('checkbox').first();
  await firstTool.waitFor();
  const optionsBox = await toolOptions.boundingBox();
  const firstToolBox = await firstTool.boundingBox();
  assert.ok(
    firstToolBox.x - optionsBox.x < 2,
    'Profile grid content starts in the first cell, not below the scroll overlay',
  );
  await page.getByRole('textbox', { name: 'Bot 名称', exact: true }).fill('Browser Bot Renamed');
  await page.getByRole('button', { name: '保存 Bot', exact: true }).click();
  await botDialog.waitFor({ state: 'hidden' });
  await page.locator('[data-bot]').filter({ hasText: 'Browser Bot Renamed' }).waitFor();
  assert.equal((await json('/api/bots')).bots[0].session.title, 'Browser Bot Renamed');

  // A pushed update must not lend its revision to an already-open configuration draft.
  await page.getByRole('button', { name: '编辑 Bot 配置', exact: true }).click();
  await botDialog.waitFor();
  const draftInput = await page.getByRole('textbox', { name: 'Bot 名称', exact: true }).elementHandle();
  await draftInput.focus();
  const row = await page.locator(`[data-bot="${botId}"]`).elementHandle();
  const snapshot = (await json('/api/bots')).bots[0];
  const remoteConfig = {
    name: 'Remote Bot Name',
    profile: { ...snapshot.session.config.profile, instructions: 'Remote instructions must survive' },
    model: snapshot.session.config.model,
    enabled: false,
  };
  await json(`/api/bots/${botId}`, {
    method: 'PUT',
    data: { expected_revision: snapshot.session.revision, config: remoteConfig },
  });
  await page.locator('[data-bot-name]').getByText('Remote Bot Name', { exact: true }).waitFor();
  assert.equal(
    await draftInput.evaluate((node) => node.isConnected && document.activeElement === node),
    true,
    'RPC updates retain draft input and focus',
  );
  assert.equal(
    await row.evaluate(
      (node) => node.isConnected && document.querySelector(`[data-bot="${node.dataset.bot}"]`) === node,
    ),
    true,
    'RPC updates retain the Bot row node',
  );
  assert.equal(
    await page.getByRole('textbox', { name: 'Bot 名称', exact: true }).inputValue(),
    'Browser Bot Renamed',
  );
  await page
    .getByRole('button', { name: '恢复 Bot', exact: true, includeHidden: true })
    .waitFor({ state: 'attached' });
  const conflictResponse = page.waitForResponse(
    (response) => response.url().endsWith(`/api/bots/${botId}`) && response.request().method() === 'PUT',
  );
  await page.getByRole('button', { name: '保存 Bot', exact: true }).click();
  const conflict = await conflictResponse;
  assert.equal(conflict.status(), 409);
  assert.equal(conflict.request().postDataJSON().expected_revision, snapshot.session.revision);
  assert.equal(
    (await json('/api/bots')).bots[0].session.config.profile.instructions,
    remoteConfig.profile.instructions,
  );
  await botDialog.getByRole('button', { name: '取消', exact: true }).click();
  await botDialog.waitFor({ state: 'hidden' });
  await page.getByRole('button', { name: '刷新 Bot 与频道', exact: true }).click();
  await page.getByRole('button', { name: '编辑 Bot 配置', exact: true }).click();
  await page.getByRole('textbox', { name: 'Bot 名称', exact: true }).fill('Browser Bot Renamed');
  await page.getByRole('button', { name: '保存 Bot', exact: true }).click();
  await botDialog.waitFor({ state: 'hidden' });
  await page.getByRole('button', { name: '恢复 Bot', exact: true }).click();
  await page.getByRole('button', { name: '暂停 Bot', exact: true }).waitFor();

  await page.getByRole('button', { name: /添加频道/ }).click();
  const channelDialog = page.locator('#channel-dialog');
  await channelDialog.waitFor();
  await page.getByRole('button', { name: '保存频道', exact: true }).click();
  await channelDialog.getByText('频道名称不能为空。', { exact: true }).waitFor();
  await channelDialog.getByRole('button', { name: '取消', exact: true }).click();
  await channelDialog.waitFor({ state: 'hidden' });

  // A second client can open a creation draft before this Bot receives its only binding.
  stalePage = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  stalePage.on('pageerror', (error) => errors.push(error.message));
  await stalePage.goto(`${base}/bots`);
  await waitForApp(stalePage);
  await stalePage.getByRole('button', { name: /添加频道/ }).click();
  const staleDialog = stalePage.locator('#channel-dialog');
  await staleDialog.waitFor();
  const staleName = stalePage.getByRole('textbox', { name: '频道名称', exact: true });
  await staleName.fill('Concurrent draft');
  await stalePage.getByRole('textbox', { name: '会话标识', exact: true }).fill('concurrent-room');
  await stalePage.getByRole('textbox', { name: '允许的发送者', exact: true }).fill('carol');

  await page.getByRole('button', { name: /添加频道/ }).click();
  await channelDialog.waitFor();
  assert.equal(await channelDialog.locator('button[aria-label="传输"]').innerText(), '本地');
  await page.getByRole('textbox', { name: '频道名称', exact: true }).fill('Local browser channel');
  await page.getByRole('textbox', { name: '会话标识', exact: true }).fill('room-browser');
  await page.getByRole('textbox', { name: '允许的发送者', exact: true }).fill('alice\nbob');
  await page.getByRole('button', { name: '保存频道', exact: true }).click();
  await channelDialog.waitFor({ state: 'hidden' });
  const channels = await json('/api/channels');
  assert.equal(channels.length, 1);
  channelId = channels[0].id;
  assert.deepEqual(channels[0].transport, { kind: 'local' });
  assert.equal(channels[0].conversation, 'room-browser');
  assert.deepEqual(channels[0].allowed_senders, ['alice', 'bob']);
  assert.equal(channels[0].bot_id, botId);
  assert.equal(await page.getByRole('button', { name: /添加频道/ }).count(), 0);

  const secondBinding = { ...channels[0], id: randomUUID(), name: 'Rejected second binding' };
  const secondResponse = await request(`/api/channels/${secondBinding.id}`, {
    method: 'PUT',
    data: secondBinding,
  });
  assert.equal(secondResponse.status(), 409, 'A Bot cannot receive a second channel binding');
  assert.deepEqual(await json('/api/channels'), channels, 'Conflict retains the existing binding');

  await page.getByRole('button', { name: '编辑频道 Local browser channel', exact: true }).click();
  await channelDialog.waitFor();
  await channelDialog
    .getByRole('checkbox', { name: '启用频道', exact: true })
    .locator('..')
    .locator('label')
    .click();
  assert.equal(
    await channelDialog.getByRole('checkbox', { name: '启用频道', exact: true }).isChecked(),
    false,
  );
  await page.getByRole('button', { name: '保存频道', exact: true }).click();
  await channelDialog.waitFor({ state: 'hidden' });
  const disabledChannels = await json('/api/channels');
  assert.equal(disabledChannels[0].enabled, false);
  assert.equal(await page.getByRole('button', { name: /添加频道/ }).count(), 0);
  const disabledConflict = await request(`/api/channels/${secondBinding.id}`, {
    method: 'PUT',
    data: secondBinding,
  });
  assert.equal(disabledConflict.status(), 409, 'A disabled channel still occupies the binding');
  assert.deepEqual(await json('/api/channels'), disabledChannels);

  const staleInput = await staleName.elementHandle();
  await staleName.focus();
  const staleResponse = stalePage.waitForResponse(
    (response) => response.url().includes('/api/channels/') && response.request().method() === 'PUT',
  );
  await stalePage.getByRole('button', { name: '保存频道', exact: true }).click();
  assert.equal((await staleResponse).status(), 409);
  await staleDialog.getByRole('alert').waitFor();
  assert.equal(await staleDialog.isVisible(), true, 'Conflict keeps the old creation form open');
  assert.equal(await staleName.inputValue(), 'Concurrent draft');
  assert.equal(
    await stalePage.getByRole('textbox', { name: '会话标识', exact: true }).inputValue(),
    'concurrent-room',
  );
  assert.equal(
    await stalePage.getByRole('textbox', { name: '允许的发送者', exact: true }).inputValue(),
    'carol',
  );
  assert.equal(await staleInput.evaluate((node) => node.isConnected), true);
  assert.deepEqual(await json('/api/channels'), disabledChannels);
  await stalePage.close();
  stalePage = null;

  await page.getByRole('button', { name: '编辑频道 Local browser channel', exact: true }).click();
  await channelDialog.waitFor();
  await channelDialog
    .getByRole('checkbox', { name: '启用频道', exact: true })
    .locator('..')
    .locator('label')
    .click();
  assert.equal(
    await channelDialog.getByRole('checkbox', { name: '启用频道', exact: true }).isChecked(),
    true,
  );
  await page.getByRole('button', { name: '保存频道', exact: true }).click();
  await channelDialog.waitFor({ state: 'hidden' });

  for (const theme of ['light', 'dark']) {
    await setTheme(page, theme);
    for (const viewport of [
      { width: 1440, height: 960 },
      { width: 375, height: 812 },
    ]) {
      await page.setViewportSize(viewport);
      const channelSection = page.locator('section[aria-label="频道"]');
      const heading = await channelSection.getByRole('heading', { name: '频道', exact: true }).boundingBox();
      const section = await channelSection.boundingBox();
      assert.ok(Math.abs(heading.x - section.x) < 1, 'Channel heading stays left-aligned without Add');
      await page.getByRole('button', { name: '编辑频道 Local browser channel', exact: true }).click();
      await channelDialog.waitFor();
      assert.equal(await channelDialog.locator('button[aria-label="Bot"]').isDisabled(), true);
      assert.equal(await channelDialog.locator('button[aria-label="传输"]').isDisabled(), true);
      assert.equal(
        await page.getByRole('textbox', { name: '会话标识', exact: true }).getAttribute('readonly'),
        '',
      );
      assert.equal(await page.getByRole('textbox', { name: '频道名称', exact: true }).isEditable(), true);
      const rect = await channelDialog.boundingBox();
      assert.ok(rect.x >= 0 && rect.x + rect.width <= viewport.width, 'Channel dialog fits its viewport');
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      await channelDialog.getByRole('button', { name: '取消', exact: true }).click();
      await channelDialog.waitFor({ state: 'hidden' });
    }
    await page.setViewportSize({ width: 1440, height: 960 });
  }
  await setTheme(page, 'system');

  // Keep delivery state and retry requests scoped to the selected Bot, including failures.
  otherBotId = randomUUID();
  await json('/api/bots', {
    method: 'POST',
    data: {
      id: otherBotId,
      project_id: project.id,
      config: { ...remoteConfig, name: 'Other Bot', enabled: true },
    },
  });
  await page.locator(`[data-bot="${otherBotId}"]`).waitFor();
  const unknownDelivery = {
    id: randomUUID(),
    channel_id: channelId,
    input_id: randomUUID(),
    external_id: 'unknown-a',
    conversation: 'room-browser',
    text: 'Only Bot A delivery',
    state: 'unknown',
    attempts: 1,
    receipt: null,
    error: 'Unknown A delivery result',
  };
  let releaseRetry;
  let retryStarted;
  let retrySettled;
  const retryFinished = new Promise((resolve) => {
    retrySettled = resolve;
  });
  const retryReady = new Promise((resolve) => {
    retryStarted = resolve;
  });
  await page.route('**/api/bots/*/deliveries*', (route) => {
    const url = new URL(route.request().url());
    const isA = url.pathname.includes(`/bots/${botId}/`);
    const older = { ...unknownDelivery, id: 'older-delivery', text: 'Older unresolved delivery' };
    const result =
      url.searchParams.get('state') === 'sent'
        ? { items: [], next: null }
        : url.searchParams.has('before')
          ? { items: [older], next: null }
          : { items: [unknownDelivery], next: '1' };
    return route.fulfill({
      status: isA ? 200 : 500,
      json: isA ? result : { error: 'Bot B deliveries unavailable' },
    });
  });
  await page.route(`**/api/deliveries/${unknownDelivery.id}/retry`, async (route) => {
    assert.deepEqual(route.request().postDataJSON(), { allow_unknown: true });
    retryStarted();
    await new Promise((resolve) => {
      releaseRetry = resolve;
    });
    await route.fulfill({ status: 500, json: { error: 'Obsolete A retry error' } }).catch(() => {});
    retrySettled();
  });
  await page.getByRole('button', { name: '刷新 Bot 与频道', exact: true }).click();
  await page.getByRole('button', { name: '刷新投递记录', exact: true }).click();
  await page.getByText('Only Bot A delivery', { exact: true }).waitFor();
  const deliveryNode = await page.locator(`[data-delivery="${unknownDelivery.id}"]`).elementHandle();
  await page.getByRole('button', { name: '加载更早投递', exact: true }).click();
  await page.getByText('Older unresolved delivery', { exact: true }).waitFor();
  assert.ok(
    await deliveryNode.evaluate((node) => node.isConnected),
    'Appending history preserves existing delivery nodes',
  );
  assert.equal(await page.getByRole('button', { name: '加载更早投递', exact: true }).count(), 0);
  await selectField(page, '投递状态', 'sent');
  await page.getByText('还没有投递记录。', { exact: true }).waitFor();
  assert.equal(await page.locator('[data-delivery]').count(), 0);
  await selectField(page, '投递状态', 'unknown');
  await page.getByText('Only Bot A delivery', { exact: true }).waitFor();

  await page.locator(`[data-bot="${otherBotId}"]`).click();
  await page.getByText('Bot B deliveries unavailable', { exact: true }).waitFor();
  assert.equal(
    await page.locator('[data-delivery]').count(),
    0,
    'Failed Bot B load never exposes Bot A deliveries',
  );
  assert.equal(await page.getByRole('button', { name: '重试投递', exact: true }).count(), 0);
  await page.getByRole('button', { name: /添加频道/ }).click();
  await channelDialog.waitFor();
  await channelDialog.locator('button[aria-label="Bot"]').click();
  await page.getByRole('option', { name: 'Other Bot', exact: true }).waitFor();
  assert.equal(await page.getByRole('option').count(), 1, 'Only unbound Bots can be selected');
  await page.keyboard.press('Escape');
  await channelDialog.getByRole('button', { name: '取消', exact: true }).click();
  await channelDialog.waitFor({ state: 'hidden' });
  await page.locator(`[data-bot="${botId}"]`).click();
  await page.getByText('Only Bot A delivery', { exact: true }).waitFor();
  await page.getByRole('button', { name: '重试投递', exact: true }).click();
  await page.getByRole('alertdialog').waitFor();
  // Programmatic target changes also occur through background updates; the modal cannot outlive its Bot.
  await page.locator(`[data-bot="${otherBotId}"]`).evaluate((node) => node.click());
  await page.getByRole('alertdialog').waitFor({ state: 'hidden' });
  await page.getByText('Bot B deliveries unavailable', { exact: true }).waitFor();
  await page.locator(`[data-bot="${botId}"]`).click();
  await page.getByText('Only Bot A delivery', { exact: true }).waitFor();
  await page.getByRole('button', { name: '重试投递', exact: true }).click();
  await page.getByRole('button', { name: '重试', exact: true }).click();
  await retryReady;
  await page.locator(`[data-bot="${otherBotId}"]`).evaluate((node) => node.click());
  await page.getByText('Bot B deliveries unavailable', { exact: true }).waitFor();
  releaseRetry();
  await retryFinished;
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  await page.unroute('**/api/bots/*/deliveries*');
  await page.unroute(`**/api/deliveries/${unknownDelivery.id}/retry`);
  assert.equal(await page.getByText('Obsolete A retry error', { exact: true }).count(), 0);
  await page.locator(`[data-bot="${botId}"]`).click();

  // A remote deletion closes its editor and cannot be undone by an older in-flight list read.
  await page.locator(`[data-bot="${otherBotId}"]`).click();
  await page.getByRole('button', { name: '编辑 Bot 配置', exact: true }).click();
  await botDialog.waitFor();
  const deletedRow = await page.locator(`[data-bot="${otherBotId}"]`).elementHandle();
  let releaseOldList;
  let listCaptured;
  const capturedList = new Promise((resolve) => {
    listCaptured = resolve;
  });
  await page.route('**/api/bots', async (route) => {
    const response = await route.fetch();
    await new Promise((resolve) => {
      releaseOldList = resolve;
      listCaptured();
    });
    await route.fulfill({ response });
  });
  await page
    .getByRole('button', { name: '刷新 Bot 与频道', exact: true, includeHidden: true })
    .evaluate((node) => node.click());
  await capturedList;
  const remoteDeletion = (await json('/api/bots')).bots.find((bot) => bot.session.id === otherBotId);
  await json(`/api/bots/${otherBotId}?expected_revision=${remoteDeletion.session.revision}`, {
    method: 'DELETE',
  });
  await botDialog.waitFor({ state: 'detached' });
  await page.locator(`[data-bot="${otherBotId}"]`).waitFor({ state: 'detached' });
  assert.equal(await deletedRow.evaluate((node) => node.isConnected), false);
  await page.getByText('选择左侧的 Bot 查看配置、频道与投递状态。', { exact: true }).waitFor();
  const oldListApplied = page.waitForResponse((response) => new URL(response.url()).pathname === '/api/bots');
  releaseOldList();
  await oldListApplied;
  await page.waitForFunction(() => !document.querySelector('button[aria-label="刷新 Bot 与频道"]').disabled);
  assert.equal(
    await page.locator(`[data-bot="${otherBotId}"]`).count(),
    0,
    'Old REST cannot resurrect a remotely deleted Bot',
  );
  await page.unroute('**/api/bots');
  otherBotId = null;
  await page.locator(`[data-bot="${botId}"]`).click();

  const receipt = await request(`/api/channels/${channelId}/input`, {
    method: 'POST',
    data: {
      external_id: 'browser-external-1',
      conversation: 'room-browser',
      sender: 'alice',
      input: { content: [{ Text: 'Browser channel request' }] },
    },
  });
  assert.equal(receipt.status(), 200);
  await page.getByRole('button', { name: /打开 Browser Bot Renamed 的会话/ }).click();
  const channelLead = page.locator('.user-step .input-channel').filter({ hasText: 'alice' });
  await channelLead.waitFor({ timeout: 15000 });
  assert.match(
    await channelLead.locator('..').innerText(),
    /Browser channel request/,
    'Channel input renders as an external user message with its sender',
  );
  assert.equal(await page.locator('.agent-message').count(), 0, 'Channel input is not an Agent message');
  await page.getByText('Browser Bot Renamed', { exact: true }).first().waitFor();
  await page.locator('.message-actions').waitFor();
  assert.equal(
    await page.getByRole('button', { name: '重新生成', exact: true }).count(),
    0,
    'Channel replies cannot use the human-input regeneration action',
  );

  assert.deepEqual(errors, [], `Browser errors: ${errors.join('\n')}`);
  console.log('bots browser smoke passed');
} finally {
  await stalePage?.close();
  if (botId) await stopBot(botId).catch(() => {});
  if (otherBotId) {
    const other = (await json('/api/bots').catch(() => ({ bots: [] }))).bots.find(
      (bot) => bot.session.id === otherBotId,
    );
    if (other)
      await request(`/api/bots/${otherBotId}?expected_revision=${other.session.revision}`, {
        method: 'DELETE',
      }).catch(() => {});
  }
  if (channelId) await request(`/api/channels/${channelId}`, { method: 'DELETE' }).catch(() => {});
  if (botId) {
    const current = (await json('/api/bots').catch(() => ({ bots: [] }))).bots.find(
      (bot) => bot.session.id === botId,
    );
    if (current)
      await request(`/api/bots/${botId}?expected_revision=${current.session.revision}`, {
        method: 'DELETE',
      }).catch(() => {});
  }
  await browser.close();
}

// Transport-only fixture: real Solid components consume current v12 observation snapshots/events.
async function mockRegression() {
  const fixtureBrowser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  const page = await fixtureBrowser.newPage({ viewport: { width: 1440, height: 960 } });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const projects = ['a', 'b'].map((id) => ({
    id,
    name: `Project ${id}`,
    directory: `/fixture/${id}`,
    archived: false,
  }));
  const profile = { name: 'bot', description: 'Fixture', instructions: 'Keep drafts', tools: null };
  const wire = (id, title = id) => ({
    session: {
      ...makeSession(id, 'a', { title, bot_enabled: true }),
      revision: 1,
      config: { profile, model: 'fixture/initial' },
    },
    enabled: true,
    model_override: 'fixture/initial',
  });
  const initial = [wire('bot-a'), wire('bot-b')];
  const configs = new Map(initial.map((bot) => [bot.session.id, bot]));
  let sessions = initial.map((bot) => ({
    ...bot.session,
    revision: '1',
    model: 'fixture/initial',
    profile: 'bot',
  }));
  const scopes = new Map();
  let serial = 0;
  let modelCalls = 0;
  let holdModels = false;
  let modelWaiter;
  const modelReplies = [];
  const catalog = (id) => ({
    current: id,
    choices: [{ id, name: id, provider: 'fixture', current: true, recent: true }],
  });
  const sockets = await mockRpc(page, (call) => {
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 12, instance_id: 'bot-lifecycle-fixture' };
      case 'terminal/list':
        return [];
      case 'model/list':
        modelCalls++;
        return holdModels
          ? new Promise((resolve) => {
              modelReplies.push(resolve);
              modelWaiter?.();
            })
          : catalog('fixture/initial');
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe': {
        const id = String(++serial);
        const scope = call.params.scope;
        scopes.set(id, scope);
        return {
          subscription_id: id,
          snapshot: {
            scope,
            projects: scope.kind === 'projects' ? projects : [],
            sessions:
              scope.kind === 'project'
                ? sessions.filter((session) => session.project_id === scope.project_id)
                : [],
            messages: [],
            branches: [],
          },
        };
      }
      default:
        throw new Error(`Unexpected Bot fixture RPC: ${call.method}`);
    }
  });
  const emit = (event) => {
    for (const socket of sockets)
      for (const [id, scope] of scopes)
        if (scope.kind === 'project' && scope.project_id === 'a')
          socket.send(
            JSON.stringify({ jsonrpc: '2.0', method: 'event', params: { subscription_id: id, event } }),
          );
  };
  const push = (session) => {
    sessions = [...sessions.filter((item) => item.id !== session.id), session];
    emit({ kind: 'session', view: session });
  };
  const remove = (id) => {
    sessions = sessions.filter((session) => session.id !== id);
    emit({ kind: 'session_deleted', session_id: id });
  };
  let listCalls = 0;
  let releaseList;
  let listStarted;
  const listReady = new Promise((resolve) => {
    listStarted = resolve;
  });
  let holdList = false;
  let releaseResource;
  let resourceStarted;
  const resourceReady = new Promise((resolve) => {
    resourceStarted = resolve;
  });
  let holdResource = false;
  const narrowReads = [];
  let localCreation;
  await page.route('**/api/**', async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === '/api/bots' && route.request().method() === 'POST') {
      const data = route.request().postDataJSON();
      localCreation = wire(data.id, data.config.name);
      localCreation.session.project_id = data.project_id;
      configs.set(data.id, localCreation);
      return route.fulfill({ json: localCreation });
    }
    if (route.request().method() === 'DELETE') {
      configs.delete(url.pathname.split('/').at(-1));
      return route.fulfill({ status: 204 });
    }
    assert.equal(
      route.request().method(),
      'GET',
      'Only the explicit response-first local creation/deletion can write',
    );
    if (url.pathname === '/api/bots') {
      listCalls++;
      if (holdList)
        await new Promise((resolve) => {
          releaseList = resolve;
          listStarted();
        });
      return route.fulfill({ json: { bots: initial, profiles: [profile] } });
    }
    if (url.pathname === '/api/channels') return route.fulfill({ json: [] });
    if (url.pathname === '/api/bots/resources') {
      const projectId = url.searchParams.get('project_id');
      if (holdResource && projectId === 'a')
        await new Promise((resolve) => {
          releaseResource = resolve;
          resourceStarted();
        });
      return route
        .fulfill({ json: { tools: [`tool-${projectId}`], skills: [], mcp_servers: [] } })
        .catch(() => {});
    }
    if (url.pathname.includes('/deliveries')) return route.fulfill({ json: { items: [], next: null } });
    const id = url.pathname.split('/').at(-1);
    if (configs.has(id)) {
      narrowReads.push(id);
      return route.fulfill({ json: configs.get(id) });
    }
    throw new Error(`Unexpected Bot fixture HTTP: ${url.pathname}`);
  });
  const settle = () =>
    page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
  try {
    await page.goto(`${base}/bots`);
    await waitForApp(page);
    await page.locator('[data-bot="bot-a"]').waitFor();
    await page.locator('[data-bot="bot-a"]').click();
    await page.getByRole('button', { name: '编辑 Bot 配置', exact: true }).click();
    const dialog = page.locator('#bot-dialog');
    const input = dialog.getByRole('textbox', { name: 'Bot 名称', exact: true });
    await input.fill('Unsaved local draft');
    const row = await page.locator('[data-bot="bot-a"]').elementHandle();
    const draft = await input.elementHandle();
    await input.focus();
    await row.evaluate((node) => {
      window.botRowRemoved = false;
      window.botObserver = new MutationObserver((records) => {
        if (
          records.some((record) =>
            [...record.removedNodes].some((removed) => removed === node || removed.contains(node)),
          )
        )
          window.botRowRemoved = true;
      });
      window.botObserver.observe(document.body, { childList: true, subtree: true });
    });
    push({ ...sessions.find((session) => session.id === 'bot-a'), title: 'Remote rename', revision: '2' });
    await page
      .locator('[data-bot="bot-a"] [data-bot-name]')
      .getByText('Remote rename', { exact: true })
      .waitFor({ state: 'attached' });
    remove('bot-b');
    await page.locator('[data-bot="bot-b"]').waitFor({ state: 'detached' });
    assert.equal(await draft.evaluate((node) => node.isConnected && node === document.activeElement), true);
    assert.equal(await input.inputValue(), 'Unsaved local draft');
    assert.equal(
      await row.evaluate((node) => node.isConnected && node === document.querySelector('[data-bot="bot-a"]')),
      true,
    );
    assert.equal(
      await page.evaluate(() => window.botRowRemoved),
      false,
      'Rename/noncurrent deletion never removes the retained row',
    );
    holdList = true;
    await page
      .getByRole('button', { name: '刷新 Bot 与频道', exact: true, includeHidden: true })
      .evaluate((node) => node.click());
    await listReady;
    remove('bot-a');
    await dialog.waitFor({ state: 'detached' });
    await page.locator('[data-bot]').waitFor({ state: 'detached' });
    await page.getByText('选择左侧的 Bot 查看配置、频道与投递状态。', { exact: true }).waitFor();
    assert.equal(
      await page.locator('#main-content').evaluate((node) => document.activeElement === node),
      true,
      'Deleting an open editor returns focus to the remaining workspace',
    );
    const staleResponse = page.waitForResponse(
      (response) => new URL(response.url()).pathname === '/api/bots',
    );
    releaseList();
    await staleResponse;
    await page.getByRole('button', { name: '刷新 Bot 与频道', exact: true }).waitFor();
    await settle();
    assert.equal(
      await page.locator('[data-bot]').count(),
      0,
      'A slow old REST snapshot cannot revive deleted Bots',
    );
    const created = wire('bot-c');
    configs.set('bot-c', created);
    push({ ...created.session, revision: '1', model: 'fixture/initial', profile: 'bot' });
    await page.locator('[data-bot="bot-c"]').waitFor();
    assert.deepEqual(narrowReads, ['bot-c'], 'Remote creation loads only its paired editable config');
    assert.equal(listCalls, 2, 'Live creation/deletion never triggers full REST refetch');
    await page.locator('[data-bot="bot-c"]').click();
    await page.getByRole('button', { name: '编辑 Bot 配置', exact: true }).click();
    await dialog.waitFor();
    sessions = [];
    for (const socket of sockets)
      for (const [id, scope] of scopes)
        if (scope.kind === 'project' && scope.project_id === 'a')
          socket.send(
            JSON.stringify({
              jsonrpc: '2.0',
              method: 'snapshot',
              params: {
                subscription_id: id,
                snapshot: { scope, projects: [], sessions, messages: [], branches: [] },
              },
            }),
          );
    await dialog.waitFor({ state: 'detached' });
    await page.locator('[data-bot="bot-c"]').waitFor({ state: 'detached' });

    holdResource = true;
    await page.getByRole('button', { name: '新建 Bot', exact: true }).click();
    await dialog.waitFor();
    await resourceReady;
    await selectField(page, '项目', 'b');
    // Resource selections are inherited until explicitly opened; expose their available names.
    await dialog
      .getByRole('region', { name: '工具白名单', exact: true })
      .getByRole('checkbox', { name: '继承默认', exact: true })
      .locator('..')
      .locator('label')
      .click();
    await dialog.getByRole('checkbox', { name: 'tool-b', exact: true }).waitFor();
    releaseResource();
    await settle();
    assert.equal(
      await dialog.getByRole('checkbox', { name: 'tool-a', exact: true }).count(),
      0,
      'Old project resources cannot cover the current project',
    );
    holdModels = true;
    const beforeModels = modelCalls;
    const modelSelect = dialog.locator('button[aria-label="模型"]');
    const firstModelReady = new Promise((resolve) => {
      modelWaiter = resolve;
    });
    await modelSelect.click();
    await firstModelReady;
    await page.getByRole('option', { name: 'fixture/initial · fixture', exact: true }).waitFor();
    await page.keyboard.press('Escape');
    const secondModelReady = new Promise((resolve) => {
      modelWaiter = resolve;
    });
    await modelSelect.click();
    await secondModelReady;
    assert.equal(
      modelCalls,
      beforeModels + 2,
      'Each actual model selector opening refreshes the shared catalog',
    );
    modelReplies[1](catalog('fixture/new'));
    await page.getByRole('option', { name: 'fixture/new · fixture', exact: true }).waitFor();
    modelReplies[0](catalog('fixture/obsolete'));
    await settle();
    assert.equal(
      await page.getByRole('option', { name: 'fixture/obsolete · fixture', exact: true }).count(),
      0,
      'Old model response cannot replace the newest shared catalog',
    );
    await page.keyboard.press('Escape');
    await dialog.getByRole('button', { name: '取消', exact: true }).click();
    holdModels = false;
    holdResource = false;
    await page.getByRole('button', { name: '新建 Bot', exact: true }).click();
    await dialog.getByRole('textbox', { name: 'Bot 名称', exact: true }).fill('Response first');
    await dialog.getByRole('button', { name: '保存 Bot', exact: true }).click();
    await dialog.waitFor({ state: 'detached' });
    assert.equal(
      await page.locator('[data-bot]').count(),
      0,
      'REST creation does not create a second membership store',
    );
    push({ ...localCreation.session, revision: '1', model: 'fixture/initial', profile: 'bot' });
    const createdRow = page.locator(`[data-bot="${localCreation.session.id}"]`);
    await createdRow.waitFor();
    assert.equal(
      await createdRow.getAttribute('aria-current'),
      'true',
      'A response-first creation preserves intended selection until RPC arrives',
    );
    await page.getByRole('heading', { name: 'Response first', exact: true }).waitFor();
    await page.getByRole('button', { name: '删除 Bot', exact: true }).click();
    await page.getByRole('alertdialog').getByRole('button', { name: '删除', exact: true }).click();
    await page.getByRole('alertdialog').waitFor({ state: 'detached' });
    await page.getByRole('status').getByText('Bot「Response first」已删除。', { exact: true }).waitFor();
    assert.equal(
      narrowReads.includes(localCreation.session.id),
      false,
      'Response-first deletion never rediscovers stale RPC membership with a doomed config GET',
    );
    remove(localCreation.session.id);
    await createdRow.waitFor({ state: 'detached' });
    assert.equal(await page.getByRole('alert').count(), 0);
    sessions = [];
    holdList = false;
    await page.reload();
    await waitForApp(page);
    await page.getByRole('button', { name: '新建 Bot', exact: true }).waitFor();
    assert.equal(
      await page.locator('[data-bot]').count(),
      0,
      'First empty RPC snapshot cannot be overridden by an old REST-only Bot',
    );
    assert.deepEqual(errors, []);
    console.log('bots v12 mocked lifecycle regression passed');
  } finally {
    releaseList?.();
    releaseResource?.();
    for (const resolve of modelReplies) resolve(catalog('fixture/cleanup'));
    await fixtureBrowser.close();
  }
}
