import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeSession, mockRpc, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = { id: 'menu-project', directory: '/fixture/menu', name: '菜单回归', archived: false };
const watched = makeSession('watched', project.id, { title: '当前会话' });
let target = makeSession('background', project.id, {
  title: '后台会话',
  active_message_id: 'background-run',
});
let serial = 0,
  projectSubscription;
const sockets = await mockRpc(page, (call) => {
  switch (call.method) {
    case 'initialize':
      return { protocol_version: 10, instance_id: 'fixture-instance' };
    case 'model/list':
      return { current: '', choices: [] };
    case 'subscription/unsubscribe':
      return null;
    case 'subscription/subscribe': {
      const scope = call.params.scope;
      const subscription_id = String(++serial);
      if (scope.kind === 'project') projectSubscription = subscription_id;
      assert.ok(
        scope.kind !== 'session' || scope.session_id === watched.id,
        'Opening a background session menu must not watch that session',
      );
      return {
        subscription_id,
        snapshot: {
          scope,
          projects: scope.kind === 'projects' ? [project] : [],
          sessions: scope.kind === 'projects' ? [] : scope.kind === 'project' ? [watched, target] : [watched],
          messages: [],
          branches: [],
        },
      };
    }
    default:
      throw new Error(`Unexpected menu RPC: ${call.method}`);
  }
});
async function update(running) {
  assert.ok(projectSubscription, 'The project observation is installed');
  target = {
    ...target,
    revision: String(Number(target.revision) + 1),
    active_message_id: running ? `background-run-${target.revision}` : null,
  };
  for (const socket of sockets)
    socket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'event',
        params: { subscription_id: projectSubscription, event: { kind: 'session', view: target } },
      }),
    );
}
try {
  await page.goto(`${process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092'}/sessions/${watched.id}`);
  await waitForApp(page);
  await page.locator('#message-input').fill('保留当前会话草稿');
  await page.getByRole('link', { name: 'Agent 看板', exact: true }).click();
  await page.locator(`[data-board-project] .agent-card[data-session="${watched.id}"]`).click();
  await page.waitForURL(`**/board/sessions/${watched.id}`);

  for (const surface of ['board', 'sidebar']) {
    if (surface === 'sidebar') {
      await page.getByRole('link', { name: '会话', exact: true }).click();
      await page.waitForURL(`**/sessions/${watched.id}`);
    }
    const row = page.locator(
      surface === 'board'
        ? `[data-board-project] .agent-card[data-session="${target.id}"]`
        : `[data-sidebar-projects] .session-row[data-session="${target.id}"]`,
    );
    const input = page.locator(surface === 'board' ? '#message-input-preview' : '#message-input');
    const inputNode = await input.elementHandle();
    const rowNode = await row.elementHandle();
    const url = page.url();
    const subscriptions = sockets.calls.filter((call) => call.method === 'subscription/subscribe').length;
    await row.click({ button: 'right' });
    const menu = page.getByRole('menu', { name: '会话操作', exact: true });
    const copy = menu.getByRole('menuitem', { name: '复制会话', exact: true });
    const menuNode = await menu.elementHandle();
    const copyNode = await copy.elementHandle();
    assert.equal(await copy.isDisabled(), true, 'Running background sessions cannot be copied');
    await page.waitForFunction(() => document.activeElement?.getAttribute('role') === 'menu');
    await menu.getByRole('menuitem', { name: '重命名', exact: true }).focus();
    const focused = await page.evaluateHandle(() => document.activeElement);
    await menu.evaluate((node) => {
      window.menuRemovals = 0;
      window.menuObserver = new MutationObserver((records) => {
        for (const record of records)
          for (const removed of record.removedNodes)
            if (removed === node || removed.contains(node)) window.menuRemovals++;
      });
      window.menuObserver.observe(document.body, { childList: true, subtree: true });
    });
    for (const running of [false, true, false]) {
      await update(running);
      await page.waitForFunction(
        ({ running }) => {
          const copy = document.querySelector('[role="menu"] [data-menu-action="copy-session"]');
          return !!copy && (copy.getAttribute('aria-disabled') === 'true') === running;
        },
        { running },
      );
      assert.equal(await copy.isDisabled(), running);
      assert.ok(await menuNode.evaluate((node) => node.isConnected));
      assert.ok(await copyNode.evaluate((node) => node.isConnected));
      assert.ok(await rowNode.evaluate((node) => node.isConnected));
      assert.ok(await inputNode.evaluate((node) => node.isConnected));
      assert.ok(
        await focused.evaluate((node) => node === document.activeElement),
        `${surface} background updates preserve the focused menu item (running=${running})`,
      );
      assert.equal(
        await page.evaluate(() => window.menuRemovals),
        0,
        'Project pushes never remove the open menu',
      );
      assert.equal(page.url(), url, 'Background updates do not navigate the watched session');
      assert.equal(await input.inputValue(), '保留当前会话草稿');
    }
    await page.evaluate(() => window.menuObserver.disconnect());
    assert.equal(
      sockets.calls.filter((call) => call.method === 'subscription/subscribe').length,
      subscriptions,
      'Menu updates use the existing project observation without resubscribing',
    );
    await page.keyboard.press('Escape');
    await menu.waitFor({ state: 'hidden' });
    await update(true);
    console.log(
      `PASS ${surface} menu updates copy disabled on project running/idle pushes without closing or rebuilding`,
    );
  }
  assert.equal(
    sockets.calls.filter(
      (call) => call.method === 'subscription/subscribe' && call.params.scope.session_id === target.id,
    ).length,
    0,
    'The background menu target is never watched',
  );
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
}
