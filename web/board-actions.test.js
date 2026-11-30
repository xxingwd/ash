import assert from 'node:assert/strict';
import { mkdir, mkdtemp } from 'node:fs/promises';
import { join } from 'node:path';
import { chromium } from 'playwright';
import { rpcCall, waitForApp, waitForRecoveryValue } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const api = process.env.ASH_WEB_API_URL || base;
const directory = process.env.ASH_WEB_TEST_PROJECT;
assert.ok(directory?.startsWith('/tmp/ash-browser-'), 'Use an isolated browser fixture');
const path = await mkdtemp(join(directory, 'board-actions-'));
const artifacts = new URL('../tmp/ui-review/', import.meta.url);
await mkdir(artifacts, { recursive: true });
const project = await rpcCall(api, 'project/create', { directory: path, name: '看板操作' });
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [],
  calls = [];
let pauseCreation;
page.on('pageerror', (error) => errors.push(error.message));
await page.routeWebSocket('**/rpc', (route) => {
  const server = route.connectToServer();
  route.onMessage(async (raw) => {
    const call = JSON.parse(String(raw));
    calls.push(call);
    if (call.method === 'session/start' && pauseCreation) {
      const pause = pauseCreation;
      pauseCreation = undefined;
      pause.started.resolve();
      await pause.release.promise;
    }
    server.send(raw);
  });
});
const cards = page.locator(`[data-board-project="${project.id}"]`);
const group = page.locator('.board-scroll .session-group').filter({ has: cards });
const heading = group.locator('.session-group-heading');
const add = group.getByRole('button', { name: '在 看板操作 中新建会话', exact: true });
const card = (id) => cards.locator(`.agent-card[data-session="${id}"]`);
const read = (id) => rpcCall(api, 'session/read', { session_id: id });
const subscriptions = () => calls.filter((call) => call.method === 'subscription/subscribe').length;
async function send(text) {
  const input = page.locator('#message-input-preview');
  const node = await input.elementHandle();
  await input.fill(text);
  await input.press('Enter');
  await page.locator('.right-rail').getByText(`Fixture reply: ${text} 😀`, { exact: true }).waitFor();
  await page.locator('[data-pane="preview"] .message-result').getByText('Worked', { exact: true }).waitFor();
  await page.waitForURL('**/board/sessions/*');
  assert.ok(await node.evaluate((node) => node.isConnected), 'Creation retains the draft input node');
  assert.ok(await page.locator('.board-list').isVisible(), 'Sending stays on the board');
  return page.locator('.conversation-pane[data-pane="preview"]').getAttribute('data-session');
}
async function board() {
  await page.getByRole('link', { name: '看板', exact: true }).click();
  await heading.waitFor();
}
async function openMenu(target) {
  await target.scrollIntoViewIfNeeded();
  // A board scroll dismisses menus; deliver the scroll before opening one.
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  await target.click({ button: 'right' });
}
try {
  await page.goto(`${base}/board`);
  await waitForApp(page);
  await heading.waitFor();
  assert.equal(
    await cards.locator('.agent-card').count(),
    0,
    'An empty project retains its new-session entry',
  );
  await heading.hover();
  await add.click();
  await page.waitForURL(`**/board/projects/${project.id}`);
  const previewInput = page.locator('#message-input-preview');
  await previewInput.fill('共享项目草稿');
  await page.getByRole('link', { name: '项目', exact: true }).click();
  const sidebarProject = page
    .locator('.project-group')
    .filter({ has: page.locator(`[data-project-label="${path}"]`) });
  await sidebarProject.getByRole('button', { name: '折叠 看板操作', exact: true }).hover();
  await sidebarProject.getByRole('button', { name: '在 看板操作 中新建会话', exact: true }).click();
  await page.waitForURL(`**/projects/${project.id}`);
  assert.equal(await page.locator('#message-input').inputValue(), '共享项目草稿');
  await page.locator('#message-input').fill('从会话列表编辑的草稿');
  await board();
  assert.equal(await previewInput.inputValue(), '从会话列表编辑的草稿');
  // Save and restore use the existing draft storage, not a board-specific copy.
  await page.locator('#message-input-preview').blur();
  await page.evaluate(() => window.dispatchEvent(new Event('pagehide')));
  await waitForRecoveryValue(
    page,
    `ash.input.${project.id}/`,
    (value) => value?.text === '从会话列表编辑的草稿',
  );
  await page.reload();
  await waitForApp(page);
  await page.waitForFunction(
    () => document.querySelector('#message-input-preview')?.value === '从会话列表编辑的草稿',
  );
  assert.equal(await previewInput.inputValue(), '从会话列表编辑的草稿');
  assert.equal(
    calls.filter((call) => ['session/create', 'session/start'].includes(call.method)).length,
    0,
    'New-session navigation only opens a draft',
  );
  const first = await send('board first');
  await heading.waitFor();
  await openMenu(heading);
  assert.deepEqual(
    (await page.getByRole('menuitem').allTextContents()).map((text) => text.trim()),
    ['新建会话', '上移项目', '下移项目', '复制项目路径', '移出项目列表'],
  );
  await page.getByRole('menuitem', { name: '新建会话', exact: true }).click();
  await page.waitForURL(`**/board/projects/${project.id}`);
  const second = await send('board second');
  assert.notEqual(first, second);
  console.log('PASS empty board projects support new sessions from the + button and project menu');

  // Completing a slow creation must not steal the pane back after a card switch.
  await heading.hover();
  await add.click();
  await page.waitForURL(`**/board/projects/${project.id}`);
  const pause = { started: Promise.withResolvers(), release: Promise.withResolvers() };
  pauseCreation = pause;
  await previewInput.fill('board background');
  await previewInput.press('Enter');
  await pause.started.promise;
  await card(first).click();
  await previewInput.fill('Keep the selected session draft');
  const retainedInput = await previewInput.elementHandle();
  const retainedUrl = page.url();
  pause.release.resolve();
  await cards.getByText('Fixture reply: board background 😀', { exact: true }).waitFor();
  assert.equal(page.url(), retainedUrl, 'Background creation does not navigate the selected pane');
  assert.equal(await previewInput.inputValue(), 'Keep the selected session draft');
  assert.ok(await retainedInput.evaluate((node) => node.isConnected));
  console.log('PASS slow creation completes in the background without retargeting the preview');

  await board();
  await card(first).click();
  const input = page.locator('#message-input-preview');
  await input.fill('保留看板预览草稿');
  const inputNode = await input.elementHandle();
  const paragraph = await page.locator('.right-rail .markdown p').first().elementHandle();
  const original = await card(first).elementHandle();
  const retainedSubscriptions = subscriptions();
  const previewUrl = page.url();
  await card(second).locator('.agent-card-title').focus();
  await page.keyboard.press('Shift+F10');
  assert.deepEqual(
    (await page.getByRole('menuitem').allTextContents()).map((text) => text.trim()),
    ['重命名', '复制会话', '归档会话', '删除会话'],
  );
  await page.keyboard.press('Escape');
  await page.waitForFunction(
    (id) => document.activeElement?.closest('.agent-card')?.dataset.session === id,
    second,
  );
  await openMenu(card(second));
  await page.getByRole('menuitem', { name: '重命名', exact: true }).click();
  const rename = page.getByRole('dialog', { name: '重命名会话', exact: true });
  await rename.getByRole('textbox', { name: '会话名称', exact: true }).fill('看板重命名');
  await rename.getByRole('button', { name: '保存', exact: true }).click();
  await rename.waitFor({ state: 'hidden' });
  await card(second).getByText('看板重命名', { exact: true }).waitFor();
  assert.equal((await read(second)).sessions.find((session) => session.id === second).title, '看板重命名');

  await openMenu(card(second));
  await page.getByRole('menuitem', { name: '删除会话', exact: true }).click();
  const confirmation = page.getByRole('alertdialog', { name: '永久删除会话', exact: true });
  await confirmation.getByRole('button', { name: '取消', exact: true }).click();
  await confirmation.waitFor({ state: 'hidden' });
  assert.ok(await card(second).isVisible(), 'Cancelling deletion retains the target');
  await openMenu(card(second));
  await page.getByRole('menuitem', { name: '删除会话', exact: true }).click();
  await confirmation.getByRole('button', { name: '永久删除', exact: true }).click();
  await card(second).waitFor({ state: 'detached' });
  await assert.rejects(read(second), /not found/);
  assert.ok(await original.evaluate((node) => node.isConnected));
  assert.ok(await inputNode.evaluate((node) => node.isConnected));
  assert.ok(await paragraph.evaluate((node) => node.isConnected));
  assert.equal(page.url(), previewUrl, 'Right-click operations do not select their target');
  assert.equal(await input.inputValue(), '保留看板预览草稿');
  assert.equal(
    subscriptions(),
    retainedSubscriptions,
    'Other-session operations do not resubscribe the preview',
  );
  console.log(
    'PASS card menus support keyboard access, rename and confirmed deletion without replacing unrelated preview nodes',
  );

  const recentCard = page.locator(`[data-board-recent] .agent-card[data-session="${first}"]`);
  await openMenu(recentCard);
  await page.getByRole('menuitem', { name: '复制会话', exact: true }).click();
  await page.waitForURL((url) => url.pathname.startsWith('/sessions/') && !url.pathname.endsWith(first));
  const copy = await page.locator('.session-row.selected').first().getAttribute('data-session');
  const copied = await read(copy);
  assert.equal(copied.sessions.find((session) => session.id === copy).origin.session_id, first);
  const source = await read(first);
  const visibleText = (snapshot) =>
    snapshot.items
      .filter((item) => item.body.kind === 'message')
      .flatMap((item) => item.body.content.filter((part) => part.kind === 'text').map((part) => part.text));
  assert.ok(source.turns.length > 0, 'The original has history to copy');
  assert.equal(copied.turns.length, source.turns.length, 'Copy retains the selected Turn history');
  assert.ok(visibleText(source).includes('board first'), 'Original input is present in the history');
  assert.ok(visibleText(source).includes('Fixture reply: board first 😀'), 'Original reply is present');
  assert.deepEqual(visibleText(copied), visibleText(source), 'Copy preserves visible input and reply text');
  await board();
  await page.locator('#message-input-preview').waitFor();
  await openMenu(card(copy));
  await page.getByRole('menuitem', { name: '归档会话', exact: true }).click();
  await card(copy).waitFor({ state: 'detached' });
  assert.equal((await read(copy)).sessions.find((session) => session.id === copy).archived, true);
  assert.ok(await card(first).isVisible());
  console.log('PASS recent cards copy real sessions and project cards archive only the target');

  for (const width of [1440, 375, 320, 812]) {
    await page.setViewportSize({ width, height: width === 1440 ? 960 : 812 });
    await page.emulateMedia({ reducedMotion: 'reduce' });
    for (const theme of ['light', 'dark']) {
      await page.evaluate(
        (theme) => window.dispatchEvent(new CustomEvent('ash-set-theme', { detail: theme })),
        theme,
      );
      await page.keyboard.press('Tab');
      await heading.focus();
      await page.waitForFunction((theme) => document.documentElement.dataset.theme === theme, theme);
      const button = await add.boundingBox();
      if (width <= 1050) assert.ok(button.width >= 44 && button.height >= 44);
      assert.equal(await add.evaluate((node) => getComputedStyle(node).opacity), '1');
      await heading.press('Shift+F10');
      const menu = page.getByRole('menu', { name: '项目操作', exact: true });
      await menu.waitFor();
      const bounds = await menu.boundingBox();
      assert.ok(bounds.x >= 0 && bounds.x + bounds.width <= width);
      if ([1440, 375].includes(width))
        await page.screenshot({
          path: new URL(`board-actions-${width}-${theme}.png`, artifacts).pathname,
        });
      await page.keyboard.press('Escape');
      await page.waitForFunction(() => document.documentElement.scrollWidth <= window.innerWidth);
    }
  }
  assert.deepEqual(errors, []);
  console.log(
    'PASS project actions fit desktop/narrow light/dark layouts with touch-sized new-session buttons',
  );
} catch (error) {
  await page.screenshot({ path: new URL('board-draft-failure.png', artifacts).pathname });
  throw error;
} finally {
  await browser.close();
  await rpcCall(api, 'project/remove', { project_id: project.id });
}
