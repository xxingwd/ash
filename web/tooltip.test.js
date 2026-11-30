import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { mockTextConversation, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
try {
  await mockTextConversation(page, 'Tooltip copy fixture\n\n```text\ncode fixture\n```');
  await page.addInitScript(() => {
    window.copiedTexts = [];
    Object.defineProperty(navigator, 'clipboard', {
      value: { writeText: async (text) => window.copiedTexts.push(text) },
    });
  });
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  const copy = page
    .locator('.assistant-message .message-actions')
    .getByRole('button', { name: '复制', exact: true });
  const node = await copy.elementHandle();
  await copy.focus();
  const tip = page.getByRole('tooltip');
  await tip.waitFor();
  assert.equal(await tip.textContent(), '复制');
  assert.equal(await copy.getAttribute('title'), null, 'No duplicate native tooltip');
  assert.equal(await copy.getAttribute('aria-describedby'), await tip.getAttribute('id'));
  assert.equal(await copy.evaluate((element) => element.tagName), 'BUTTON');
  assert.equal(await copy.locator('button').count(), 0, 'No nested trigger button');
  assert.ok(
    await node.evaluate((element) => element === document.activeElement),
    'Tooltip leaves focus on the existing button',
  );
  await copy.press('Enter');
  await page.waitForFunction(() => window.copiedTexts.length === 1);
  await tip.waitFor({ state: 'hidden' });
  assert.deepEqual(
    await page.evaluate(() => window.copiedTexts),
    ['Tooltip copy fixture\n\n```text\ncode fixture\n```'],
    'Original click handler fires once',
  );
  assert.ok(await node.evaluate((element) => element.isConnected && element === document.activeElement));
  await page.locator('#message-input').focus();
  await page.locator('.assistant-message').hover();
  await copy.hover();
  await tip.waitFor();
  assert.equal(await tip.textContent(), '复制');
  await page.mouse.move(700, 20);
  await tip.waitFor({ state: 'hidden' });

  // The shared control remains native-disabled with no focusable wrapper.
  const send = page.locator('.send-button');
  await send.waitFor();
  assert.equal(await send.isDisabled(), true);
  await send.hover({ force: true });
  assert.equal(await tip.count(), 0);
  assert.equal(await send.evaluate((element) => element.parentElement.closest('button')), null);
  await page.locator('#message-input').focus();
  await send.evaluate((element) => element.focus());
  assert.equal(
    await page.locator('#message-input').evaluate((element) => element === document.activeElement),
    true,
  );

  // A modal dialog must not aria-hide its tooltip portal outside the dialog subtree.
  await page.locator('#message-input').focus();
  await page.keyboard.press('Control+,');
  const settings = page.locator('#settings-dialog');
  await settings.waitFor();
  const settingsClose = settings.locator('#close-settings');
  await settingsClose.focus();
  await settingsClose.hover();
  const settingsTip = page.getByRole('tooltip').filter({ hasText: '关闭全局设置' });
  await settingsTip.waitFor();
  assert.equal(await settingsTip.evaluate((node) => !!node.closest('#settings-dialog')), true);
  await page.keyboard.press('Escape');
  await settingsTip.waitFor({ state: 'detached' });
  assert.equal(await settings.isVisible(), true);
  await page.keyboard.press('Escape');
  await settings.waitFor({ state: 'hidden' });
  await page.waitForFunction(() => document.getElementById('message-input') === document.activeElement);

  // Start the independently mounted drawer scenario with a fresh overlay stack.
  await page.reload();
  await waitForApp(page);
  // Escape dismisses a tooltip inside a drawer before dismissing its dialog.
  await page.setViewportSize({ width: 375, height: 812 });
  await page.locator('#toggle-agents').click();
  const dialog = page.locator('.drawer-agents');
  await dialog.waitFor();
  const close = dialog.locator('[data-close-drawer]');
  const backdrop = page.locator('#drawer-backdrop');
  // Kobalte restores background focus from a setTimeout(0) if the open
  // autofocus subscribed the focus scope to the tooltip. Flush that timer,
  // then assert it did not run.
  await page.evaluate(() => new Promise((resolve) => setTimeout(resolve, 0)));
  assert.equal(
    await close.evaluate((element) => element === document.activeElement),
    true,
    'Opening the drawer keeps focus on its close button',
  );
  const rawTip = page.locator('[role="tooltip"]').filter({ hasText: '关闭侧栏' });
  await rawTip.waitFor();
  // aria-hidden is applied on the next frame. Flush it, then require the tooltip
  // to still be inside the drawer and exposed.
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  const placement = await rawTip.evaluate((node) => {
    const dialog = node.closest('[role="dialog"]');
    return {
      inDrawer: dialog?.classList.contains('drawer-agents') === true,
      ariaHidden: node.getAttribute('aria-hidden') === 'true' || !!node.closest('[aria-hidden="true"]'),
      inert: !!node.closest('[inert]'),
    };
  });
  assert.equal(placement.inDrawer, true, 'Drawer tooltip portals into the drawer dialog');
  assert.equal(placement.ariaHidden, false, 'Drawer tooltip stays aria-visible');
  assert.equal(placement.inert, false, 'Drawer tooltip is not inert');
  const drawerTip = page.getByRole('tooltip').filter({ hasText: '关闭侧栏' });
  assert.equal(await drawerTip.count(), 1, 'Drawer tooltip is exposed to the accessibility tree');
  const scope = await page.evaluate(() => {
    const panel = document.querySelector('.drawer-agents');
    window.drawerScope = {
      traps: [...panel.querySelectorAll('[data-focus-trap]')],
      panel,
      backdrop: document.getElementById('drawer-backdrop'),
      removals: [],
    };
    new MutationObserver((records) => {
      for (const record of records) {
        for (const node of record.removedNodes) {
          if (node.nodeType !== 1) continue;
          if (
            node === window.drawerScope.panel ||
            node === window.drawerScope.backdrop ||
            node.hasAttribute?.('data-focus-trap') ||
            node.querySelector?.('[data-focus-trap]')
          ) {
            window.drawerScope.removals.push(node);
          }
        }
      }
    }).observe(document.documentElement, { childList: true, subtree: true });
    return { traps: window.drawerScope.traps.length };
  });
  assert.equal(scope.traps, 2, 'Drawer focus scope is mounted');
  const drawerTooltipId = await drawerTip.getAttribute('id');
  await page.keyboard.press('Escape');
  await drawerTip.waitFor({ state: 'detached' });
  // Flush Kobalte's focus-scope unmount timer. The assertion is that it does not run.
  await page.evaluate(() => new Promise((resolve) => setTimeout(resolve, 0)));
  assert.equal(await dialog.isVisible(), true, 'First Escape closes only the nested tooltip');
  assert.equal(
    await close.evaluate((element) => element.isConnected && element === document.activeElement),
    true,
    'Closing the tooltip keeps focus inside the drawer',
  );
  assert.equal(
    await page.getByRole('tooltip').count(),
    0,
    'Closing the tooltip does not focus the background',
  );
  const retained = await page.evaluate(() => ({
    traps: window.drawerScope.traps.every((node) => node.isConnected),
    panel: window.drawerScope.panel.isConnected,
    backdrop: window.drawerScope.backdrop.isConnected,
    removals: window.drawerScope.removals
      .filter((node) => !node.isConnected)
      .map((node) => node.id || node.tagName),
  }));
  assert.equal(retained.traps, true, 'Closing the tooltip does not unmount the focus scope');
  assert.equal(retained.panel, true);
  assert.equal(retained.backdrop, true, 'Closing the tooltip keeps the drawer backdrop');
  assert.deepEqual(retained.removals, []);
  await page.keyboard.press('Escape');
  await dialog.waitFor({ state: 'hidden' });
  await backdrop.waitFor({ state: 'detached' });
  assert.equal(
    await page.locator(`[id="${drawerTooltipId}"]`).count(),
    0,
    'Closing the drawer removes its tooltip portal',
  );
  await page.waitForFunction(() => document.getElementById('toggle-agents') === document.activeElement);
  assert.equal(
    await page.locator('#toggle-agents').evaluate((element) => element === document.activeElement),
    true,
    'Second Escape closes the drawer and restores its trigger',
  );
  assert.deepEqual(errors, []);
  console.log('Tooltip hover, keyboard focus, click, disabled and nested dialog checks passed');
} finally {
  await browser.close();
}
