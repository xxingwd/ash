import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { makeSession, mockRpc, openSettings, setTheme, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
const page = await context.newPage(),
  errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = { id: 'agent-project', directory: '/fixture/agents', name: 'Ash', archived: false };
const snapshotProjects = [project];
const sessions = [
  makeSession('root', project.id, { title: '实现侧栏', updated_at: '2026-10-20T00:00:00.000000000Z' }),
  makeSession('child', project.id, {
    parent_id: 'root',
    root_id: 'root',
    name: 'atlas',
    title: '检查布局',
    created_at: '2026-10-17T00:00:00.000000000Z',
  }),
  makeSession('sibling', project.id, {
    parent_id: 'root',
    root_id: 'root',
    name: 'sage',
    title: '检查交互',
    created_at: '2026-10-18T00:00:00.000000000Z',
  }),
  makeSession('grandchild', project.id, {
    parent_id: 'child',
    root_id: 'root',
    name: 'nova',
    title: '验证键盘操作',
  }),
  makeSession('other', project.id, { title: '独立会话', updated_at: '2026-10-19T00:00:00.000000000Z' }),
  makeSession('archived-newer', project.id, {
    archived: true,
    created_at: '2026-10-19T00:00:00.000000000Z',
    updated_at: '2026-10-19T00:00:00.000000000Z',
  }),
  makeSession('archived-active', project.id, {
    archived: true,
    created_at: '2026-10-18T00:00:00.000000000Z',
    updated_at: '2026-10-20T00:00:00.000000000Z',
  }),
];
let registration = 0,
  navigations = 0,
  projectSubscription;
const sockets = await mockRpc(page, (call) => {
  if (call.method === 'initialize') return { protocol_version: 10, instance_id: 'fixture-instance' };
  if (call.method === 'model/list')
    return {
      current: 'fixture/coding',
      choices: [{ id: 'fixture/coding', name: 'Fixture', provider: 'fixture', current: true, recent: true }],
    };
  if (call.method === 'subscription/unsubscribe') return null;
  if (call.method === 'subscription/subscribe') {
    const scope = call.params.scope,
      id = String(++registration);
    if (scope.kind === 'project' && scope.project_id === project.id) projectSubscription = id;
    if (scope.kind === 'session') navigations++;
    return {
      subscription_id: id,
      snapshot: {
        scope,
        projects: scope.kind === 'projects' ? snapshotProjects : [],
        sessions:
          scope.kind === 'projects'
            ? []
            : scope.kind === 'session'
              ? sessions.filter((s) => s.id === scope.session_id)
              : sessions.filter((s) => s.project_id === scope.project_id),
        messages: [],
        branches: [],
      },
    };
  }
  throw new Error(`Unexpected sidebar RPC: ${call.method}`);
});
await page.addInitScript((project) => {
  if (window.top !== window) return;
  if (!localStorage.getItem('ash.last-session'))
    localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: 'root' }));
}, project);
const row = (id) => page.locator(`[data-sidebar-projects] .project-group .session-row[data-session="${id}"]`);
const toggle = (id) => row(id).locator('..').locator('.agent-expand');
const children = (id) => page.locator(`#session-agents-${id}`);
const selected = (id) =>
  page.waitForFunction(
    (id) =>
      document
        .querySelector(`[data-sidebar-projects] .project-group .session-row[data-session="${id}"]`)
        ?.getAttribute('aria-current') === 'true',
    id,
  );
async function checkPlusButtons() {
  const geometry = await page.locator('.sidebar-add').evaluateAll((nodes) =>
    nodes.map((node) => {
      const box = node.getBoundingClientRect(),
        icon = node.querySelector('svg'),
        style = getComputedStyle(icon);
      return {
        width: box.width,
        height: box.height,
        right: box.right,
        iconWidth: icon.getBoundingClientRect().width,
        stroke: style.strokeWidth,
      };
    }),
  );
  assert.equal(geometry.length, 2);
  assert.deepEqual(
    geometry[0],
    geometry[1],
    'Project and new-session plus buttons share size, icon stroke and alignment',
  );
  const visibility = () =>
    page.locator('.sidebar-add').evaluateAll((nodes) =>
      nodes.map((node) => {
        const style = getComputedStyle(node);
        return { opacity: style.opacity, events: style.pointerEvents };
      }),
    );
  if (page.viewportSize().width > 1050) {
    assert.deepEqual(
      await visibility(),
      [
        { opacity: '0', events: 'none' },
        { opacity: '0', events: 'none' },
      ],
      'Plus buttons stay hidden until their heading is hovered',
    );
    await page.locator('#project-list > .session-group').nth(1).locator('.session-group-heading').hover();
    assert.deepEqual(await visibility(), [
      { opacity: '1', events: 'auto' },
      { opacity: '0', events: 'none' },
    ]);
    await page.locator('[data-sidebar-projects] .project-heading').first().hover();
    assert.deepEqual(await visibility(), [
      { opacity: '0', events: 'none' },
      { opacity: '1', events: 'auto' },
    ]);
    await page.mouse.move(0, 0);
    await page.locator('[data-sidebar-projects] .new-session').first().focus();
    assert.equal((await visibility())[1].opacity, '1', 'Keyboard focus keeps the new-session action visible');
    await page.evaluate(() => document.activeElement?.blur());
  } else {
    assert.deepEqual(
      await visibility(),
      [
        { opacity: '1', events: 'auto' },
        { opacity: '1', events: 'auto' },
      ],
      'Narrow and touch layouts keep plus buttons available',
    );
  }
}
async function checkLongCommandList() {
  const longList = Array.from({ length: 40 }, (_, index) =>
    makeSession(`long-${index}`, project.id, {
      title: `长列表会话 ${index}`,
      updated_at: `2026-10-18T00:00:${String(59 - index).padStart(2, '0')}.000000000Z`,
    }),
  );
  sessions.push(...longList);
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
  longList.forEach(emit);
  await page.setViewportSize({ width: 1440, height: 960 });
  await page.locator('[data-sidebar-projects] .project-group .more-sessions').click();
  assert.equal(await row('long-20').isVisible(), true, 'Loading more reveals older sessions');
  await page.reload();
  await waitForApp(page);
  await selected('root');
  assert.equal(await row('long-20').count(), 0, 'Reload starts with the default session range');
  await page.locator('[data-sidebar-projects] .project-group .more-sessions').click();
  assert.equal(await row('long-20').isVisible(), true);
  const frames = () =>
    page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
  const active = () => page.locator('.command-option[data-highlighted]');
  const assertVisible = async () => {
    await frames();
    assert.equal(
      await active().evaluate((node) => {
        const box = node.getBoundingClientRect();
        const host = node.closest('.command-results').getBoundingClientRect();
        return box.top >= host.top - 1 && box.bottom <= host.bottom + 1;
      }),
      true,
      'The selected command stays fully visible after reordering or layout changes',
    );
  };
  const checkHoverWhileFollowing = async () => {
    const viewport = page.viewportSize();
    await page.mouse.move(10, 10);
    await page.setViewportSize({ width: viewport.width, height: 700 });
    await page.locator('#command-search').press('ArrowDown');
    await frames();
    // Do not assign scrollTop: that would pause following before the hover under test.
    const point = await page.locator('#command-results').evaluate((host) => {
      const box = host.getBoundingClientRect();
      const option = [...host.children].find((node) => {
        const row = node.getBoundingClientRect();
        return row.top > box.top && row.top < box.bottom - 2 && row.bottom > box.bottom;
      });
      if (!option) return null;
      const row = option.getBoundingClientRect();
      return {
        id: option.id,
        x: row.left + 20,
        y: (row.top + box.bottom - 1) / 2,
        scrollTop: host.scrollTop,
      };
    });
    assert.ok(point, 'The following list has a partially visible option to hover');
    assert.notEqual(await active().getAttribute('id'), point.id);
    await page.mouse.move(point.x, point.y);
    await frames();
    assert.equal(await active().getAttribute('id'), point.id, 'Hover changes the selected command');
    assert.equal(
      await page.locator('#command-results').evaluate((host) => host.scrollTop),
      point.scrollTop,
      'Hovering while following does not scroll a partially visible option into view',
    );
    assert.equal(
      await page.locator('#command-search').evaluate((node) => node === document.activeElement),
      true,
      'Hover preserves the search input focus',
    );
    await page.mouse.move(10, 10);
    await page.setViewportSize(viewport);
  };
  let activity = 0;
  const promote = (session) => {
    session.updated_at = `2026-11-01T00:00:00.${String(activity++).padStart(9, '0')}Z`;
    emit(session);
  };
  for (const width of [1440, 375]) {
    await page.setViewportSize({ width, height: width === 1440 ? 960 : 812 });
    for (const theme of ['light', 'dark']) {
      await setTheme(page, theme);
      await page.keyboard.press('Control+k');
      const search = page.locator('#command-search');
      await search.fill('长列表会话');
      assert.equal(await page.locator('.command-option').count(), 40);
      await checkHoverWhileFollowing();
      const results = page.locator('#command-results');
      await frames();
      await page.mouse.move(10, 10);
      const point = await results.evaluate((host) => {
        host.scrollTop = 20;
        const box = host.getBoundingClientRect();
        return { x: box.left + 20, y: box.bottom - 10, top: host.scrollTop };
      });
      await frames();
      await page.mouse.move(point.x, point.y);
      await frames();
      assert.equal(
        await results.evaluate((host) => host.scrollTop),
        point.top,
        'Hovering a partially visible row does not scroll the list',
      );
      await page.mouse.move(10, 10);
      if (width === 375) {
        const cdp = await page.context().newCDPSession(page);
        const touchSelected = await active().getAttribute('id');
        await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true });
        await cdp.send('Input.dispatchTouchEvent', {
          type: 'touchStart',
          touchPoints: [{ x: point.x, y: point.y }],
        });
        await cdp.send('Input.dispatchTouchEvent', {
          type: 'touchMove',
          touchPoints: [{ x: point.x, y: point.y - 5 }],
        });
        await frames();
        assert.equal(
          await results.evaluate((host) => host.scrollTop),
          point.top,
          'A small touch movement does not trigger selection scrolling',
        );
        await cdp.send('Input.dispatchTouchEvent', {
          type: 'touchMove',
          touchPoints: [{ x: point.x, y: point.y - 80 }],
        });
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        await page.waitForFunction(
          (top) => document.getElementById('command-results').scrollTop > top,
          point.top,
        );
        assert.equal(
          await active().getAttribute('id'),
          touchSelected,
          'Touch scrolling does not change the keyboard selection',
        );
        await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
        await cdp.detach();
      }
      await search.fill('长列表会话 ');
      for (let index = 0; index < 20; index++) await search.press('ArrowDown');
      await assertVisible();
      const option = await active().elementHandle();
      const id = await active().getAttribute('id');
      const target = longList.find(
        (session) => id === `command-option-${encodeURIComponent(`session:${session.id}`)}`,
      );
      await page.setViewportSize({ width, height: 568 });
      await assertVisible();
      await page.setViewportSize({ width, height: width === 1440 ? 960 : 812 });
      await assertVisible();
      const precedingIds = await page.locator('.command-option').evaluateAll((nodes) => {
        const host = document.getElementById('command-results').getBoundingClientRect();
        return nodes
          .filter((node) => {
            const box = node.getBoundingClientRect();
            return box.top >= host.top && box.bottom <= host.bottom && !node.hasAttribute('data-highlighted');
          })
          .slice(0, 2)
          .map((node) => node.id);
      });
      assert.equal(precedingIds.length, 2, 'The reflow case changes visible rows before the selection');
      const preceding = longList.filter((session) =>
        precedingIds.includes(`command-option-${encodeURIComponent(`session:${session.id}`)}`),
      );
      for (const session of preceding) {
        session.title += ' 标题换行内容'.repeat(18);
        emit(session);
      }
      await page.waitForFunction(
        (ids) => ids.every((id) => document.getElementById(id)?.textContent.includes('标题换行内容')),
        precedingIds,
      );
      await assertVisible();
      promote(target);
      await page.waitForFunction((id) => document.querySelector('.command-option')?.id === id, id);
      await assertVisible();
      longList.filter((session) => session !== target).forEach(promote);
      await page.waitForFunction(
        (id) => [...document.querySelectorAll('.command-option')].at(-1)?.id === id,
        id,
      );
      await assertVisible();
      assert.equal(
        await option.evaluate((node) => node.isConnected && node.hasAttribute('data-highlighted')),
        true,
      );
      assert.equal(await search.inputValue(), '长列表会话 ');
      assert.equal(await search.evaluate((node) => node === document.activeElement), true);

      let scrollTop = await page.locator('#command-results').evaluate((node) => {
        node.scrollTop = 100;
        return node.scrollTop;
      });
      target.title += ' 更新';
      emit(target);
      await page.waitForFunction(
        (title) => document.querySelector('.command-option[data-highlighted] span')?.textContent === title,
        target.title,
      );
      await frames();
      assert.equal(
        await page.locator('#command-results').evaluate((node) => node.scrollTop),
        scrollTop,
        'Metadata updates without reordering do not override manual scrolling',
      );
      const hostBox = await results.boundingBox();
      await page.mouse.move(hostBox.x + hostBox.width - 3, hostBox.y + hostBox.height / 2);
      await page.mouse.wheel(0, 120);
      await page.waitForFunction(
        (top) => document.getElementById('command-results').scrollTop > top,
        scrollTop,
      );
      await frames();
      scrollTop = await results.evaluate((host) => host.scrollTop);
      await page.mouse.move(10, 10);
      const pausedId = longList.find((session) => session !== target);
      promote(pausedId);
      await page.waitForFunction(
        (id) => document.querySelector('.command-option')?.id === id,
        `command-option-${encodeURIComponent(`session:${pausedId.id}`)}`,
      );
      await frames();
      assert.equal(
        await results.evaluate((host) => host.scrollTop),
        scrollTop,
        'Background reordering does not resume following after manual scrolling',
      );
      const pausedTitle = pausedId.title;
      pausedId.title += ' 暂停跟随时换行'.repeat(18);
      emit(pausedId);
      await page.waitForFunction(
        (title) => document.querySelector('.command-option span')?.textContent === title,
        pausedId.title,
      );
      await frames();
      assert.equal(
        await results.evaluate((host) => host.scrollTop),
        scrollTop,
        'Row resizing does not resume following after manual scrolling',
      );
      await page.setViewportSize({ width, height: 568 });
      await frames();
      assert.equal(
        await results.evaluate((host) => host.scrollTop),
        scrollTop,
        'Resizing does not resume following after manual scrolling',
      );
      await page.setViewportSize({ width, height: width === 1440 ? 960 : 812 });
      await search.press('ArrowUp');
      await assertVisible();
      await search.press('ArrowDown');
      await assertVisible();
      assert.equal(await active().getAttribute('id'), id);
      const targetTitle = target.title;
      target.title += ' 超长标题'.repeat(300);
      emit(target);
      await page.waitForFunction(() => {
        const option = document.querySelector('.command-option[data-highlighted]');
        return option.offsetHeight > document.getElementById('command-results').clientHeight;
      });
      await frames();
      assert.ok(
        await active().evaluate(
          (node) =>
            Math.abs(node.getBoundingClientRect().top - node.parentElement.getBoundingClientRect().top) < 1,
        ),
        'An oversized selected row aligns its top with the viewport',
      );
      const oversizedTop = await results.evaluate((host) => host.scrollTop);
      await frames();
      assert.equal(
        await results.evaluate((host) => host.scrollTop),
        oversizedTop,
        'An oversized row does not oscillate between its top and bottom',
      );
      target.title = targetTitle;
      emit(target);
      await page.waitForFunction(
        (title) => document.querySelector('.command-option[data-highlighted] span')?.textContent === title,
        targetTitle,
      );
      await assertVisible();
      pausedId.title = pausedTitle;
      emit(pausedId);
      for (const session of preceding) {
        session.title = `长列表会话 ${longList.indexOf(session)}`;
        emit(session);
      }
      await search.press('Enter');
      await selected(target.id);
    }
  }
}
async function checkProjectOrder() {
  await page.setViewportSize({ width: 1440, height: 960 });
  const other = { id: 'order-project', directory: '/fixture/zulu', name: 'Zulu', archived: false };
  const newer = makeSession('order-session', other.id, {
    title: '项目顺序回归',
    updated_at: '2027-01-01T00:00:00.000000000Z',
  });
  snapshotProjects.push(other);
  sessions.push(newer);
  await page.goto(new URL('/sessions/root', page.url()).href);
  await waitForApp(page);
  await selected('root');
  const groups = page.locator('[data-sidebar-projects] .project-group');
  const order = () => groups.evaluateAll((nodes) => nodes.map((node) => node.dataset.projectDirectory));
  const expected = [project.directory, other.directory];
  assert.deepEqual(await order(), expected, 'Project order follows the snapshot, not session activity');
  const label = page.locator(`[data-project-label="${project.directory}"]`);
  const original = await groups.first().elementHandle();
  await label.focus();
  const root = sessions.find((session) => session.id === 'root');
  root.revision = String(BigInt(root.revision) + 1n);
  root.updated_at = '2028-01-01T00:00:00.000000000Z';
  for (const socket of sockets)
    socket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'event',
        params: { subscription_id: projectSubscription, event: { kind: 'session', view: root } },
      }),
    );
  await page.waitForFunction(
    () =>
      document.querySelector('[data-sidebar-projects] .project-group .session-row')?.dataset.session ===
      'root',
  );
  assert.deepEqual(await order(), expected, 'Session activity never moves project groups');
  assert.ok(
    await original.evaluate((node) => node.isConnected && node.contains(document.activeElement)),
    'Activity preserves the project group node and its focused heading',
  );
  await row(newer.id).click();
  await selected(newer.id);
  assert.deepEqual(await order(), expected, 'Opening another project does not move it');
  await page.reload();
  await waitForApp(page);
  await selected(newer.id);
  assert.deepEqual(await order(), expected, 'Reload restores snapshot order independent of selection');
  await page.getByRole('link', { name: 'Agent 看板', exact: true }).click();
  await page.locator('[data-board-project]').first().waitFor();
  assert.deepEqual(
    await page
      .locator('[data-board-project]')
      .evaluateAll((nodes) => nodes.map((node) => node.dataset.boardProject)),
    [project.id, other.id],
    'Board project groups share snapshot order',
  );
}
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5178');
  await waitForApp(page);
  await selected('root');
  const projectLabel = page.locator('[data-sidebar-projects] [data-project-label="/fixture/agents"]');
  await projectLabel.click();
  assert.equal(
    await page.locator('[data-sidebar-projects] .project-group .session-list').first().first().isVisible(),
    false,
    'Collapsing a project hides its sessions',
  );
  await page.reload();
  await waitForApp(page);
  await selected('root');
  assert.equal(
    await page.locator('[data-sidebar-projects] .project-group .session-list').first().first().isVisible(),
    false,
    'Project collapse survives a page reload',
  );
  await projectLabel.click();
  await row('root').waitFor();
  assert.equal(
    await children('root').isVisible(),
    false,
    'Agents still start collapsed after restoring the project',
  );
  assert.equal(await toggle('other').count(), 0, 'Leaf sessions have no expansion control');
  assert.deepEqual(
    await page
      .locator('[data-sidebar-projects] .project-group .session-list')
      .first()
      .evaluate((node) => {
        const s = getComputedStyle(node);
        return { indent: s.paddingLeft, border: s.borderLeftWidth, margin: s.marginLeft };
      }),
    { indent: '6px', border: '0px', margin: '0px' },
  );
  await page.mouse.move(0, 0);
  await page.evaluate(() => document.activeElement?.blur());
  await checkPlusButtons();
  const rootOrder = () =>
    page
      .locator(
        '[data-sidebar-projects] .project-group > .session-list > .session-node > .row-menu-anchor .session-row',
      )
      .evaluateAll((nodes) => nodes.map((node) => node.dataset.session));
  assert.deepEqual(
    await rootOrder(),
    ['root', 'other'],
    'Recent activity, not ID or insertion order, determines root order',
  );
  const rootNode = await row('root').elementHandle();
  await page.locator('#show-commands').click();
  const search = page.locator('#command-search');
  await search.fill('切换会话');
  const activeOption = () => page.locator('.command-option[data-highlighted]');
  assert.match(await activeOption().innerText(), /实现侧栏/);
  const selectedOption = await activeOption().elementHandle();
  const other = sessions.find((session) => session.id === 'other');
  other.updated_at = '2026-10-21T00:00:00.000000000Z';
  for (const socket of sockets)
    socket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'event',
        params: { subscription_id: projectSubscription, event: { kind: 'session', view: other } },
      }),
    );
  await page.waitForFunction(
    () =>
      document.querySelector(
        '[data-sidebar-projects] .project-group > .session-list > .session-node .session-row',
      )?.dataset.session === 'other',
  );
  assert.deepEqual(await rootOrder(), ['other', 'root'], 'Activity updates move an existing root to the top');
  assert.equal(
    await rootNode.evaluate(
      (node) =>
        node.isConnected &&
        node ===
          document.querySelector('[data-sidebar-projects] .project-group .session-row[data-session="root"]'),
    ),
    true,
    'Reordering preserves existing row identity',
  );
  assert.equal(await children('root').isVisible(), false, 'Reordering does not reset Agent expansion');
  assert.match(
    await activeOption().innerText(),
    /实现侧栏/,
    'Default command selection follows ID even before any keyboard or pointer selection',
  );
  assert.equal(
    await selectedOption.evaluate((node) => node.isConnected && node.hasAttribute('data-highlighted')),
    true,
  );
  assert.equal(await search.inputValue(), '切换会话');
  assert.equal(await search.evaluate((node) => node === document.activeElement), true);
  await search.press('Enter');
  await selected('root');
  await page.locator('#show-commands').click();
  await search.fill('切换会话');
  await search.press('ArrowDown');
  assert.match(await activeOption().innerText(), /实现侧栏/);
  await search.press('ArrowUp');
  assert.match(await activeOption().innerText(), /独立会话/);
  await search.press('Enter');
  await selected('other');
  await row('root').click();
  await selected('root');
  await openSettings(page, '归档会话');
  assert.deepEqual(
    await page.locator('.archived-session').evaluateAll((nodes) => nodes.map((node) => node.dataset.session)),
    ['archived-active', 'archived-newer'],
    'Archived history uses the same recent-activity order',
  );
  await page.locator('#close-settings').click();
  await page.reload();
  await waitForApp(page);
  await selected('root');
  assert.deepEqual(
    await rootOrder(),
    ['other', 'root'],
    'Reload reconstructs ordering from snapshot timestamps',
  );
  await row('root').click();
  await selected('root');
  assert.equal(
    await children('root').isVisible(),
    false,
    'Clicking the session title does not expand Agents',
  );
  const before = navigations;
  await toggle('root').click();
  await row('child').waitFor();
  assert.deepEqual(
    await children('root')
      .locator(':scope > .session-node > .row-menu-anchor .session-row')
      .evaluateAll((nodes) => nodes.map((node) => node.dataset.session)),
    ['child', 'sibling'],
    'Child Agents use activity order with stable ID ties',
  );
  const child = sessions.find((session) => session.id === 'child');
  child.updated_at = '2026-10-22T00:00:00.000000000Z';
  child.title = '活动更新';
  for (const socket of sockets)
    socket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'event',
        params: { subscription_id: projectSubscription, event: { kind: 'session', view: child } },
      }),
    );
  await page.waitForFunction(
    () =>
      document.querySelector('[data-sidebar-projects] .project-group .session-row[data-session="child"]')
        ?.title === '活动更新',
  );
  assert.deepEqual(
    await children('root')
      .locator(':scope > .session-node > .row-menu-anchor .session-row')
      .evaluateAll((nodes) => nodes.map((node) => node.dataset.session)),
    ['child', 'sibling'],
    'Activity updates use the shared child activity order',
  );
  assert.deepEqual(await rootOrder(), ['other', 'root'], 'Child activity does not promote its root');
  assert.equal(navigations, before, 'Expansion never switches the active session');
  assert.equal(await row('grandchild').isVisible(), false, 'Nested Agents remain collapsed');
  await row('other').click();
  await selected('other');
  await page.reload();
  await waitForApp(page);
  await selected('other');
  assert.equal(
    await toggle('root').getAttribute('aria-expanded'),
    'true',
    'A manually expanded Agent tree survives reload when an unrelated session is selected',
  );
  assert.equal(await row('child').isVisible(), true);
  await toggle('root').click();
  assert.equal(await toggle('root').getAttribute('aria-expanded'), 'false');
  await page.reload();
  await waitForApp(page);
  await selected('other');
  assert.equal(
    await toggle('root').getAttribute('aria-expanded'),
    'false',
    'A manually collapsed Agent tree survives reload when an unrelated session is selected',
  );
  assert.equal(await row('child').isVisible(), false);
  await toggle('root').click();
  await row('child').click();
  await selected('child');
  assert.equal(await toggle('root').getAttribute('aria-expanded'), 'true');
  assert.equal(
    await toggle('child').getAttribute('aria-expanded'),
    'false',
    'Selecting an Agent does not expand its children',
  );
  await toggle('child').focus();
  await page.keyboard.press('Space');
  await row('grandchild').waitFor();
  const grandchildNode = await row('grandchild').elementHandle();
  await toggle('root').click();
  assert.equal(await row('grandchild').isVisible(), false);
  assert.equal(
    await grandchildNode.evaluate((node) => node.isConnected),
    true,
    'Collapsing an ancestor retains mounted descendants',
  );
  await toggle('root').click();
  assert.equal(await toggle('child').getAttribute('aria-expanded'), 'true');
  assert.equal(
    await grandchildNode.evaluate(
      (node) =>
        node ===
        document.querySelector(
          '[data-sidebar-projects] .project-group .session-row[data-session="grandchild"]',
        ),
    ),
    true,
    'Reopening an ancestor preserves nested expansion and row identity',
  );
  await toggle('child').hover();
  const controls = await page.evaluate(() =>
    ['.new-session', '.agent-expand'].flatMap((selector) =>
      [...document.querySelectorAll(`[data-sidebar-projects] .project-group ${selector}`)].map((node) => {
        const box = node.getBoundingClientRect(),
          icon = node.querySelector('svg'),
          style = getComputedStyle(node);
        return {
          selector,
          width: box.width,
          height: box.height,
          padding: style.padding,
          icon: icon.getBoundingClientRect().width,
          stroke: getComputedStyle(icon).strokeWidth,
        };
      }),
    ),
  );
  assert.equal(controls.length, 3);
  assert.deepEqual(
    controls[1],
    { ...controls[0], selector: '.agent-expand' },
    'Root Agent expand matches the project plus button',
  );
  assert.deepEqual(
    controls[2],
    { ...controls[0], selector: '.agent-expand' },
    'Nested Agent expand matches the project plus button',
  );
  assert.equal(
    await toggle('child').evaluate((node) => getComputedStyle(node).backgroundColor),
    'rgba(0, 0, 0, 0)',
    'Agent expand hover does not paint a button box',
  );
  await row('grandchild').click();
  await selected('grandchild');
  await toggle('root').click();
  await row('sibling').dispatchEvent('click');
  await selected('sibling');
  assert.equal(
    await row('sibling').isVisible(),
    true,
    'Changing selection within a collapsed tree reveals its path',
  );
  await row('grandchild').click();
  await selected('grandchild');

  await row('grandchild').focus();
  await toggle('root').dispatchEvent('click');
  assert.equal(await row('grandchild').isVisible(), false);
  assert.equal(
    await toggle('root').evaluate((node) => node === document.activeElement),
    true,
    'Collapsing an Agent moves focus out of its hidden descendants',
  );
  await toggle('root').click();
  await row('grandchild').focus();
  await projectLabel.dispatchEvent('click');
  assert.equal(
    await page.locator('[data-sidebar-projects] .project-group .session-list').first().first().isVisible(),
    false,
  );
  assert.equal(
    await projectLabel.evaluate((node) => node === document.activeElement),
    true,
    'Collapsing a project moves focus out of its hidden sessions',
  );
  await projectLabel.click();
  await toggle('child').click();
  await toggle('root').click();
  await page.reload();
  await waitForApp(page);
  await selected('grandchild');
  assert.equal(
    await toggle('root').getAttribute('aria-expanded'),
    'true',
    'Reload reveals the selected Agent ancestry',
  );
  assert.equal(await toggle('child').getAttribute('aria-expanded'), 'true');
  await toggle('root').click();
  const late = makeSession('late', project.id, {
    parent_id: 'root',
    root_id: 'root',
    name: 'echo',
    title: '新增子任务',
  });
  sessions.push(late);
  for (const socket of sockets)
    socket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'event',
        params: { subscription_id: projectSubscription, event: { kind: 'session', view: late } },
      }),
    );
  await toggle('root').hover();
  await page.getByRole('tooltip').getByText('展开子 Agent（3）', { exact: true }).waitFor();
  await page.mouse.move(10, 10);
  assert.equal(
    await toggle('root').getAttribute('aria-expanded'),
    'false',
    'Live status changes preserve deliberate collapse',
  );
  await toggle('root').click();
  await row('late').waitFor();
  await mkdir(new URL('../tmp/ui-review/', import.meta.url), { recursive: true });
  await page.screenshot({
    path: new URL('../tmp/ui-review/sidebar-agents-desktop.png', import.meta.url).pathname,
  });
  await toggle('root').click();
  await page.setViewportSize({ width: 375, height: 812 });
  await page.locator('#toggle-projects').click();
  await page.locator('.drawer-projects').waitFor();
  await checkPlusButtons();
  const mobile = await toggle('root').boundingBox();
  assert.ok(mobile.width >= 44 && mobile.height >= 44);
  const mobileBefore = navigations;
  await toggle('root').click();
  await row('child').waitFor();
  assert.equal(navigations, mobileBefore);
  assert.equal(
    await page.locator('.drawer-projects').isVisible(),
    true,
    'Expanding Agents keeps the mobile drawer open',
  );
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
  await page.screenshot({
    path: new URL('../tmp/ui-review/sidebar-agents-mobile.png', import.meta.url).pathname,
  });
  await row('root').click();
  await selected('root');
  await checkLongCommandList();
  await checkProjectOrder();
  assert.deepEqual(errors, []);
  console.log(
    'Compact borderless sidebar, consistent plus buttons, explicit nested Agent expansion, selection/reload/live updates, keyboard, long command-list visibility and mobile targets pass',
  );
} finally {
  await browser.close();
}
