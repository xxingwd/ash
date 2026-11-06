import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeSession, makeMessage, makeBranch, textPart, mockRpc, waitForApp } from './test-helpers.js';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (e) => errors.push(e.message));
const project = { id: 'p', directory: '/fixture/overview', name: '排序项目', archived: false };
const sessions = Array.from({ length: 12 }, (_, n) =>
  makeSession(`s${n}`, project.id, {
    title: `任务 ${n}`,
    updated_at: `2026-10-${String(20 - Math.floor(n / 2)).padStart(2, '0')}T00:00:0${n % 2}.000000000Z`,
    current_step: textPart(`step${n}`, '短预览'),
  }),
);
let serial = 0,
  projectSubscription;
const sockets = await mockRpc(page, (call) => {
  if (call.method === 'initialize') return { protocol_version: 10, instance_id: 'fixture-instance' };
  if (call.method === 'model/list') return { current: '', choices: [] };
  if (call.method === 'subscription/unsubscribe') return null;
  if (call.method === 'subscription/subscribe') {
    const scope = call.params.scope,
      id = String(++serial);
    if (scope.kind === 'project') projectSubscription = id;
    const sessionId = scope.kind === 'session' ? scope.session_id : null;
    const message =
      sessionId && makeMessage(`${sessionId}-output`, sessionId, [textPart(`${sessionId}-text`, '保留正文')]);
    return {
      subscription_id: id,
      snapshot: {
        scope,
        projects: scope.kind === 'projects' ? [project] : [],
        sessions: scope.kind === 'projects' ? [] : sessions,
        messages: message ? [message] : [],
        branches: message ? [makeBranch(sessionId, message.id)] : [],
      },
    };
  }
  throw new Error(`Unexpected RPC ${call.method}`);
});
async function update(index, patch) {
  sessions[index] = { ...sessions[index], ...patch, revision: String(Number(sessions[index].revision) + 1) };
  for (const socket of sockets)
    socket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'event',
        params: { subscription_id: projectSubscription, event: { kind: 'session', view: sessions[index] } },
      }),
    );
}
const projectCards = page.locator('[data-board-project="p"]');
const card = (id) => projectCards.locator(`.agent-card[data-session="${id}"]`);
const sidebar = page.locator('[data-sidebar-projects] .project-group .session-list');
const order = (host) =>
  host
    .locator(':scope > .row-menu-anchor > [data-session], :scope > .session-node .session-row')
    .evaluateAll((nodes) => nodes.map((n) => n.dataset.session));
try {
  await page.goto(`${process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5198'}/board`);
  await waitForApp(page);
  assert.equal(await projectCards.locator('.agent-card').count(), 8);
  assert.equal(await page.locator('[data-board-recent] .agent-card').count(), 8);
  assert.equal(await page.locator('.recent-sessions > .session-node').count(), 8);
  const boardRecent = page.locator('main .session-group').first();
  const boardProject = projectCards.locator('..').locator('..');
  const sidebarRecent = page.locator('#project-list > .session-group').nth(0);
  const sidebarProjects = page.locator('#project-list > .session-group').nth(1);
  const sidebarProject = page.locator('[data-sidebar-projects] .project-group');
  const mainTitle = await boardRecent.locator('.session-group-heading').elementHandle();
  const row = await sidebarProject.locator('.session-row').first().elementHandle();
  for (const [group, items] of [
    [boardRecent, boardRecent.locator('.agent-card')],
    [boardProject, projectCards.locator('.agent-card')],
    [sidebarRecent, sidebarRecent.locator('.session-row')],
    [sidebarProject, sidebarProject.locator('.session-row')],
  ]) {
    assert.equal(await items.count(), 8);
    await group.getByRole('button', { name: '更多会话', exact: true }).click();
    assert.equal(await items.count(), 12);
    const trigger = group.locator(
      ':scope > .session-group-heading, :scope > .row-menu-anchor .project-label, :scope > .row-menu-anchor .board-project-heading > .session-group-heading',
    );
    await trigger.click();
    assert.equal(await trigger.getAttribute('aria-expanded'), 'false');
    assert.ok(await trigger.evaluate((node) => node === document.activeElement));
    await trigger.click();
    assert.equal(await items.count(), 8, 'Reopening resets this group to its initial range');
    assert.ok(await group.getByRole('button', { name: '更多会话', exact: true }).isVisible());
  }
  assert.ok(await mainTitle.evaluate((node) => node.isConnected));
  assert.ok(await row.evaluate((node) => node.isConnected), 'Resetting extra rows preserves retained rows');
  assert.equal(
    await sidebarRecent.locator('.project-group').count(),
    0,
    'Recent sessions stay global and flat',
  );
  assert.equal(
    await page.locator('#project-list .recent-project, #project-list .session-counts:not(:empty)').count(),
    0,
  );
  await sidebarProject.getByRole('button', { name: '更多会话', exact: true }).click();
  await sidebarProjects.getByRole('button', { name: '折叠项目', exact: true }).click();
  assert.equal(await sidebarProject.isVisible(), false);
  assert.equal(await sidebarRecent.locator('.recent-sessions').isVisible(), true);
  await sidebarProjects.getByRole('button', { name: '展开项目', exact: true }).click();
  assert.equal(
    await sidebarProject.locator('.session-row').count(),
    8,
    'Collapsing all projects resets expanded ranges',
  );
  await page.mouse.move(400, 20);
  const peerGeometry = await page.locator('#project-list').evaluate((host) => {
    const [recent, project] = host.querySelectorAll(':scope > .session-group');
    return {
      sameParent: recent.parentElement === project.parentElement,
      headers: [
        recent.querySelector('.session-group-heading'),
        project.querySelector('.session-group-heading'),
      ].map((node) => {
        const style = getComputedStyle(node),
          box = node.getBoundingClientRect();
        return {
          x: box.x,
          height: box.height,
          font: style.fontSize,
          color: style.color,
          padding: style.padding,
        };
      }),
    };
  });
  assert.ok(peerGeometry.sameParent, 'Recent and project groups are siblings');
  assert.deepEqual(
    peerGeometry.headers[0],
    peerGeometry.headers[1],
    'Recent and project headings share their geometry and typography',
  );
  assert.equal((await card('s0').boundingBox()).height, 216);
  await boardProject.getByRole('button', { name: '更多会话', exact: true }).click();
  await sidebarProject.getByRole('button', { name: '更多会话', exact: true }).click();
  const idleBoardOrder = await order(projectCards);
  const idleSidebarOrder = await order(sidebar);
  await page.getByRole('button', { name: '折叠排序项目', exact: true }).click();
  assert.equal(await projectCards.isVisible(), false);
  await update(11, { active_message_id: 'run11' });
  await page
    .getByRole('button', { name: '展开排序项目', exact: true })
    .getByText('运行 1', { exact: true })
    .waitFor();
  assert.equal(await projectCards.isVisible(), false, 'Updates do not reopen collapsed projects');
  await page.getByRole('button', { name: '展开排序项目', exact: true }).click();
  await boardProject.getByRole('button', { name: '更多会话', exact: true }).click();
  await update(11, {
    active_message_id: null,
    last_result: { kind: 'stopped', reason: 'end_turn' },
  });
  await card('s11').getByText('未读', { exact: true }).waitFor();
  const sidebarStatus = (id) => sidebar.locator(`.session-row[data-session="${id}"]`);
  assert.equal(await sidebarStatus('s11').locator('.session-state.unread').count(), 1);
  assert.equal(await sidebarStatus('s11').locator('.session-state.loading').count(), 0);
  await update(11, { active_message_id: 'unread-and-running' });
  await sidebarStatus('s11').locator('.session-state.loading').waitFor();
  assert.equal(
    await sidebarStatus('s11').locator('.session-state.unread').count(),
    1,
    'Running does not clear a previous unread result',
  );
  await update(11, { active_message_id: null });
  await sidebarStatus('s11').locator('.session-state.loading').waitFor({ state: 'detached' });
  assert.deepEqual(await order(projectCards), idleBoardOrder, 'Completion retains submission ordering');
  assert.deepEqual(await order(sidebar), idleSidebarOrder, 'Unread results do not gain priority');
  const title = card('s10').locator('.agent-card-title');
  await title.focus();
  const titleNode = await title.elementHandle();
  await update(10, { active_message_id: 'run10' });
  await card('s10').getByText('运行中', { exact: true }).waitFor();
  assert.ok(
    await titleNode.evaluate((n) => n.isConnected && n === document.activeElement),
    'Reordering retains the focused card',
  );
  assert.equal(await projectCards.locator('.agent-card').first().getAttribute('data-session'), 's10');
  assert.equal(await card('s10').locator('.card-unread').count(), 0, 'Starting execution is not unread');
  assert.equal(await sidebarStatus('s10').locator('.session-state.loading').count(), 1);
  assert.equal(await sidebarStatus('s10').locator('.session-state.unread').count(), 0);
  const boardOrder = await order(projectCards);
  const sidebarOrder = await order(sidebar);
  await card('s11').locator('.agent-card-title').click();
  await page.locator('#message-input-preview').fill('保留草稿');
  await card('s11').locator('.card-unread').waitFor({ state: 'detached' });
  assert.deepEqual(await order(projectCards), boardOrder, 'Reading a result does not reorder board cards');
  assert.deepEqual(await order(sidebar), sidebarOrder, 'Reading a result does not reorder sidebar rows');
  const input = await page.locator('#message-input-preview').elementHandle();
  const text = card('s10').locator('.agent-step-preview');
  await text.evaluate((node) => {
    const selection = window.getSelection();
    selection.setBaseAndExtent(node.firstChild, 0, node.firstChild, 2);
    window.savedOverviewAnchor = selection.anchorNode;
  });
  await update(9, { updated_at: '2026-11-03T00:00:00.000000000Z' });
  await update(9, { active_message_id: 'run9' });
  await card('s9').getByText('运行中', { exact: true }).waitFor();
  assert.equal(await page.evaluate(() => window.getSelection().toString()), '短预');
  assert.ok(await page.evaluate(() => window.getSelection().anchorNode === window.savedOverviewAnchor));
  await page.evaluate(() => window.getSelection().removeAllRanges());
  await page.getByRole('tab', { name: '信息', exact: true }).click();
  await update(11, { active_message_id: 'again' });
  await update(11, {
    active_message_id: null,
    last_result: { kind: 'failed', error: 'fixture' },
  });
  await card('s11').locator('.card-unread').waitFor();
  await page.getByRole('tab', { name: '会话', exact: true }).last().click();
  await card('s11').locator('.card-unread').waitFor({ state: 'detached' });
  assert.ok(await input.evaluate((n) => n.isConnected));
  assert.equal(await page.locator('#message-input-preview').inputValue(), '保留草稿');
  // Resetting a group's range keeps the selected preview and its draft.
  await boardRecent.getByRole('button', { name: '折叠最近', exact: true }).click();
  await boardRecent.getByRole('button', { name: '展开最近', exact: true }).click();
  assert.equal(await page.locator('[data-board-recent] .agent-card[data-session="s11"]').count(), 1);
  assert.equal(await page.locator('#message-input-preview').inputValue(), '保留草稿');
  const recent = page.locator('main .session-group').first();
  await recent.getByRole('button', { name: '折叠最近', exact: true }).click();
  assert.equal(await page.locator('[data-board-recent]').isVisible(), false);
  assert.equal(
    await page.locator('.recent-sessions').isVisible(),
    true,
    'Collapse preferences are independent per surface',
  );
  await recent.getByRole('button', { name: '展开最近', exact: true }).click();
  const filter = page.getByRole('button', { name: /^项目筛选/ });
  await page.locator('[data-sidebar-projects] .project-group .project-label').click();
  assert.equal(await filter.innerText(), '全部项目', 'Project collapse does not change board filters');
  await page.getByRole('button', { name: '折叠排序项目', exact: true }).click();
  await page.reload();
  await waitForApp(page);
  assert.equal(await projectCards.isVisible(), false, 'Board project collapse survives remount');
  assert.equal(
    await page.locator('[data-sidebar-projects] .project-group > .session-list').isVisible(),
    false,
    'Sidebar collapse has its own saved state',
  );
  assert.equal(await page.locator('[data-board-recent]').isVisible(), true);
  assert.equal(
    await page.locator('.card-unread').count(),
    0,
    'Reload does not invent unread results from a snapshot',
  );
  await sidebarProjects.getByRole('button', { name: '折叠项目', exact: true }).click();
  await page.reload();
  await waitForApp(page);
  assert.equal(await sidebarProjects.getByRole('button', { name: '展开项目', exact: true }).count(), 1);
  assert.equal(await sidebarRecent.locator('.recent-sessions').isVisible(), true);
  assert.equal(
    await page.locator('[data-sidebar-projects]').isVisible(),
    false,
    'Only the projects section stays collapsed after reload',
  );
  assert.deepEqual(errors, []);
  console.log(
    'PASS shared priority, recent windows, project collapse, visible-preview unread and draft/focus continuity',
  );
} finally {
  await browser.close();
}
