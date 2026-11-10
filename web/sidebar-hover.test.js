import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeSession, mockRpc, waitForApp } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const project = { id: 'hover-project', directory: '/fixture/hover', name: 'Hover', archived: false };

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
    let serial = 0;
    await mockRpc(page, (call) => {
      switch (call.method) {
        case 'initialize':
          return { protocol_version: 10, instance_id: 'hover-fixture' };
        case 'model/list':
          return { current: null, choices: [] };
        case 'subscription/subscribe':
          return {
            subscription_id: String(++serial),
            snapshot: {
              scope: call.params.scope,
              projects: call.params.scope.kind === 'projects' ? [project] : [],
              sessions:
                call.params.scope.kind === 'projects' ? [] : [makeSession('hover-session', project.id)],
              messages: [],
              branches: [],
            },
          };
        case 'subscription/unsubscribe':
          return null;
        default:
          throw new Error(`Unexpected hover RPC: ${call.method}`);
      }
    });
    await page.goto(base, { timeout: 30000 });
    await waitForApp(page);
    for (const surface of ['sidebar', 'board']) {
      if (surface === 'board') {
        await page.getByRole('link', { name: 'Agent 看板', exact: true }).click();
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
    'Collapsed group arrows stay visible; expanded arrows and plus buttons retain hover, keyboard and narrow-screen behavior in both themes',
  );
} finally {
  await browser.close();
}
