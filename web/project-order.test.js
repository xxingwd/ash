import assert from 'node:assert/strict';
import { mkdtemp, mkdir, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { chromium } from 'playwright';
import { rpcCall, waitForApp } from './test-helpers.js';

// Use an isolated browser_fixture backend: this suite registers and archives real projects.
const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const directory = await mkdtemp(join(tmpdir(), 'ash-project-order-'));
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
const projects = [];
const errors = [];
context.on('page', (page) => page.on('pageerror', (error) => errors.push(error.message)));
try {
  for (const name of ['zulu', 'alpha', 'middle']) {
    const path = join(directory, name);
    await mkdir(path);
    projects.push(await rpcCall(base, 'project/create', { directory: path, name }));
  }
  const ids = projects.map((project) => project.id);
  const savedOrder = async () =>
    (await rpcCall(base, 'project/list', {})).filter((project) => ids.includes(project.id)).map((p) => p.id);
  assert.deepEqual(await savedOrder(), ids, 'New projects follow creation order, not directory order');
  const page = await context.newPage();
  let rejectReorder = false;
  await page.routeWebSocket('**/rpc', (route) => {
    const server = route.connectToServer();
    route.onMessage((raw) => {
      const request = JSON.parse(String(raw));
      if (rejectReorder && request.method === 'project/reorder') {
        rejectReorder = false;
        route.send(
          JSON.stringify({
            jsonrpc: '2.0',
            id: request.id,
            error: {
              code: -32000,
              message: 'Fixture reorder denied',
              data: { kind: 'Conflict' },
            },
          }),
        );
      } else server.send(raw);
    });
  });
  const peer = await context.newPage();
  await Promise.all(
    [page, peer].map(async (current) => {
      await current.goto(`${base}/projects/${ids[1]}`);
      await waitForApp(current);
    }),
  );
  const uiOrder = (current) =>
    current.locator('[data-sidebar-projects] .project-group').evaluateAll(
      (nodes, paths) =>
        nodes.map((node) => node.dataset.projectDirectory).filter((path) => paths.includes(path)),
      projects.map((p) => p.directory),
    );
  const expectedPaths = projects.map((p) => p.directory);
  assert.deepEqual(await uiOrder(page), expectedPaths);
  assert.deepEqual(await uiOrder(peer), expectedPaths);
  await page.locator('#message-input').fill('排序不改变当前项目草稿');
  const heading = page.locator(`[data-project-label="${projects[2].directory}"]`);
  const group = await page.locator(`[data-project-directory="${projects[2].directory}"]`).elementHandle();
  await heading.focus();
  await page.keyboard.press('Shift+F10');
  await page.getByRole('menuitem', { name: '上移项目', exact: true }).click();
  const reordered = [ids[0], ids[2], ids[1]];
  await page.waitForFunction(async (expected) => {
    const { projectOrderBusy, ui } = await import('/src/store.ts');
    return (
      !projectOrderBusy() &&
      ui.projects
        .filter((p) => expected.includes(p.id))
        .map((p) => p.id)
        .join() === expected.join()
    );
  }, reordered);
  await page.waitForFunction(
    (paths) => {
      const order = [...document.querySelectorAll('[data-sidebar-projects] .project-group')]
        .map((node) => node.dataset.projectDirectory)
        .filter((path) => paths.includes(path));
      return order.join() === paths.join();
    },
    [expectedPaths[0], expectedPaths[2], expectedPaths[1]],
  );
  assert.deepEqual(await savedOrder(), reordered, 'The optimistic move is committed to SQLite');
  assert.deepEqual(await uiOrder(page), [expectedPaths[0], expectedPaths[2], expectedPaths[1]]);
  assert.equal(await page.locator('#message-input').inputValue(), '排序不改变当前项目草稿');
  assert.ok(await group.evaluate((node) => node.isConnected), 'Reordering preserves the original group');
  rejectReorder = true;
  await heading.focus();
  await page.keyboard.press('Shift+F10');
  await page.getByRole('menuitem', { name: '上移项目', exact: true }).click();
  await page.getByText('Fixture reorder denied', { exact: true }).waitFor();
  await page.waitForFunction(
    (paths) => {
      const order = [...document.querySelectorAll('[data-sidebar-projects] .project-group')]
        .map((node) => node.dataset.projectDirectory)
        .filter((path) => paths.includes(path));
      return order.join() === paths.join();
    },
    [expectedPaths[0], expectedPaths[2], expectedPaths[1]],
  );
  assert.deepEqual(await savedOrder(), reordered, 'A rejected reorder leaves persisted order unchanged');
  assert.ok(await group.evaluate((node) => node.isConnected), 'Rollback preserves the project group');
  assert.equal(await page.locator('#message-input').inputValue(), '排序不改变当前项目草稿');
  assert.deepEqual(await uiOrder(peer), expectedPaths, 'Another client does not follow sorting in real time');
  await peer.reload();
  await waitForApp(peer);
  assert.deepEqual(
    await uiOrder(peer),
    [expectedPaths[0], expectedPaths[2], expectedPaths[1]],
    'Refreshing reads the persisted order',
  );
  await rpcCall(base, 'project/remove', { project_id: ids[2] });
  const restored = await rpcCall(base, 'project/create', { directory: projects[2].directory, name: null });
  assert.equal(restored.id, ids[2]);
  assert.deepEqual(await savedOrder(), reordered, 'Reopening a hidden project keeps its saved position');
  await page.reload();
  await waitForApp(page);
  assert.deepEqual(await uiOrder(page), [expectedPaths[0], expectedPaths[2], expectedPaths[1]]);
  assert.equal(await page.locator('#message-input').inputValue(), '排序不改变当前项目草稿');
  assert.deepEqual(errors, []);
  console.log(
    'Creation order, local reorder, SQLite persistence, refresh-only peer update, restore and draft continuity pass',
  );
} finally {
  await browser.close();
  for (const project of projects) await rpcCall(base, 'project/remove', { project_id: project.id });
  await rm(directory, { recursive: true, force: true });
}
