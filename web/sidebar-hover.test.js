import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeTurnSession, mockTurnRpc, turnFixture } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const project = { id: 'hover-project', directory: '/fixture/hover', name: 'Hover', archived: false };
const sessions = ['current-session', 'hover-session'].map((id) => makeTurnSession(id, project.id));

async function checkGroupChevrons(page, container) {
  for (const trigger of await container.locator('.session-group-heading').all()) {
    const chevron = trigger.locator('.group-chevron');
    const opacity = () => chevron.evaluate((node) => getComputedStyle(node).opacity);
    await page.mouse.move(0, 0);
    assert.equal(await trigger.getAttribute('aria-expanded'), 'true');
    assert.equal(await opacity(), '0', 'Expanded groups hide their arrow when not hovered');
    await trigger.hover();
    assert.equal(await opacity(), '1', 'Expanded groups reveal their arrow on hover');
    await trigger.click();
    await page.mouse.move(0, 0);
    assert.equal(await trigger.getAttribute('aria-expanded'), 'false');
    assert.equal(await opacity(), '1', 'Collapsed groups always show their expansion arrow');
    await trigger.click();
    await page.mouse.move(0, 0);
    assert.equal(await trigger.getAttribute('aria-expanded'), 'true');
    assert.equal(await opacity(), '0', 'Reopening restores hover-only arrows');
  }
}

try {
  for (const colorScheme of ['light', 'dark']) {
    const page = await browser.newPage({ viewport: { width: 1440, height: 960 }, colorScheme });
    page.setDefaultTimeout(5000);
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    await mockTurnRpc(page, (call, _socket, rpcState) => {
      switch (call.method) {
        case 'model/list':
          return { current: null, choices: [] };
        case 'subscription/subscribe':
          rpcState.seed(turnFixture(call.params.scope, [project], sessions));
          return null;
        case 'subscription/unsubscribe':
          return null;
        default:
          throw new Error(`Unexpected hover RPC: ${call.method}`);
      }
    });
    await page.goto(`${base}/sessions/current-session`, { waitUntil: 'commit' });
    await page.locator('#project-list .project-heading').waitFor();
    const recentRow = page.locator('.recent-sessions .session-row[data-session="hover-session"]');
    const projectRow = page.locator('.project-group .session-row[data-session="hover-session"]');
    const appearance = (row) =>
      row.evaluate((node) => ({
        background: getComputedStyle(node.closest('.session-heading')).backgroundColor,
        color: getComputedStyle(node).color,
      }));
    for (const [hovered, other] of [
      [recentRow, projectRow],
      [projectRow, recentRow],
    ]) {
      await page.mouse.move(0, 0);
      await other.focus();
      const idle = await appearance(hovered);
      const otherIdle = await appearance(other);
      await hovered.hover();
      const active = await appearance(hovered);
      assert.notEqual(active.background, idle.background, 'Only the hovered row gains a background');
      assert.notEqual(active.color, idle.color, 'The hovered row gains emphasis');
      assert.deepEqual(await appearance(other), otherIdle, 'The duplicate keeps its idle style');
      assert.ok(await other.evaluate((node) => node === document.activeElement));
      await page.mouse.move(0, 0);
      assert.deepEqual(await appearance(hovered), idle, 'Leaving restores the hovered row’s idle style');
    }
    await page.locator('.project-label').click();
    assert.equal(await projectRow.isVisible(), false);
    await recentRow.hover();
    assert.equal(await projectRow.isVisible(), false);
    await page.locator('.project-label').click();

    for (const surface of ['sidebar', 'board']) {
      if (surface === 'board') {
        await page.getByRole('link', { name: '看板', exact: true }).click();
        await page.locator('.board-project-heading').waitFor();
      }
      const container = page.locator(surface === 'sidebar' ? '#project-list' : '.board-scroll');
      await checkGroupChevrons(page, container);
      const heading = page.locator(surface === 'sidebar' ? '.project-heading' : '.board-project-heading');
      const trigger = heading.locator(surface === 'sidebar' ? '.project-label' : '.session-group-heading');
      const add = heading.getByRole('button', { name: '在 Hover 中新建会话', exact: true });
      const visibility = () =>
        add.evaluate((node) => {
          const style = getComputedStyle(node);
          return { opacity: style.opacity, events: style.pointerEvents };
        });
      await page.mouse.move(0, 0);
      assert.deepEqual(await visibility(), { opacity: '0', events: 'none' });
      for (let click = 0; click < 2; click++) {
        const expanded = await trigger.getAttribute('aria-expanded');
        await trigger.click();
        assert.notEqual(await trigger.getAttribute('aria-expanded'), expanded);
        assert.deepEqual(await visibility(), { opacity: '1', events: 'auto' });
        await page.mouse.move(0, 0);
        assert.ok(await trigger.evaluate((node) => node === document.activeElement));
        assert.deepEqual(
          await visibility(),
          { opacity: '0', events: 'none' },
          `${surface}: mouse focus must not keep the plus visible after leaving`,
        );
      }
      await page.keyboard.press('Tab');
      assert.ok(await add.evaluate((node) => node === document.activeElement));
      assert.deepEqual(await visibility(), { opacity: '1', events: 'auto' });
      await page.keyboard.press('Shift+Tab');
      assert.ok(await trigger.evaluate((node) => node === document.activeElement));
      assert.deepEqual(
        await visibility(),
        { opacity: '1', events: 'auto' },
        `${surface}: keyboard focus on the heading keeps its plus available`,
      );
      await page.setViewportSize({ width: 375, height: 812 });
      if (surface === 'sidebar') {
        await page.locator('#toggle-projects').click();
        await page.locator('.drawer-projects').waitFor();
      }
      assert.deepEqual(await visibility(), { opacity: '1', events: 'auto' });
      for (const chevron of await container.locator('.session-group-heading > .group-chevron').all())
        assert.equal(await chevron.evaluate((node) => getComputedStyle(node).opacity), '1');
      if (surface === 'sidebar')
        await page.getByRole('button', { name: '关闭项目侧栏', exact: true }).click();
      await page.setViewportSize({ width: 1440, height: 960 });
    }
    assert.deepEqual(errors, []);
    await page.close();
  }
  console.log(
    'Duplicate rows hover independently; group arrows and plus buttons retain hover, keyboard and narrow-screen behavior in both themes',
  );
} finally {
  await browser.close();
}
