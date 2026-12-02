// Read-only regression against an already running isolated, seeded production fixture.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { join } from 'node:path';
import { selectField, waitForApp } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL;
const session = process.env.ASH_WEB_TEST_SESSION;
assert.ok(base && session, 'Provide isolated ASH_WEB_TEST_URL and ASH_WEB_TEST_SESSION');
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: [
    '--no-sandbox',
    ...(process.env.ASH_WEB_TEST_DIST
      ? ['--disable-features=LocalNetworkAccessChecks,LocalNetworkAccessCheck']
      : []),
  ],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
if (process.env.ASH_WEB_TEST_DIST) {
  const dist = process.env.ASH_WEB_TEST_DIST;
  await page.route('**/*', async (route) => {
    const url = new URL(route.request().url());
    if (url.origin !== base) return route.fallback();
    if (url.pathname.startsWith('/sessions/')) return route.fulfill({ path: join(dist, 'index.html') });
    if (url.pathname.startsWith('/assets/')) return route.fulfill({ path: join(dist, url.pathname) });
    return route.fallback();
  });
}
page.setDefaultTimeout(30000);
const sent = [],
  received = [],
  errors = [];
let delayNext = false,
  delayedId,
  heldPage,
  deliverHeld;
await page.routeWebSocket(/.*/, (client) => {
  const server = client.connectToServer();
  client.onMessage((message) => {
    const packet = JSON.parse(String(message));
    sent.push(packet);
    if (delayNext && packet.method === 'session/debugTurns') {
      delayNext = false;
      delayedId = packet.id;
    }
    server.send(message);
  });
  server.onMessage((message) => {
    const packet = JSON.parse(String(message));
    received.push(packet);
    if (delayedId !== undefined && packet.id === delayedId) {
      heldPage = packet;
      deliverHeld = () => {
        delayedId = undefined;
        client.send(message);
      };
    } else client.send(message);
  });
});
page.on('pageerror', (error) => errors.push(error.stack || error.message));
page.on('console', (message) => {
  if (message.type() === 'error') errors.push(message.text());
});
const calls = (method) => sent.filter((packet) => packet.method === method);
const pages = (kind) => {
  const method = {
    debug_turns: 'session/debugTurns',
    debug_items: 'session/debugItems',
    debug_item_detail: 'session/debugItemDetail',
  }[kind];
  const ids = new Set(calls(method).map((packet) => packet.id));
  return received.filter((packet) => ids.has(packet.id) && packet.result);
};
const waitFor = async (fn, label) => {
  const end = Date.now() + 30000;
  while (Date.now() < end) {
    const value = fn();
    if (value) return value;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error(`Timed out: ${label}`);
};
try {
  await page.goto(`${base}/sessions/${encodeURIComponent(session)}`);
  await waitForApp(page);
  const initial = await waitFor(() => {
    const request = calls('session/read').find((packet) => packet.params.session_id === session);
    return request && received.find((packet) => packet.id === request.id)?.result;
  }, 'session metadata');
  const branch = initial.selected_branch_id;
  const conversation = page.locator('.conversation:visible').first();
  await conversation.locator('[data-turn]').first().waitFor();
  const conversationTurn = await conversation.locator('[data-turn]').first().elementHandle();
  assert.ok(conversationTurn);
  await conversationTurn.evaluate((node) => {
    window.__debugConversation = { node, removed: false };
    const observer = new MutationObserver(() => {
      if (!node.isConnected) window.__debugConversation.removed = true;
    });
    observer.observe(document.querySelector('.conversation'), { childList: true, subtree: true });
    window.__debugConversation.observer = observer;
  });
  await page.getByRole('tab', { name: '调试', exact: true }).click();
  const panel = page.getByRole('region', { name: '会话调试', exact: true });
  const index = (await waitFor(() => pages('debug_turns')[0], 'all branch index')).result;
  assert.equal(index.branch_id, null);
  assert.equal(index.turns.length, 20);
  assert.equal(calls('session/debugItemDetail').length, 0, 'collapsed records do not request detail');
  const foreign = index.turns.find((entry) => entry.turn.branch_id !== branch && entry.item_count > 100);
  assert.ok(foreign, 'fixture has a detached long turn');
  const row = panel.locator(`[data-turn-id="${foreign.turn.id}"]`);
  await row.locator('.debug-message-heading').click();
  const renderedMetadata = JSON.parse(await row.locator('pre').first().innerText());
  assert.deepEqual(
    renderedMetadata.stats,
    foreign.stats,
    'debug statistics follow the requested range, not the selected-branch cache',
  );
  const itemPage = (await waitFor(() => pages('debug_items')[0], 'first item page')).result;
  assert.equal(itemPage.items.length, 50);
  assert.ok(Buffer.byteLength(JSON.stringify(itemPage)) < 8 * 1024 * 1024);
  await row.getByText('50 条已加载', { exact: false }).waitFor();
  assert.equal(calls('session/debugItemDetail').length, 0, 'expanding turn does not request item details');
  const item = row.locator('.debug-part').first();
  await item.locator('.debug-part-heading').click();
  const detail = (await waitFor(() => pages('debug_item_detail')[0], 'item detail')).result;
  assert.equal(detail.durability, 'confirmed');
  assert.ok(Buffer.byteLength(JSON.stringify(detail)) < 8 * 1024 * 1024);
  await item.getByRole('button', { name: '复制Item 详情' }).waitFor();
  const heading = await item.locator('.debug-part-heading').elementHandle();
  await heading.focus();
  await item
    .locator('pre')
    .first()
    .evaluate((node) => {
      const text = node.firstChild;
      const selection = getSelection();
      selection.setBaseAndExtent(text, 0, text, Math.min(5, text.length));
      window.__debugSelection = {
        node,
        anchor: selection.anchorNode,
        text: selection.toString(),
        focus: document.activeElement,
        removed: false,
      };
      const observer = new MutationObserver(() => {
        if (!node.isConnected) window.__debugSelection.removed = true;
      });
      observer.observe(document.querySelector('.debug-panel'), { childList: true, subtree: true });
      window.__debugSelection.observer = observer;
    });
  await row.getByRole('button', { name: '加载更早的过程' }).evaluate((button) => button.click());
  await waitFor(() => pages('debug_items').length >= 2, 'older item page');
  await row.getByText('100 条已加载', { exact: false }).waitFor();
  assert.deepEqual(
    await page.evaluate(() => {
      const saved = window.__debugSelection;
      return {
        connected: saved.node.isConnected,
        removed: saved.removed,
        anchor: getSelection().anchorNode === saved.anchor,
        text: getSelection().toString(),
        expected: saved.text,
        focus: document.activeElement === saved.focus,
      };
    }),
    {
      connected: true,
      removed: false,
      anchor: true,
      text: await page.evaluate(() => window.__debugSelection.text),
      expected: await page.evaluate(() => window.__debugSelection.text),
      focus: true,
    },
  );
  await page.evaluate(() => {
    window.__debugSelection.observer.disconnect();
    getSelection().removeAllRanges();
  });
  await page.screenshot({ path: '/tmp/ash-turn-debug-items.png' });
  assert.ok(index.before, 'fixture has an older debug index page');
  await panel.getByRole('button', { name: '加载更早的记录' }).click();
  const older = (
    await waitFor(
      () =>
        pages('debug_turns').find(
          (packet) =>
            packet.result.branch_id === null && packet.result.turns[0]?.turn.id !== index.turns[0].turn.id,
        ),
      'older debug index',
    )
  ).result;
  assert.ok(older.turns.length > 0 && older.turns.length <= 20);
  await page.waitForFunction(() => document.querySelectorAll('.debug-panel [data-turn-id]').length > 20);
  assert.equal(await row.count(), 1, 'older index paging keeps the existing row');
  const oldCount = calls('session/debugTurns').length;
  await selectField(page, '调试分支范围', 'branch');
  const branchPage = (
    await waitFor(() => pages('debug_turns').find((p) => p.result.branch_id === branch), 'branch index')
  ).result;
  assert.ok(
    branchPage.turns.every((entry) => entry.turn.id !== foreign.turn.id) ||
      branchPage.turns.find((entry) => entry.turn.id === foreign.turn.id)?.item_count < foreign.item_count,
    'current branch excludes detached suffix',
  );
  assert.ok(calls('session/debugTurns').length > oldCount);
  const branchEntry = branchPage.turns.find((entry) => entry.turn.id === foreign.turn.id);
  if (branchEntry) {
    assert.ok(branchEntry.item_count < foreign.item_count, 'partial fork limits the shared turn');
    const scopedRow = panel.locator(`[data-turn-id="${foreign.turn.id}"]`);
    const scopedMetadata = JSON.parse(await scopedRow.locator('pre').first().innerText());
    assert.deepEqual(
      scopedMetadata.stats,
      branchEntry.stats,
      'partial branch retains its own scoped statistics',
    );
    await scopedRow.getByText(`${branchEntry.item_count} 条已加载`, { exact: false }).waitFor();
    assert.equal(
      await scopedRow.locator('.debug-part').count(),
      branchEntry.item_count,
      'shared turn displays only selected-branch prefix',
    );
  }
  assert.equal(calls('branch/select').length, 0, 'debug filter does not select product branch');
  assert.ok(await conversation.count());
  // Hold the real all-branch page, switch back, then release the original unmodified response.
  delayNext = true;
  await selectField(page, '调试分支范围', 'all');
  await waitFor(() => heldPage, 'held real all-branches page');
  const branchResponses = pages('debug_turns').filter((packet) => packet.result.branch_id === branch).length;
  await selectField(page, '调试分支范围', 'branch');
  await panel.getByRole('button', { name: '调试分支范围' }).getByText('当前分支').waitFor();
  await waitFor(
    () =>
      pages('debug_turns').filter((packet) => packet.result.branch_id === branch).length > branchResponses,
    'reloaded selected-branch index',
  );
  await panel.locator('[data-turn-id]').first().waitFor();
  const branchRows = await panel
    .locator('[data-turn-id]')
    .evaluateAll((nodes) => nodes.map((node) => node.getAttribute('data-turn-id')));
  deliverHeld();
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  assert.deepEqual(
    await panel
      .locator('[data-turn-id]')
      .evaluateAll((nodes) => nodes.map((node) => node.getAttribute('data-turn-id'))),
    branchRows,
    'late all-branch response must not replace the current branch index',
  );
  assert.deepEqual(
    await page.evaluate(() => ({
      connected: window.__debugConversation.node.isConnected,
      removed: window.__debugConversation.removed,
    })),
    { connected: true, removed: false },
    'debug reads do not rebuild a transcript turn',
  );
  await page.evaluate(() => window.__debugConversation.observer.disconnect());
  assert.equal(await panel.getByRole('button', { name: '调试分支范围' }).innerText(), '当前分支');
  assert.equal(calls('branch/select').length, 0);
  assert.equal(calls('session/send').length, 0);
  assert.deepEqual(errors, []);
  await page.screenshot({ path: '/tmp/ash-turn-debug-branch.png' });
  console.log(
    JSON.stringify(
      {
        branch,
        foreign: foreign.turn.id,
        foreignCount: foreign.item_count,
        branchCount: branchEntry?.item_count ?? null,
        debugTurns: calls('session/debugTurns').length,
        debugItems: calls('session/debugItems').length,
        debugDetails: calls('session/debugItemDetail').length,
        screenshots: ['/tmp/ash-turn-debug-items.png', '/tmp/ash-turn-debug-branch.png'],
      },
      null,
      2,
    ),
  );
} finally {
  await browser.close();
}
