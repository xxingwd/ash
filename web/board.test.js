import { mkdir } from 'node:fs/promises';
import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  makeBranch,
  makeMessage,
  makeSession,
  mockRpc,
  setChecked,
  textPart,
  waitForApp,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [],
  calls = [],
  resources = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = { id: 'board-project', directory: '/fixture/board', name: '看板回归', archived: false };
const sessions = [
  makeSession('root', project.id, { title: '根任务', created_at: '2026-10-16T00:00:00.000000000Z' }),
  makeSession('child', project.id, {
    parent_id: 'root',
    root_id: 'root',
    name: 'worker',
    created_at: '2026-10-16T00:00:01.000000000Z',
  }),
  ...['设计界面', '修复测试', '检查依赖', '整理文档'].map((title, index) =>
    makeSession(`task-${index}`, project.id, {
      title,
      created_at: `2026-10-16T00:00:0${index + 3}.000000000Z`,
      current_step: textPart(`step-${index}`, `正在${title}，保留当前执行步骤。`),
    }),
  ),
];
let serial = 0,
  projectSubscription;
await page.addInitScript((project) => {
  if (window !== window.top) return;
  localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: 'root' }));
}, project);
const sockets = await mockRpc(page, (call) => {
  calls.push(call);
  switch (call.method) {
    case 'initialize':
      return { protocol_version: 8, instance_id: 'fixture-instance' };
    case 'model/list':
      return { current: '', choices: [] };
    case 'subscription/unsubscribe':
      return null;
    case 'subscription/subscribe': {
      const scope = call.params.scope,
        id = String(++serial);
      if (scope.kind === 'project') projectSubscription = id;
      const sessionId = scope.kind === 'session' ? scope.session_id : null;
      const message =
        sessionId &&
        makeMessage(`${sessionId}-output`, sessionId, [
          textPart(`${sessionId}-text`, `保留 ${sessionId} 正文，文件：\`board-note.txt\``),
        ]);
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
    default:
      throw new Error(`Unexpected board RPC: ${call.method}`);
  }
});
async function update(index, changes) {
  sessions[index] = { ...sessions[index], ...changes };
  for (const socket of sockets)
    socket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'event',
        params: { subscription_id: projectSubscription, event: { kind: 'session', view: sessions[index] } },
      }),
    );
}
const retains = () => calls.filter((call) => call.method === 'subscription/subscribe').length;
try {
  await page.route('**/api/workspace/**', (route) => {
    const url = new URL(route.request().url());
    resources.push(url.pathname);
    const path = `${project.directory}/board-note.txt`;
    const diff =
      'diff --git a/board-note.txt b/board-note.txt\n--- a/board-note.txt\n+++ b/board-note.txt\n@@ -1 +1 @@\n-original\n+Board resource fixture\n';
    const responses = {
      '/api/workspace/tree': {
        path: project.directory,
        entries: [{ name: 'board-note.txt', path, directory: false, symlink: false }],
        truncated: false,
      },
      '/api/workspace/path': { path, directory: false },
      '/api/workspace/file': { path, text: 'Board resource fixture\n', image: null, binary: false },
      '/api/workspace/git': {
        root: project.directory,
        files: [{ path: 'board-note.txt', previous: null, index: ' ', worktree: 'M' }],
      },
      '/api/workspace/git/diff': { path, diff },
    };
    assert.ok(responses[url.pathname], `Unexpected board resource request: ${url.pathname}`);
    return route.fulfill({ json: responses[url.pathname] });
  });
  await page.route('https://board-resource.example.invalid/', (route) =>
    route.fulfill({ contentType: 'text/html', body: '<p>Card resource preview</p>' }),
  );
  await page.goto(`${process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092'}/sessions/root`);
  await waitForApp(page);
  await page.locator('#message-input').fill('正式会话草稿');
  await page.getByRole('link', { name: 'Agent 看板', exact: true }).click();
  const childToggle = page.getByRole('checkbox', { name: '显示子 Agent', exact: true });
  assert.equal(await childToggle.isChecked(), false, 'Child Agents are hidden by default');
  const childCard = page.locator('[data-board-project] .agent-card[data-session="child"]');
  assert.equal(await childCard.count(), 0);
  assert.equal(await page.locator('[data-board-project] .agent-card').count(), sessions.length - 1);
  await setChecked(childToggle, true);
  await page.waitForFunction(
    () => JSON.parse(localStorage.getItem('ash.board.filters')).showChildren === true,
  );
  await childCard.waitFor();
  await childToggle.press('Space');
  await childCard.waitFor({ state: 'detached' });
  assert.ok(await childToggle.evaluate((node) => node === document.activeElement));
  assert.equal(
    await page
      .locator('.board-child-toggle label > span')
      .evaluate((node) => getComputedStyle(node).outlineStyle),
    'solid',
    'The visible checkbox retains its keyboard focus indicator',
  );
  await childToggle.press('Space');
  await childCard.waitFor();
  const card = page.locator('[data-board-project] .agent-card[data-session="root"]');
  await card.waitFor();
  const cardTitle = card.locator('.agent-card-title');
  await cardTitle.focus();
  const original = await cardTitle.elementHandle();
  const grid = await page.locator('[data-board-project]').elementHandle();
  const navigation = await page.locator('.left-rail').elementHandle();
  const mainWidth = (await page.locator('main').boundingBox()).width;
  assert.equal(await page.locator('[data-board-project] .agent-card').count(), sessions.length);
  assert.equal(await page.locator('.right-rail').count(), 1);
  await page
    .getByRole('complementary', { name: '看板侧栏', exact: true })
    .getByText('选择 Agent 查看会话')
    .waitFor();
  assert.ok(
    await page
      .locator('[data-board-project] .agent-card')
      .evaluateAll((nodes) => new Set(nodes.map((node) => node.parentElement)).size === 1),
  );
  await update(0, { title: '更新后的根任务', revision: '2' });
  await card.getByText('更新后的根任务', { exact: true }).waitFor();
  assert.ok(await original.evaluate((node) => node.isConnected && node === document.activeElement));
  assert.ok(await grid.evaluate((node) => node.isConnected));
  for (const socket of sockets)
    socket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'event',
        params: {
          subscription_id: projectSubscription,
          event: { kind: 'project', project: { ...project, name: '新项目名称' } },
        },
      }),
    );
  await card.locator('.agent-card-context').getByText('新项目名称', { exact: true }).waitFor();
  assert.ok(await grid.evaluate((node) => node.isConnected));
  console.log('PASS board metadata updates preserve grid/card nodes and focused card');

  const projectFilter = page.getByRole('button', { name: /^项目筛选/ });
  assert.equal(await projectFilter.innerText(), '全部项目', 'The empty-valued option displays its label');
  await projectFilter.click();
  await page.getByRole('option', { name: '新项目名称', exact: true }).click();
  await page.waitForFunction(
    () => JSON.parse(localStorage.getItem('ash.board.filters')).projectId === 'board-project',
  );
  assert.equal(await page.locator('[data-board-project] .agent-card').count(), sessions.length);
  await projectFilter.press('Enter');
  await page.getByRole('listbox', { name: '项目筛选', exact: true }).waitFor();
  await page.keyboard.press('Home');
  await page.keyboard.press('Enter');
  await page.waitForFunction(() => JSON.parse(localStorage.getItem('ash.board.filters')).projectId === null);
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === '项目筛选');
  assert.equal(await projectFilter.innerText(), '全部项目', 'Resetting a filter retains its visible label');
  assert.ok(await original.evaluate((node) => node.isConnected));
  console.log('PASS library project select supports pointer/keyboard selection and restores trigger focus');

  await page.setViewportSize({ width: 1440, height: 375 });
  const boardScroll = page.locator('.board-scroll');
  const rootStep = page.locator('[data-board-recent] .agent-card[data-session="root"] .agent-step');
  await rootStep.hover();
  const beforeWheel = await boardScroll.evaluate((node) => node.scrollTop);
  await page.mouse.wheel(0, 160);
  await page.waitForFunction((top) => document.querySelector('.board-scroll').scrollTop > top, beforeWheel, {
    timeout: 3000,
  });
  await boardScroll.evaluate((node) => (node.scrollTop = 0));
  const shortCardHeight = (await card.boundingBox()).height;
  await update(0, {
    current_step: textPart(
      'scroll-output',
      Array.from({ length: 20 }, (_, index) => `行 ${index + 1}`).join('\n'),
    ),
  });
  await rootStep.getByText(/行 20/).waitFor();
  assert.equal((await card.boundingBox()).height, shortCardHeight, 'Long output keeps the card height fixed');
  assert.ok(
    await rootStep.evaluate((node) => {
      node.scrollTop = 100;
      const preview = node.querySelector('.agent-step-preview');
      return node.scrollTop === 0 && preview.scrollHeight > preview.clientHeight;
    }),
    'Long output stays a clipped preview without an inner scrollport',
  );
  assert.equal(
    await boardScroll.evaluate((node) => node.scrollTop),
    0,
    'Rendering long output does not move the board reading position',
  );
  await rootStep.hover();
  await page.mouse.wheel(0, 160);
  await page.waitForFunction(() => document.querySelector('.board-scroll').scrollTop > 0, null, {
    timeout: 3000,
  });
  await boardScroll.evaluate((node) => (node.scrollTop = 0));
  await update(0, { current_step: null });
  await page.setViewportSize({ width: 1440, height: 960 });
  console.log('PASS long output keeps card height fixed and wheel input scrolls the board');

  await page.locator('[data-board-project] .agent-card[data-session="child"] .agent-card-context').click();
  assert.equal(
    await page.locator('.right-rail').count(),
    1,
    'Preview replaces the right rail instead of adding a fourth column',
  );
  assert.equal(
    (await page.locator('main').boundingBox()).width,
    mainWidth,
    'Opening an Agent keeps the card area width',
  );
  assert.ok(
    await navigation.evaluate((node) => node.isConnected),
    'Changing layouts retains left navigation',
  );
  const separator = page.getByRole('separator', { name: '调整工作区侧栏宽度' });
  await separator.press('Home');
  assert.equal(await separator.getAttribute('aria-valuenow'), '360');
  await separator.press('Shift+ArrowLeft');
  assert.equal(await separator.getAttribute('aria-valuenow'), '400');
  await separator.press('Shift+ArrowRight');
  assert.equal(await separator.getAttribute('aria-valuenow'), '360');
  assert.equal(await page.evaluate(() => localStorage.getItem('ash:width:right')), '360');
  console.log('PASS board owns its right rail and reuses sidebar resizing');
  const input = page.locator('#message-input-preview');
  await input.waitFor();
  await input.fill('预览草稿');
  const inputNode = await input.elementHandle();
  const paragraph = await page.locator('#message-preview-child-output .markdown p').elementHandle();
  const previewSubscriptions = retains();
  const rootCard = await card.elementHandle();
  await setChecked(childToggle, false);
  await childCard.waitFor({ state: 'detached' });
  assert.ok(await rootCard.evaluate((node) => node.isConnected), 'Hiding children retains root cards');
  assert.ok(await inputNode.evaluate((node) => node.isConnected), 'The hidden child keeps its open preview');
  assert.ok(await paragraph.evaluate((node) => node.isConnected));
  assert.equal(await input.inputValue(), '预览草稿');
  await page.getByRole('textbox', { name: '搜索 Agent' }).fill('worker');
  await page.getByText('没有符合筛选的未归档 Agent。', { exact: true }).waitFor();
  assert.equal(
    await page.locator('[data-board-project] .agent-card').count(),
    0,
    'Search does not bypass the child filter',
  );
  assert.ok(await paragraph.evaluate((node) => node.isConnected), 'An empty result retains the preview');
  await setChecked(childToggle, true);
  await childCard.waitFor();
  assert.equal(
    await page.locator('[data-board-project] .agent-card').count(),
    1,
    'The child switch retains the search query',
  );
  await page.getByRole('textbox', { name: '搜索 Agent' }).fill('');
  await card.waitFor();
  assert.equal(await input.inputValue(), '预览草稿');
  assert.equal(retains(), previewSubscriptions, 'Filtering does not resubscribe the open preview');
  assert.equal(new URL(page.url()).pathname, '/board/sessions/child');
  console.log('PASS child filtering preserves the preview, draft, search and subscriptions');
  await page.getByRole('tab', { name: '信息', exact: true }).click();
  await page.locator('.right-rail .agent-identity').getByText('worker', { exact: true }).waitFor();
  const conversationTab = page.getByRole('tab', { name: '会话', exact: true }).last();
  await page.getByRole('tab', { name: '信息', exact: true }).press('ArrowLeft');
  assert.equal(
    await conversationTab.getAttribute('aria-selected'),
    'true',
    'Sidebar tabs support horizontal keyboard navigation',
  );
  assert.equal(await input.inputValue(), '预览草稿');
  assert.ok(await paragraph.evaluate((node) => node.isConnected), 'Sidebar tabs retain the conversation DOM');
  assert.equal(resources.length, 0, 'Resource panels load only when first displayed');
  await page.getByRole('tab', { name: '文件', exact: true }).click();
  const file = page.getByRole('treeitem', { name: 'board-note.txt', exact: true });
  await file.click();
  const source = page.locator('.source-view:visible');
  await source.locator('[data-content]').filter({ hasText: 'Board resource fixture' }).first().waitFor();
  const sourceNode = await source.elementHandle();
  await page.getByRole('tab', { name: 'Git', exact: true }).click();
  await page
    .getByRole('tree', { name: 'Git 更改' })
    .getByRole('treeitem', { name: /board-note.txt/ })
    .click();
  const diff = page.locator('.diff-view:visible');
  await diff.locator('[data-content]').filter({ hasText: 'Board resource fixture' }).first().waitFor();
  const diffNode = await diff.elementHandle();
  const resourceReads = resources.length;
  await page.getByRole('tab', { name: '文件', exact: true }).click();
  assert.ok(await sourceNode.evaluate((node) => node.isConnected && !!node.offsetParent));
  await page.getByRole('tab', { name: 'Git', exact: true }).click();
  assert.ok(await diffNode.evaluate((node) => node.isConnected && !!node.offsetParent));
  assert.equal(resources.length, resourceReads, 'Switching resource tabs reuses their viewers and data');
  await conversationTab.click();
  await page
    .locator('#message-preview-child-output')
    .getByRole('link', { name: 'board-note.txt', exact: true })
    .click();
  await page.locator('.standalone-preview:visible .source-view [data-content]').first().waitFor();
  const fileTab = page.getByRole('tab', { name: 'board-note.txt', exact: true });
  assert.equal(
    await fileTab.getAttribute('aria-selected'),
    'true',
    'Conversation links open a shared resource tab',
  );
  await fileTab.click({ button: 'right' });
  const menu = page.getByRole('menu', { name: '工作区标签操作' });
  await menu.getByRole('menuitem', { name: '关闭面板', exact: true }).click();
  await fileTab.waitFor({ state: 'detached' });
  await conversationTab.click();
  assert.equal(await input.inputValue(), '预览草稿');
  assert.ok(await paragraph.evaluate((node) => node.isConnected));
  console.log(
    'PASS board shares lazy file/Git panels, resource tabs and tab menus while retaining the conversation',
  );
  await input.focus();
  const subscribed = retains();
  await update(1, { current_step: textPart('card-step', '最新原始输出'), revision: '2' });
  await page
    .locator('[data-board-project] .agent-card[data-session="child"] .agent-step')
    .getByText('最新原始输出')
    .waitFor();
  assert.ok(await inputNode.evaluate((node) => node.isConnected && node === document.activeElement));
  assert.ok(await paragraph.evaluate((node) => node.isConnected));
  assert.equal(await input.inputValue(), '预览草稿');
  assert.equal(retains(), subscribed);
  await page.locator('[data-board-project] .agent-card[data-session="child"] .agent-card-meta').click();
  assert.ok(await inputNode.evaluate((node) => node.isConnected));
  assert.ok(await paragraph.evaluate((node) => node.isConnected));
  assert.equal(await input.inputValue(), '预览草稿');
  assert.equal(retains(), subscribed, 'Repeated full-card clicks keep the current subscription');
  console.log('PASS full-card clicks and updates preserve preview draft, transcript and subscription');
  await page.setViewportSize({ width: 812, height: 960 });
  if (await page.locator('.drawer-agents').count())
    await page.getByRole('button', { name: '关闭状态侧栏', exact: true }).click();
  await page.locator('.drawer-agents').waitFor({ state: 'detached' });
  const cardText = page.locator(
    '[data-board-project] .agent-card[data-session="child"] .agent-step .agent-step-preview',
  );
  const textNode = await cardText.elementHandle();
  await cardText.evaluate((node) => {
    const selection = window.getSelection();
    const range = document.createRange();
    range.setStart(node.firstChild, 0);
    range.setEnd(node.firstChild, node.firstChild.length);
    selection.removeAllRanges();
    selection.addRange(range);
    window.boardSelectionAnchor = selection.anchorNode;
  });
  await update(1, {
    active_message_id: 'streaming',
    usage: { input_tokens: 12, output_tokens: 24, generation_ms: 100 },
  });
  await cardText.getByText('最新原始输出', { exact: true }).waitFor();
  assert.ok(await textNode.evaluate((node) => node.isConnected));
  assert.ok(await page.evaluate(() => window.getSelection().anchorNode === window.boardSelectionAnchor));
  assert.equal(await page.evaluate(() => window.getSelection().toString()), '最新原始输出');
  await cardText.dispatchEvent('click');
  assert.equal(
    await page.locator('.drawer-agents').count(),
    0,
    'Selecting card text does not open the sidebar',
  );
  await page.setViewportSize({ width: 1440, height: 960 });
  await page.evaluate(() => window.getSelection().removeAllRanges());
  console.log('PASS card metadata updates preserve preview nodes and selection');

  const search = page.getByRole('textbox', { name: '搜索 Agent' });
  await search.fill('worker');
  const searchNode = await search.elementHandle();
  await update(1, { name: 'worker updated', revision: '3' });
  await page
    .locator('[data-board-project] .agent-card[data-session="child"]')
    .getByText('worker updated', { exact: true })
    .waitFor();
  assert.ok(await searchNode.evaluate((node) => node.isConnected && node === document.activeElement));
  await search.fill('');
  await update(1, {
    active_message_id: 'waiting',
    current_step: {
      id: 'card-wait',
      body: {
        kind: 'tool',
        name: 'send_message',
        phase: 'running',
        waiting_for_agent: true,
      },
    },
    revision: '4',
  });
  const statusFilter = page.getByRole('button', { name: /^状态筛选/ });
  await statusFilter.press('Enter');
  await page.getByRole('listbox', { name: '状态筛选', exact: true }).waitFor();
  await page.keyboard.press('End');
  await page.keyboard.press('Enter');
  await page.waitForFunction(
    () => JSON.parse(localStorage.getItem('ash.board.filters')).status === 'attention',
  );
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === '状态筛选');
  await page.locator('[data-board-project] .agent-card[data-session="child"] .agent-step-preview').waitFor();
  assert.equal(
    await page.locator('[data-board-project] .agent-card').count(),
    1,
    'Filtering a child does not insert a nonmatching parent',
  );
  await page
    .locator('[data-board-project] .agent-card[data-session="child"] .agent-card-status')
    .getByText('等待中', { exact: true })
    .waitFor();
  const rootExpand = page
    .locator('[data-sidebar-projects] .project-group .session-row[data-session="root"]')
    .locator('..')
    .locator('.agent-expand');
  if ((await rootExpand.getAttribute('aria-expanded')) === 'false') await rootExpand.click();
  await page
    .locator('[data-sidebar-projects] .project-group .session-row')
    .filter({ hasText: 'worker' })
    .getByRole('img', { name: '等待中', exact: true })
    .waitFor();
  console.log('PASS board filters and shared sidebar/card status show an active wait');
  const waitTool = page.locator('[data-board-project] .agent-card[data-session="child"] .agent-step-preview');
  const toolNode = await waitTool.elementHandle();
  assert.equal(await page.locator('[data-board-project] .agent-card .tool-card').count(), 0);
  await statusFilter.click();
  await page.getByRole('option', { name: '全部状态', exact: true }).click();
  await update(1, {
    current_step: {
      id: 'card-wait',
      body: {
        kind: 'tool',
        name: 'send_message',
        phase: 'finished',
        waiting_for_agent: false,
      },
    },
  });
  await waitTool.getByText('Send Message · 已完成', { exact: true }).waitFor();
  assert.ok(await toolNode.evaluate((node) => node.isConnected));
  await update(1, { active_message_id: null, current_step: textPart('card-answer', '工具结束后的正文') });
  await page
    .locator('[data-board-project] .agent-card[data-session="child"] [data-step="text"]')
    .getByText('工具结束后的正文')
    .waitFor();
  console.log('PASS cards show tool phases without mounting full tool components');

  await page.setViewportSize({ width: 1440, height: 375 });
  await boardScroll.evaluate((node) => {
    node.scrollTop = 80;
    node.dispatchEvent(new Event('scroll'));
  });
  const savedBoardTop = await boardScroll.evaluate((node) => node.scrollTop);
  assert.ok(savedBoardTop > 0, 'The board has a reading position to restore');
  await page
    .locator('[data-sidebar-projects] .project-group .session-row')
    .filter({ hasText: '更新后的根任务' })
    .click();
  await page.locator('#message-input').waitFor();
  assert.equal(await page.locator('#message-input').inputValue(), '正式会话草稿');
  const sessionTabs = page.locator('.right-rail .workspace-tab-list');
  assert.equal(
    await sessionTabs.getByRole('tab', { name: '会话', exact: true }).count(),
    0,
    'Session layout restores its own workspace tabs',
  );
  await page.locator('#toggle-agents').click();
  assert.equal(await page.locator('.right-rail').isVisible(), false);
  assert.deepEqual(errors, []);
  console.log('PASS preview navigation preserves the formally opened session draft');
  await page.getByRole('link', { name: 'Agent 看板', exact: true }).click();
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  assert.ok(
    Math.abs((await boardScroll.evaluate((node) => node.scrollTop)) - savedBoardTop) <= 1,
    'Returning to the board restores its saved reading position after the cards mount',
  );
  await mkdir('../tmp/ui-review', { recursive: true });
  for (const width of [1920, 1440, 1051, 1050, 812, 701, 700, 375, 320]) {
    await page.setViewportSize({ width, height: 812 });
    for (const theme of ['light', 'dark']) {
      await page.evaluate(
        (theme) => window.dispatchEvent(new CustomEvent('ash-set-theme', { detail: theme })),
        theme,
      );
      await page.waitForFunction((theme) => document.documentElement.dataset.theme === theme, theme);
      // Portalled popovers and tooltips reposition after viewport changes.
      await page.waitForFunction(() => document.documentElement.scrollWidth <= window.innerWidth);
      const layout = await page.locator('[data-board-project]').evaluate((grid) => {
        const cards = [...grid.children].map((card) => card.getBoundingClientRect());
        return {
          width: grid.clientWidth,
          columns: getComputedStyle(grid).gridTemplateColumns.split(' ').length,
          cards: cards.map(({ width, height }) => ({ width, height })),
          height: parseFloat(getComputedStyle(document.documentElement).fontSize) * 16,
        };
      });
      for (const card of layout.cards) {
        assert.equal(card.height, layout.height, 'Cards keep their fixed height at every viewport');
        assert.ok(card.width >= Math.min(320, layout.width) - 1, 'Cards retain a readable width');
      }
      assert.ok(
        Math.abs(layout.cards[0].width * layout.columns + 12 * (layout.columns - 1) - layout.width) <= 1,
        'Cards fill the available grid width without unused space inside their columns',
      );
      if (width === 1440) assert.equal(layout.columns, 2, 'A typical desktop uses two wider columns');
      const toggleBox = await page.locator('.board-child-toggle label > span').boundingBox();
      assert.equal(toggleBox.width, 16, 'The checkbox does not inherit search field dimensions');
      assert.equal(toggleBox.height, 16);
      if (width <= 1050) {
        const target = await page.locator('.board-child-toggle > label').boundingBox();
        assert.ok(target.height >= 44 && target.width >= 44, 'Checkbox labels have touch-sized targets');
      }
      await page.getByRole('button', { name: /^状态筛选/ }).click();
      const filterMenu = page.getByRole('listbox', { name: '状态筛选', exact: true });
      await filterMenu.waitFor();
      const menuBox = await filterMenu.boundingBox();
      assert.ok(menuBox.x >= 0 && menuBox.x + menuBox.width <= width, 'Filter popup fits the viewport');
      if (width <= 700) {
        const optionBox = await filterMenu.getByRole('option').first().boundingBox();
        assert.ok(optionBox.height >= 44, 'Narrow filter options have touch-sized targets');
      }
      if ([1440, 375].includes(width))
        await page.screenshot({ path: `../tmp/ui-review/board-filter-${theme}-${width}.png` });
      await page.keyboard.press('Escape');
      await filterMenu.waitFor({ state: 'detached' });
      await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === '状态筛选');
      if ([1440, 375].includes(width))
        await page.screenshot({ path: `../tmp/ui-review/board-grid-${theme}-${width}.png` });
    }
    await page.locator('[data-board-project] .agent-card[data-session="child"] .agent-card-context').click();
    if (width > 1050)
      assert.equal(
        await page.locator('.right-rail').isVisible(),
        true,
        'Selecting a card restores a collapsed sidebar',
      );
    if ([1440, 375].includes(width))
      await page.screenshot({ path: `../tmp/ui-review/board-preview-${width}.png` });
    if (width <= 1050) {
      await page.locator('.drawer-agents').waitFor();
      assert.equal(await page.locator('#message-input-preview').inputValue(), '预览草稿');
      await page.getByRole('button', { name: '关闭状态侧栏', exact: true }).click();
      await page.locator('.drawer-agents').waitFor({ state: 'detached' });
      await page.waitForFunction(() => document.activeElement?.id === 'toggle-agents');
    }
    assert.equal(await page.locator('[data-board-project] .agent-card').count(), sessions.length);
  }
  await page.goto(`${process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092'}/board/sessions/child`);
  await waitForApp(page);
  await page.locator('#message-input-preview').waitFor();
  assert.equal(
    await page.locator('.workspace-grid.without-project').count(),
    0,
    'Direct board entry has its own sidebar without a primary session',
  );
  await page.getByRole('button', { name: '关闭状态侧栏', exact: true }).click();
  await page.setViewportSize({ width: 1440, height: 960 });
  assert.equal(await childToggle.isChecked(), true, 'The child filter survives page navigation');
  await page.locator('[data-board-project] .agent-card[data-session="child"] .agent-card-title').click();
  await page.getByRole('tab', { name: '信息', exact: true }).click();
  await page.getByRole('button', { name: '固定 root 面板', exact: true }).click();
  const pinned = page.locator('.workspace-tab-content:not([hidden])');
  await pinned.locator('.agent-identity').getByText('root', { exact: true }).waitFor();
  await pinned.locator('.agent-row').filter({ hasText: 'worker' }).click();
  assert.equal(new URL(page.url()).pathname, '/board/sessions/child', 'Pinned Agent links stay on the board');
  await page.getByRole('tab', { name: '信息', exact: true }).click();
  await page.locator('.right-rail .agent-row:visible').filter({ hasText: 'root' }).click();
  await page.waitForFunction(() => location.pathname === '/board/sessions/root');
  await page.locator('#message-preview-root-output .markdown p').waitFor();
  await update(1, { current_step: textPart('card-link', 'https://board-resource.example.invalid/') });
  assert.equal(
    await page.locator('[data-board-project] .agent-card[data-session="child"] a').count(),
    0,
    'Overview text does not mount Markdown or resource links',
  );
  await page.locator('[data-board-project] .agent-card[data-session="child"] .agent-card-title').click();
  await page.waitForFunction(() => location.pathname === '/board/sessions/child');
  assert.equal(await page.locator('.right-rail').count(), 1);
  console.log('PASS overview cards open full session content on explicit navigation');
  await page.emulateMedia({ reducedMotion: 'reduce' });
  assert.equal(
    await page
      .locator('[data-board-project] .agent-card')
      .first()
      .evaluate((node) => getComputedStyle(node).animationName),
    'none',
  );
  await page.evaluate(() => (document.documentElement.style.fontSize = '125%'));
  await page.setViewportSize({ width: 812, height: 375 });
  if (await page.locator('.drawer-agents').count())
    await page.getByRole('button', { name: '关闭状态侧栏', exact: true }).click();
  await page.locator('.drawer-agents').waitFor({ state: 'detached' });
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth));
  await page.locator('[data-board-project] .agent-card[data-session="child"] .agent-card-title').click();
  await page.locator('.drawer-agents #message-input-preview').waitFor();
  await page.locator('#message-input-preview').fill('切换会话模式草稿');
  await page.getByRole('tab', { name: '文件', exact: true }).click();
  await page.getByRole('treeitem', { name: 'board-note.txt', exact: true }).click();
  await page.locator('.drawer-agents .source-view:visible [data-content]').first().waitFor();
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth));
  await page.screenshot({ path: '../tmp/ui-review/board-shared-resources.png' });
  await page.getByRole('tab', { name: '会话', exact: true }).last().click();
  await page.getByRole('button', { name: '关闭状态侧栏', exact: true }).click();
  await page.setViewportSize({ width: 1440, height: 960 });
  const rootHeading = page
    .locator('[data-sidebar-projects] .project-group .session-row[data-session="root"]')
    .locator('..');
  await rootHeading.waitFor();
  const expandRoot = rootHeading.locator('.agent-expand');
  if ((await expandRoot.getAttribute('aria-expanded')) === 'false') await expandRoot.click();
  await page.locator('[data-sidebar-projects] .project-group .session-row[data-session="child"]').click();
  await page.locator('#message-input').waitFor();
  assert.equal(await page.locator('#message-input').inputValue(), '切换会话模式草稿');
  assert.equal(
    await page.locator('.right-rail [role="tab"][data-tab-value="info"]').getAttribute('aria-selected'),
    'true',
    'Entering a formal session selects a resource tab instead of the board-only conversation tab',
  );
  await page.addInitScript(() => {
    Object.defineProperty(window, 'sessionStorage', {
      get() {
        throw new DOMException('Storage unavailable', 'SecurityError');
      },
    });
  });
  await page.setViewportSize({ width: 1440, height: 375 });
  await page.goto(`${process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092'}/board`);
  await waitForApp(page);
  await page.locator('[data-board-project] .agent-card[data-session="root"]').waitFor();
  await page.evaluate(() => {
    const write = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key, value) {
      if (key === 'ash.board.filters') throw new DOMException('Quota exceeded', 'QuotaExceededError');
      write.call(this, key, value);
    };
  });
  await setChecked(childToggle, false);
  await childCard.waitFor({ state: 'detached' });
  await setChecked(childToggle, true);
  await childCard.waitFor();
  await search.fill('worker');
  await page.waitForFunction(
    () => document.querySelectorAll('[data-board-project] .agent-card').length === 1,
  );
  assert.equal(await search.inputValue(), 'worker');
  await search.fill('');
  await page.locator('[data-board-project] .agent-card[data-session="root"]').waitFor();
  await boardScroll.evaluate((node) => {
    node.scrollTop = 80;
    node.dispatchEvent(new Event('scroll'));
  });
  assert.ok(await boardScroll.evaluate((node) => node.scrollTop > 0));
  assert.deepEqual(errors, []);
  console.log('PASS board filters and scrolling remain usable when browser storage is unavailable');
  console.log('PASS board Steps fit desktop and narrow light/dark layouts');
} finally {
  await browser.close();
}
