import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { makeSession, mockRpc, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = { id: 'commands-project', directory: '/fixture/commands', name: 'Commands', archived: false };
const sessions = Array.from({ length: 40 }, (_, index) =>
  makeSession(`command-session-${index}`, project.id, {
    title: `面板测试会话 ${index}`,
    updated_at: `2026-10-20T00:00:${String(59 - index).padStart(2, '0')}.000000000Z`,
  }),
);
let serial = 0;
let projectSubscription;
let sessionSubscriptions = 0;
const sockets = await mockRpc(page, (call) => {
  if (call.method === 'initialize') return { protocol_version: 15, instance_id: 'fixture-instance' };
  if (call.method === 'model/defaults') return { model: 'fixture/coding', child_model: null };
  if (call.method === 'model/list')
    return {
      current: 'fixture/coding',
      choices: [{ id: 'fixture/coding', name: 'Fixture', provider: 'fixture', current: true, recent: true }],
    };
  if (call.method === 'subscription/unsubscribe') return null;
  if (call.method === 'subscription/subscribe') {
    const scope = call.params.scope;
    const id = String(++serial);
    if (scope.kind === 'project') projectSubscription = id;
    if (scope.kind === 'session') sessionSubscriptions++;
    return {
      subscription_id: id,
      snapshot: {
        scope,
        projects: scope.kind === 'projects' ? [project] : [],
        sessions:
          scope.kind === 'projects'
            ? []
            : scope.kind === 'session'
              ? sessions.filter((session) => session.id === scope.session_id)
              : sessions,
        messages: [],
        branches: [],
      },
    };
  }
  throw new Error(`Unexpected command RPC: ${call.method}`);
});
await page.addInitScript((project) => {
  localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: 'command-session-0' }));
}, project);
const search = page.getByRole('combobox', { name: '搜索命令或会话' });
const palette = page.locator('#command-palette');
const highlighted = page.locator('.command-option[data-highlighted]');
const frames = () =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const open = async () => {
  await page.keyboard.press('Control+k');
  await palette.waitFor();
  assert.equal(await search.evaluate((node) => node === document.activeElement), true);
};
const emit = (session) => {
  session.revision = String(BigInt(session.revision) + 1n);
  for (const socket of sockets)
    socket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'event',
        params: { subscription_id: projectSubscription, event: { kind: 'session', view: session } },
      }),
    );
};
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5178');
  await waitForApp(page);
  const selectedRow = page.locator(
    '.recent-sessions .session-row[data-session="command-session-0"][aria-current="true"]',
  );
  await selectedRow.waitFor();
  const subscriptions = sessionSubscriptions;
  await page.locator('#show-commands').click();
  await search.fill('面板测试会话');
  assert.equal(await page.getByRole('listbox', { name: '命令', exact: true }).count(), 1);
  assert.equal(await palette.getByRole('listbox').count(), 1, 'Results remain inside the existing dialog');
  assert.equal(await page.getByRole('dialog').count(), 1, 'No second popup or dialog is mounted');
  await search.press('ArrowDown');
  const id = await highlighted.getAttribute('id');
  assert.equal(await search.getAttribute('aria-activedescendant'), id);
  const node = await highlighted.elementHandle();
  await node.evaluate((node) => {
    window.commandRemovals = 0;
    window.commandObserver = new MutationObserver((records) => {
      for (const record of records)
        for (const removed of record.removedNodes)
          if (!node.isConnected && (removed === node || removed.contains(node))) window.commandRemovals++;
    });
    window.commandObserver.observe(document.body, { childList: true, subtree: true });
  });
  const target = sessions[1];
  target.title += ' 已更新';
  target.updated_at = '2026-10-28T00:00:00.000000000Z';
  emit(target);
  await page.waitForFunction(
    (title) => document.querySelector('.command-option[data-highlighted] span')?.textContent === title,
    target.title,
  );
  assert.equal(
    await node.evaluate((node) => node.isConnected && node.hasAttribute('data-highlighted')),
    true,
  );
  assert.equal(await page.evaluate(() => window.commandRemovals), 0);
  assert.equal(await search.inputValue(), '面板测试会话');
  assert.equal(await search.evaluate((node) => node === document.activeElement), true);
  await search.evaluate((node) => {
    node.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', isComposing: true, bubbles: true }));
    node.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', isComposing: true, bubbles: true }));
    node.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', keyCode: 229, bubbles: true }));
  });
  await frames();
  assert.equal(await palette.isVisible(), true, 'IME confirmation does not execute or close');
  assert.equal(await highlighted.getAttribute('id'), id, 'IME arrows do not change the highlighted command');
  assert.equal(sessionSubscriptions, subscriptions);
  target.archived = true;
  emit(target);
  await page.waitForFunction((id) => !document.getElementById(id), id);
  assert.equal(await highlighted.count(), 1, 'A removed command falls back to a valid option');
  assert.notEqual(await search.getAttribute('aria-activedescendant'), id);
  await search.fill('不存在的命令 abcxyz');
  await page.getByRole('status').filter({ hasText: '没有匹配的命令或会话' }).waitFor();
  assert.equal(await search.getAttribute('aria-expanded'), 'true');
  assert.equal(await search.getAttribute('aria-activedescendant'), null);
  await search.press('Enter');
  assert.equal(await palette.isVisible(), true, 'Empty results cannot execute');
  await search.press('Escape');
  await palette.waitFor({ state: 'hidden' });
  await page.waitForFunction(() => document.getElementById('show-commands') === document.activeElement);
  await page.evaluate(() => window.commandObserver.disconnect());

  // Disabled commands cannot execute by pointer or keyboard, and a newly enabled item is usable.
  sessions[0].queued = 1;
  emit(sessions[0]);
  await open();
  await search.fill('压缩会话历史');
  const compact = page.locator('#command-option-compact');
  assert.equal(await compact.getAttribute('aria-disabled'), 'true');
  assert.equal(await highlighted.count(), 0);
  await compact.dispatchEvent('click');
  await search.press('Enter');
  assert.equal(await palette.isVisible(), true);
  sessions[0].queued = 0;
  emit(sessions[0]);
  await page.waitForFunction(
    () => document.getElementById('command-option-compact')?.getAttribute('aria-disabled') === 'false',
  );
  assert.equal(await highlighted.getAttribute('id'), 'command-option-compact');
  await search.fill('全局设置');
  await search.press('Enter');
  await palette.waitFor({ state: 'hidden' });
  await page.locator('#settings-dialog').waitFor();
  assert.equal(
    await page.locator('#settings-dialog').evaluate((node) => node.contains(document.activeElement)),
    true,
    'Executing opens and focuses the destination overlay',
  );
  const dialogTop = (await page.locator('#settings-dialog').boundingBox()).y;
  await page.locator('#close-settings').click();
  await selectedRow.click({ button: 'right' });
  await page.getByRole('menuitem', { name: '重命名', exact: true }).click();
  const rename = page.locator('#rename-session-dialog');
  await rename.waitFor();
  assert.ok(Math.abs((await rename.boundingBox()).y - dialogTop) < 1, 'Rename shares the dialog top anchor');
  await page.keyboard.press('Escape');
  await rename.waitFor({ state: 'hidden' });

  for (const { width, height } of [
    { width: 1440, height: 960 },
    { width: 375, height: 812 },
    { width: 320, height: 568 },
    { width: 812, height: 375 },
  ]) {
    await page.setViewportSize({ width, height });
    for (const theme of ['light', 'dark']) {
      await page.evaluate((theme) => {
        document.documentElement.dataset.theme = theme;
      }, theme);
      await open();
      await search.fill('面板测试会话');
      await search.press('End');
      await frames();
      assert.equal(
        await highlighted.evaluate((node) => {
          const host = node.closest('.command-results').getBoundingClientRect();
          const box = node.getBoundingClientRect();
          return box.top >= host.top - 1 && box.bottom <= host.bottom + 1;
        }),
        true,
        'Keyboard navigation reveals the active option',
      );
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      assert.equal(
        await page.locator('#command-results').evaluate((node) => getComputedStyle(node).scrollbarWidth),
        'none',
      );
      if (width <= 600)
        assert.equal(await search.evaluate((node) => getComputedStyle(node).fontSize), '16px');
      const full = await palette.boundingBox();
      const inputTop = (await search.boundingBox()).y;
      for (const query of ['面板测试会话 39', '不存在的命令 abcxyz', '面板测试会话']) {
        await search.fill(query);
        await frames();
        const box = await palette.boundingBox();
        assert.ok(Math.abs(box.y - full.y) < 1, 'Filtering keeps the palette top fixed');
        assert.ok(Math.abs((await search.boundingBox()).y - inputTop) < 1, 'The search input never jumps');
        assert.ok(box.y >= 0 && box.y + box.height <= height, 'Palette fits the available viewport');
        if (query === '不存在的命令 abcxyz')
          assert.ok(box.height < full.height, 'Empty results can shrink without moving the top');
      }
      const footer = await palette.locator('.command-footer').boundingBox();
      assert.ok(footer.y + footer.height <= height, 'Command hints remain visible on short screens');
      await search.press('Escape');
      await palette.waitFor({ state: 'hidden' });
      await page.keyboard.press('Control+,');
      const settings = page.locator('#settings-dialog');
      await settings.waitFor();
      const settingsBox = await settings.boundingBox();
      if (width <= 700) assert.equal(settingsBox.y, 0, 'Phone settings fill the viewport from the top');
      else assert.ok(Math.abs(settingsBox.y - full.y) < 1, 'Larger settings share the dialog top anchor');
      assert.ok(settingsBox.y + settingsBox.height <= height, 'Settings fit the available viewport');
      await page.locator('#close-settings').click();
      await settings.waitFor({ state: 'hidden' });
      await open();
      await search.fill('打开项目');
      await search.press('Enter');
      const projectDialog = page.locator('#project-dialog');
      await projectDialog.waitFor();
      const projectBox = await projectDialog.boundingBox();
      assert.ok(Math.abs(projectBox.y - full.y) < 1, 'Project form shares the dialog top anchor');
      assert.ok(projectBox.y + projectBox.height <= height, 'Project form fits below the shared top anchor');
      await page.locator('#cancel-project').click();
      await projectDialog.waitFor({ state: 'hidden' });
    }
  }
  await open();
  await search.fill('面板测试会话 3');
  const destination = await highlighted.getAttribute('id');
  await highlighted.click();
  await palette.waitFor({ state: 'hidden' });
  const sessionId = decodeURIComponent(destination.slice('command-option-'.length)).slice('session:'.length);
  await page.waitForURL(`**/sessions/${sessionId}`);
  await page.waitForFunction(() => {
    const node = document.activeElement;
    return (
      node instanceof HTMLElement &&
      node !== document.body &&
      node.checkVisibility() &&
      !node.closest('[inert]') &&
      !node.hasAttribute('disabled')
    );
  });
  assert.deepEqual(errors, []);
  console.log(
    'Command palette: Kobalte semantics, stable identity, live updates, IME, disabled options, focus, navigation, fixed dialog tops and responsive scrolling pass',
  );
} catch (error) {
  console.error(
    await page.evaluate(() => ({
      active: document.activeElement?.id || document.activeElement?.tagName,
      inputVisible: document.getElementById('message-input')?.checkVisibility(),
      targets: ['message-input', 'show-settings', 'toggle-projects', 'show-commands'].map((id) => {
        const node = document.getElementById(id);
        return {
          id,
          visible: node?.checkVisibility(),
          inert: !!node?.closest('[inert]'),
          disabled: node?.hasAttribute('disabled'),
        };
      }),
    })),
  );
  throw error;
} finally {
  await browser.close();
}
