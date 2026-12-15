import assert from 'node:assert/strict';
import { launchBrowser } from './test-fixtures/browser.js';

// Exercise the standard App without touching a running backend or configuration.
const { browser, page, serve } = await launchBrowser('src/main.tsx');
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const skills = Array.from({ length: 48 }, (_, index) => ({
  name: `mobile-skill-${index}`,
  description: `Skill ${index}: a description long enough to exercise a real scrolling settings panel.`,
}));
let saves = 0;
await serve();
await page.route('**/api/settings/**', async (route) => {
  const path = new URL(route.request().url()).pathname;
  let json;
  if (path === '/api/settings/models') json = {};
  else if (path === '/api/settings/skills') json = skills;
  else if (path === '/api/settings/extensions') {
    if (route.request().method() === 'PUT') saves++;
    json = { mcp_servers: [], disabled_skills: [] };
  } else throw new Error(`Unexpected settings request: ${path}`);
  await route.fulfill({ json });
});

function within(inner, outer, label) {
  assert.ok(inner, `${label} exists`);
  assert.ok(outer, `${label} container exists`);
  assert.ok(inner.x >= outer.x - 1 && inner.y >= outer.y - 1, `${label} starts in its container`);
  assert.ok(inner.x + inner.width <= outer.x + outer.width + 1, `${label} fits horizontally`);
  assert.ok(inner.y + inner.height <= outer.y + outer.height + 1, `${label} fits vertically`);
}

async function closeWithEscape(overlay) {
  // Auto-focusing a drawer's close button opens its tooltip. Escape dismisses
  // only that topmost layer; wait for its exit before dismissing the dialog.
  await page.waitForFunction(() => !document.querySelector('[role="tooltip"][data-closed]'));
  const expandedTooltip = page.locator('[role="tooltip"][data-expanded]');
  if (await expandedTooltip.count()) {
    const tooltip = page.locator(`[id="${await expandedTooltip.getAttribute('id')}"]`);
    await page.keyboard.press('Escape');
    await tooltip.waitFor({ state: 'hidden' });
    assert.equal(await overlay.isVisible(), true, 'Escape closes only the topmost tooltip');
  }
  await page.keyboard.press('Escape');
  await overlay.waitFor({ state: 'hidden' });
}

try {
  const project = { id: 'project', directory: '/fixture', name: 'Fixture project', archived: false };
  const session = {
    id: 'session',
    root_id: 'session',
    parent_id: null,
    project_id: project.id,
    selected_branch_id: 'branch',
    name: 'Overlay fixture session',
    title: null,
    model: 'fixture/model',
    archived: false,
    created_at: '2026-12-08T00:00:00Z',
    updated_at: '2026-12-08T00:00:00Z',
    usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
    queued: 0,
    child_count: 0,
    current_step: null,
    status: 'idle',
    active_started_at: null,
    last_result: null,
  };
  const calls = [];
  await page.routeWebSocket('**/rpc', (socket) => {
    socket.onMessage((raw) => {
      const { id, method, params } = JSON.parse(raw);
      calls.push(method);
      const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id, result }));
      switch (method) {
        case 'initialize':
          return reply({ protocol_version: 22, instance_id: 'overlay-fixture', host_resources: true });
        case 'model/list':
          return reply({ current: session.model, choices: [] });
        case 'model/defaults':
          return reply({ model: session.model, child_model: null });
        case 'session/read':
          return reply({ ...session, revision: '1' });
        case 'watch/close':
          return reply(null);
        case 'watch/open':
          if (params.kind === 'catalog') {
            return reply({
              watch_id: 'catalog',
              seq: '0',
              bots: [],
              projects: [project],
              sessions: [session],
            });
          }
          assert.deepEqual(params, {
            kind: 'session',
            session_id: session.id,
            branch_id: session.selected_branch_id,
          });
          return reply({
            watch_id: 'session',
            seq: '0',
            live_items: [],
            state: {
              session,
              revision: '1',
              history_head: null,
              tail_closed: true,
              execution_id: null,
              held_input_ids: [],
              retry: null,
              members: [],
              tasks: [],
              queue: { paused: false, total: 0, version: '0', next: null, entries: [] },
            },
          });
        default:
          assert.fail(`Unexpected overlay RPC ${method}`);
      }
    });
  });
  await page.goto('https://flat.test/sessions/session');
  const composer = page.locator('#message-input');
  await composer.fill('Keep the underlying conversation draft');
  const draft = await composer.elementHandle();
  const settings = page.locator('#settings-dialog');
  const panels = page.locator('.settings-panels');
  const save = page.getByRole('button', { name: '保存扩展配置', exact: true });
  for (const theme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme: theme });
    await page.waitForFunction((color) => document.documentElement.dataset.theme === color, theme);
    for (const viewport of [
      { width: 320, height: 568 },
      { width: 375, height: 812 },
      { width: 700, height: 812 },
      { width: 701, height: 812 },
      { width: 812, height: 375 },
      { width: 1440, height: 960 },
    ]) {
      await page.setViewportSize(viewport);
      await page.keyboard.press('Control+,');
      await settings.waitFor({ state: 'visible' });
      const phone = viewport.width <= 700;
      await page.waitForFunction(
        (orientation) =>
          document.querySelector('.settings-nav')?.getAttribute('aria-orientation') === orientation,
        phone ? 'horizontal' : 'vertical',
      );
      const box = await settings.boundingBox();
      const initialHeading = await page.locator('.settings-heading').boundingBox();
      within(await page.locator('#close-settings').boundingBox(), box, 'Initial settings close action');
      if (phone) {
        assert.deepEqual(box, { x: 0, y: 0, ...viewport }, `Settings fills ${viewport.width}px ${theme}`);
        assert.equal(await settings.evaluate((node) => getComputedStyle(node).borderRadius), '0px');
      } else {
        assert.ok(box.x > 0 && box.y > 0, 'Larger settings retain their outer margin');
        assert.equal(await settings.evaluate((node) => getComputedStyle(node).borderRadius), '14px');
      }
      assert.equal(
        await page.locator('.settings-nav').evaluate((node) => getComputedStyle(node).flexDirection),
        phone ? 'row' : 'column',
        'Visual and keyboard tab directions agree at the breakpoint',
      );
      await page.getByRole('tab', { name: '外观', exact: true }).focus();
      await page.keyboard.press(phone ? 'ArrowRight' : 'ArrowDown');
      assert.equal(
        await page.getByRole('tab', { name: '通知', exact: true }).getAttribute('aria-selected'),
        'true',
      );
      await page.getByRole('tab', { name: '扩展', exact: true }).click();
      await page.getByRole('tab', { name: /^Skills\s*48$/ }).waitFor();
      await save.waitFor({ state: 'visible' });
      assert.equal(await panels.evaluate((node) => node.scrollTop), 0);
      within(await save.boundingBox(), box, 'Initial extension save action');
      const skill = page.locator('.skill-setting').first();
      const nameBox = await skill.locator('strong').boundingBox();
      const summaryBox = await skill.locator('.skill-summary').boundingBox();
      const switchBox = await skill.getByRole('switch').locator('..').boundingBox();
      assert.ok(summaryBox.y >= nameBox.y + nameBox.height, 'Skill summaries occupy a second line');
      assert.equal(summaryBox.x, nameBox.x, 'Skill names and summaries share a left edge');
      assert.ok(
        Math.abs(nameBox.y + nameBox.height / 2 - switchBox.y - switchBox.height / 2) < 1,
        'Skill switches align with the name rather than the two-line block',
      );
      assert.equal(
        await skill.locator('.skill-summary').evaluate((node) => getComputedStyle(node).whiteSpace),
        'nowrap',
        'The second line truncates long summaries instead of adding more rows',
      );
      const heading = page.locator('.settings-heading');
      const headingBox = await heading.boundingBox();
      assert.deepEqual(headingBox, initialHeading, 'Navigating settings never scrolls the dialog header');
      assert.equal(
        await settings.evaluate((node) => node.scrollTop),
        0,
        'Settings navigation owns its scrolling',
      );
      await panels.evaluate((node) => {
        node.scrollTop = node.scrollHeight;
      });
      assert.ok(await panels.evaluate((node) => node.scrollTop > 0), 'Long skills use the content scroller');
      assert.deepEqual(await heading.boundingBox(), headingBox, 'Scrolling content keeps the heading fixed');
      within(await save.boundingBox(), box, 'Extension save action after scrolling');
      within(await page.locator('#close-settings').boundingBox(), box, 'Settings close action');
      await page.getByRole('tab', { name: '快捷键', exact: true }).click();
      assert.equal(
        await panels.evaluate((node) => node.scrollTop),
        0,
        'Category changes reset content scroll',
      );
      assert.equal(
        await page.locator('.settings-footer').isVisible(),
        false,
        'Other settings have no extension footer',
      );
      await page.locator('#close-settings').click();
      await settings.waitFor({ state: 'hidden' });
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    }
  }

  await page.setViewportSize({ width: 375, height: 812 });
  for (const name of ['projects', 'agents']) {
    const toggle = page.locator(`#toggle-${name}`);
    await toggle.click();
    const drawer = page.locator(`.drawer-${name}`);
    await drawer.waitFor({ state: 'visible' });
    await drawer.evaluate((node) => Promise.all(node.getAnimations().map((animation) => animation.finished)));
    assert.deepEqual(await drawer.boundingBox(), { x: 0, y: 0, width: 375, height: 812 });
    const close = drawer.locator('[data-close-drawer]');
    within(await close.boundingBox(), await drawer.boundingBox(), `${name} close action`);
    await closeWithEscape(drawer);
    await page.waitForFunction((id) => document.activeElement?.id === id, `toggle-${name}`);
  }
  await page.setViewportSize({ width: 812, height: 768 });
  await page.locator('#toggle-agents').click();
  const tabletDrawer = page.locator('.drawer-agents');
  await tabletDrawer.waitFor({ state: 'visible' });
  await tabletDrawer.evaluate((node) =>
    Promise.all(node.getAnimations().map((animation) => animation.finished)),
  );
  assert.equal((await tabletDrawer.boundingBox()).width, 500, 'Tablet drawer retains its existing width');
  await closeWithEscape(tabletDrawer);

  await page.setViewportSize({ width: 375, height: 812 });
  await page.locator('#toggle-projects').click();
  const projectDrawer = page.locator('.drawer-projects');
  const sessionRow = projectDrawer.locator('.session-row[data-session="session"]').first();
  const opener = await sessionRow.elementHandle();
  await sessionRow.click({ button: 'right' });
  await page.getByRole('menuitem', { name: '删除会话', exact: true }).click();
  const confirmation = page.getByRole('alertdialog', { name: '永久删除会话', exact: true });
  await confirmation.waitFor({ state: 'visible' });
  const confirmBox = await confirmation.boundingBox();
  assert.ok(
    confirmBox.x > 0 && confirmBox.y > 0 && confirmBox.height < 812,
    'Short confirmations are not fullscreen',
  );
  await page.keyboard.press('Escape');
  await confirmation.waitFor({ state: 'detached' });
  assert.ok(await projectDrawer.isVisible(), 'Escape dismisses the confirmation, not the drawer beneath it');
  await page.waitForFunction((row) => row === document.activeElement, opener);
  await closeWithEscape(projectDrawer);
  await page.waitForFunction(() => document.activeElement?.id === 'toggle-projects');

  await page.keyboard.press('Control+,');
  await settings.waitFor({ state: 'visible' });
  await page.getByRole('tab', { name: '扩展', exact: true }).click();
  await page.getByRole('tab', { name: /^MCP\s*0$/ }).click();
  await page.getByRole('button', { name: '添加 MCP', exact: true }).click();
  const input = page.getByRole('textbox', { name: 'MCP 名称', exact: true }).first();
  await input.fill('keyboard-server');
  // Exercise the existing visualViewport bridge, not a second overlay-specific keyboard mechanism.
  await page.evaluate(() => {
    Object.defineProperties(visualViewport, {
      height: { configurable: true, value: 420 },
      offsetTop: { configurable: true, value: 18 },
    });
    visualViewport.dispatchEvent(new Event('resize'));
  });
  await page.waitForFunction(() => document.documentElement.hasAttribute('data-keyboard'));
  assert.deepEqual(await settings.boundingBox(), { x: 0, y: 18, width: 375, height: 420 });
  within(await save.boundingBox(), await settings.boundingBox(), 'Keyboard-visible save action');
  within(
    await page.locator('#close-settings').boundingBox(),
    await settings.boundingBox(),
    'Keyboard-visible close action',
  );
  await page.evaluate(() => {
    delete visualViewport.height;
    delete visualViewport.offsetTop;
    visualViewport.dispatchEvent(new Event('resize'));
  });
  await page.waitForFunction(() => !document.documentElement.hasAttribute('data-keyboard'));
  assert.deepEqual(await settings.boundingBox(), { x: 0, y: 0, width: 375, height: 812 });
  await settings.getByRole('tab', { name: '快捷键', exact: true }).click();
  await settings.getByRole('tab', { name: '扩展', exact: true }).click();
  assert.equal(await input.inputValue(), 'keyboard-server', 'Switching categories does not discard a draft');
  assert.equal(saves, 0, 'Layout checks never submit configuration');
  assert.equal(calls.filter((method) => method === 'watch/open').length, 2);
  assert.ok(
    await draft.evaluate(
      (node) => node.isConnected && node.value === 'Keep the underlying conversation draft',
    ),
  );
  assert.deepEqual(errors, []);
  console.log(
    'Mobile settings/drawer layout, footer reachability, keyboard viewport and short confirmations passed',
  );
} finally {
  await browser.close();
}
