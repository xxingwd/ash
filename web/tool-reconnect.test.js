// Real production RPC and SQLite. Use only a disposable browser_fixture.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { rpcCall, waitForApp } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL;
const session = process.env.ASH_WEB_TEST_SESSION;
assert.ok(base && session, 'Provide isolated ASH_WEB_TEST_URL and ASH_WEB_TEST_SESSION');
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
page.setDefaultTimeout(30000);
const errors = [];
const sockets = [];
const oldRanges = new Set();
const reconnectReleases = [];
const held = { snapshot: [], detail: [] };
let holdInitialize = false;
let resumeInitialize;
let sentInput;
let toolId;
let holdSnapshot = true;
let holdDetail = true;
page.on('pageerror', (error) => errors.push(error.message));
await page.routeWebSocket('**/rpc', (client) => {
  const reconnect = sockets.length > 0;
  sockets.push(client);
  const server = client.connectToServer();
  client.onMessage((message) => {
    const { method, params } = JSON.parse(String(message));
    if (method === 'session/send') sentInput = params.input_item_id;
    if (reconnect && method === 'subscription/releaseRange') reconnectReleases.push(params.range_id);
    if (holdInitialize && method === 'initialize') resumeInitialize = () => server.send(message);
    else server.send(message);
  });
  server.onMessage((message) => {
    const { method, params } = JSON.parse(String(message));
    const snapshot = method === 'snapshot' ? params.snapshot : undefined;
    const detailPage = method === 'page' ? params.page : undefined;
    if (
      reconnect &&
      holdSnapshot &&
      snapshot?.scope.kind === 'session' &&
      snapshot.scope.session_id === session
    ) {
      held.snapshot.push(() => client.send(message));
    } else if (
      reconnect &&
      holdDetail &&
      detailPage?.kind === 'item_detail' &&
      detailPage.detail.id === toolId
    ) {
      held.detail.push(() => client.send(message));
    } else {
      if (!reconnect && detailPage) {
        const range = detailPage.range_id ?? detailPage.page?.range?.range_id;
        if (range) oldRanges.add(range);
      }
      client.send(message);
    }
  });
});

async function until(read, label) {
  const deadline = Date.now() + 15000;
  while (Date.now() < deadline) {
    const value = read();
    if (value) return value;
    await page.waitForTimeout(25);
  }
  throw new Error(`Timed out waiting for ${label}; page errors: ${errors.join('; ') || 'none'}`);
}
const paint = () =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));

try {
  await page.goto(`${base}/sessions/${encodeURIComponent(session)}`);
  await waitForApp(page);
  await page.locator('#message-input:visible').fill('process long');
  await page.locator('#send:visible').click();
  const inputId = await until(() => sentInput, 'fixture submission');
  const turn = page.locator('.conversation-entry', { has: page.locator(`[data-item="${inputId}"]`) });
  await turn.getByText('Long fixture finished: all reads complete.', { exact: false }).waitFor();
  await turn.getByRole('button', { name: '展开执行过程', exact: true }).click();
  const group = turn.locator('[data-process-group]').first();
  await group.getByRole('button', { name: '展开过程分组', exact: true }).click();
  const tool = group.locator('.tool-card').first();
  await tool.locator('.tool-name').click();
  toolId = await tool.evaluate((node) => node.closest('[data-item]').dataset.item);
  const target = group.locator(`[data-item="${toolId}"]`);
  const input = target.locator('.tool-input pre');
  const copy = target.getByRole('button', { name: '复制输入', exact: true });
  await input.waitFor();
  await copy.focus();
  await input.evaluate((node) => {
    const item = node.closest('[data-item]');
    const group = item.closest('[data-process-group]');
    const turn = group.closest('[data-turn]');
    const focus = item.querySelector('button[aria-label="复制输入"]');
    if (document.activeElement !== focus) throw new Error('The tool copy control was not focused');
    const textNode = node.firstChild;
    if (!textNode || textNode.length < 12) throw new Error('Fixture needs text to select');
    const selection = getSelection();
    selection.setBaseAndExtent(textNode, 2, textNode, 12);
    const saved = {
      node,
      item,
      group,
      turn,
      focus,
      textNode,
      text: selection.toString(),
      disconnected: false,
      focusLost: false,
    };
    focus.addEventListener('focusout', () => (saved.focusLost = true));
    saved.observer = new MutationObserver(() => {
      if (!node.isConnected || !item.isConnected || !group.isConnected) saved.disconnected = true;
    });
    saved.observer.observe(turn.closest('.conversation'), { childList: true, subtree: true });
    window.toolReconnectReading = saved;
  });
  const assertReading = async (stage) => {
    const reading = await page.evaluate(() => {
      const { node, item, group, turn, focus, textNode, text, disconnected, focusLost } =
        window.toolReconnectReading;
      const selection = getSelection();
      return {
        visible: node.isConnected && node.getClientRects().length > 0,
        sameHosts: item.contains(node) && group.contains(item) && turn.contains(group),
        focused: document.activeElement === focus,
        sameSelection:
          node.firstChild === textNode &&
          selection.anchorNode === textNode &&
          selection.focusNode === textNode &&
          selection.anchorOffset === 2 &&
          selection.focusOffset === 12 &&
          selection.toString() === text,
        disconnected,
        focusLost,
      };
    });
    assert.deepEqual(
      reading,
      {
        visible: true,
        sameHosts: true,
        focused: true,
        sameSelection: true,
        disconnected: false,
        focusLost: false,
      },
      stage,
    );
  };
  await assertReading('reader is focused and selected before reconnect');
  await sockets.at(-1).close({ code: 1012, reason: 'tool detail reconnect regression' });

  await until(() => held.snapshot.length, 'the new session snapshot');
  await paint();
  await assertReading('the original reader survives while the reconnect snapshot is held');
  holdSnapshot = false;
  for (const deliver of held.snapshot.splice(0)) deliver();

  await until(() => held.detail.length, 'the new baseline for the selected tool');
  await paint();
  await assertReading('the original reader survives while the tool detail baseline is held');
  holdDetail = false;
  for (const deliver of held.detail.splice(0)) deliver();

  await paint();
  await assertReading('installing the tool detail baseline preserves DOM, focus and selection');
  await page.evaluate(() => window.toolReconnectReading.observer.disconnect());
  assert.ok(oldRanges.size > 0, 'fixture observed pre-reconnect range IDs');
  assert.deepEqual(
    reconnectReleases.filter((id) => oldRanges.has(id)),
    [],
    'old observation leases are not released on reconnect',
  );
  assert.deepEqual(errors, []);
  console.log(
    'Completed tool reconnect preserved DOM, copy focus and selection across both delayed baselines',
  );

  await page.evaluate(() => getSelection().removeAllRanges());
  sentInput = undefined;
  await page.locator('#message-input:visible').fill('hold');
  await page.locator('#send:visible').click();
  const runningInput = await until(() => sentInput, 'running submission');
  const running = page.locator('.conversation-entry', { has: page.locator(`[data-item="${runningInput}"]`) });
  const prefix = running.getByText('Held prefix', { exact: false }).first();
  await prefix.waitFor();
  const oldNode = await prefix.elementHandle();
  const runningId = await running.getAttribute('data-turn');
  assert.ok(runningId);
  holdInitialize = true;
  await sockets.at(-1).close({ code: 1012, reason: 'exercise offline cancellation' });
  await rpcCall(base, 'session/cancel', { session_id: session, turn_id: runningId });
  await rpcCall(base, 'session/stop', { root_id: session });
  const snapshot = await rpcCall(base, 'session/read', { session_id: session });
  assert.equal(snapshot.turns.find(({ id }) => id === runningId)?.state.result.kind, 'cancelled');
  const initialize = await until(() => resumeInitialize, 'held initialize');
  assert.equal(
    await oldNode.evaluate((node) => node.isConnected),
    false,
    'the old temporary node is retired',
  );
  holdInitialize = false;
  initialize();
  await running.waitFor();
  await page.getByRole('button', { name: '停止执行' }).waitFor({ state: 'hidden' });
  assert.equal(await running.count(), 1, 'the new observation has one authoritative Turn');
  assert.equal(await oldNode.evaluate((node) => node.isConnected), false);
  assert.deepEqual(errors, []);
  console.log('Offline cancellation replaced the old temporary view with the new confirmed Turn');
} finally {
  await browser.close();
}
