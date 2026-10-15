import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import { waitForApp, setTheme } from './test-helpers.js';

const directory = process.env.ASH_WEB_TEST_PROJECT;
const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8093';
assert.ok(directory?.startsWith('/tmp/'), 'Use an isolated fixture');
const sample = `${directory}/panel-fixture`, otherDirectory = `${directory}/second-project`;
await mkdir(sample, {recursive: true}); await mkdir(otherDirectory, {recursive: true});
await writeFile(`${sample}/README.md`, '# Bound browser\n\nRetained reading.\n');
await writeFile(`${sample}/note.txt`, 'Independent file\n');
await writeFile(`${otherDirectory}/other.txt`, 'Another project\n');
assert.ok((await fetch(`${base}/api/projects`, {method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({directory: otherDirectory})})).ok);
const browser = await chromium.launch({executablePath: process.env.ASH_WEB_BROWSER_PATH, args: ['--no-sandbox']});
const context = await browser.newContext({viewport: {width: 1440, height: 960}});
await context.addInitScript(({directory, otherDirectory}) => {
  if (window.top !== window) return;
  localStorage.setItem('ash.web-projects', JSON.stringify([{directory}, {directory: otherDirectory}]));
  localStorage.setItem('ash.last-session', JSON.stringify({directory, id: 'parent'}));
}, {directory, otherDirectory});
const page = await context.newPage(); const errors = []; page.on('pageerror', error => errors.push(error.message));
const child = {id: 'child', name: 'reviewer', profile: 'review', phase: 'running', queued_turns: 1, last_result: null, current_input: null};
const root = {id: 'parent', title: 'Parent session', phase: 'idle', queued_turns: 0, last_result: 'stopped', current_input: null, stats: {turns: 3, completed_tool_calls: 0, usage: {}}, context: null, activity: null, collaboration: {agents: [child], lifecycle: 'open'}};
const other = {...root, id: 'other', title: 'Other session', collaboration: null};
let unavailable = false; const viewRequests = [];
await page.route('**/api/**', route => {
  const url = new URL(route.request().url());
  if (url.pathname.startsWith('/api/workspace/')) return route.continue();
  if (url.pathname === '/api/projects') {
    const dir = url.searchParams.get('directory') || directory, view = dir === directory ? root : other;
    return route.fulfill({json: [{directory: dir, sessions: [{session_id: view.id, title: view.title}], active_sessions: []}]});
  }
  if (url.pathname === '/api/settings/models') return route.fulfill({json: {}});
  if (url.pathname === '/api/settings/extensions') return route.fulfill({json: {mcp_servers: [], disabled_skills: []}});
  if (url.pathname === '/api/settings/skills') return route.fulfill({json: []});
  const view = url.pathname.includes('/other/') ? other : root;
  if (url.pathname.endsWith('/view')) {
    viewRequests.push(view.id);
    if (unavailable && view.id === 'parent') return route.fulfill({status: 404, json: {error: '原会话已关闭'}});
  }
  if (url.pathname.endsWith('/events')) {
    const text = `File: \`panel-fixture/note.txt\`\n\nFolder: \`panel-fixture/\``;
    const baseline = {view, summary: null, active: null, turns: [{id: `${view.id}-turn`, input: {source: 'user', input: {content: [{Text: 'Panel fixture'}]}}, steps: [{items: [{Text: text}]}], result: {Stopped: 'EndTurn'}}]};
    return route.fulfill({contentType: 'text/event-stream', body: `event: baseline\ndata: ${JSON.stringify(baseline)}\n\n`});
  }
  return route.fulfill({json: view});
});
const tab = name => page.getByRole('tab', {name, exact: true});
const bound = () => page.locator('.standalone-preview:visible');
try {
  await page.goto(base); await waitForApp(page);
  await tab('文件').click();
  await page.getByRole('treeitem', {name: 'panel-fixture', exact: true}).click();
  await page.getByRole('treeitem', {name: 'README.md', exact: true}).click();
  await page.locator('.markdown-preview:visible h2').waitFor();
  await page.locator('.resource-navigation:visible').evaluate(node => window.fixedTree = node);
  await page.getByRole('link', {name: 'panel-fixture/note.txt', exact: true}).click();
  await bound().locator('.source-view [data-content]').first().waitFor();
  assert.equal(await page.locator('.resource-navigation:visible').count(), 0);
  await bound().getByRole('button', {name: '显示文件树', exact: true}).click();
  await bound().getByRole('treeitem', {name: 'README.md', exact: true}).waitFor();
  await bound().locator('.resource-navigation').evaluate(node => window.boundTree = node);
  const splitter = bound().getByRole('separator', {name: '调整文件树与预览比例'});
  await splitter.focus(); await page.keyboard.press('ArrowRight'); assert.equal(await splitter.getAttribute('aria-valuenow'), '36');
  await bound().getByRole('button', {name: '显示文件树', exact: true}).click();
  await bound().getByRole('button', {name: '显示文件树', exact: true}).click();
  assert.ok(await bound().locator('.resource-navigation').evaluate(node => node === window.boundTree));
  await tab('文件').click();
  assert.ok(await page.locator('.resource-navigation:visible').evaluate(node => node === window.fixedTree));
  assert.equal(await page.locator('.markdown-preview:visible h2').innerText(), 'Bound browser');
  assert.equal(await page.getByRole('separator', {name: '调整文件树与预览比例'}).getAttribute('aria-valuenow'), '34', 'Bound splitter does not change the fixed browser');
  await page.getByRole('link', {name: 'panel-fixture/', exact: true}).click();
  await bound().getByRole('treeitem', {name: 'note.txt', exact: true}).waitFor();
  assert.equal(await bound().getByRole('tree', {name: '项目文件'}).isVisible(), true);
  await bound().getByRole('treeitem', {name: 'README.md', exact: true}).click();
  await bound().locator('.markdown-preview h2').waitFor();
  await tab('信息').click();
  await page.locator('#agent-tree [data-agent="child"]').click();
  await page.locator('#agent-detail').getByRole('button', {name: '独立查看 Agent 信息'}).click();
  await tab('reviewer').waitFor(); await bound().locator('[data-agent="child"]').waitFor();
  assert.equal(await bound().getByText('会话统计', {exact: true}).count(), 0, 'Child does not show parent statistics');
  assert.equal(await bound().locator('[data-agent="parent"]').count(), 0);
  await page.locator('[data-session="other"]').click();
  await page.waitForFunction(() => document.querySelector('[data-session="other"]')?.classList.contains('selected'));
  assert.equal(await tab('reviewer').getAttribute('aria-selected'), 'true', 'Switching the main session preserves independent selection');
  child.phase = 'idle'; child.queued_turns = 0;
  const before = viewRequests.length;
  await bound().getByRole('button', {name: '刷新状态'}).click();
  await page.waitForFunction(() => document.querySelector('.standalone-preview:not([hidden]) .state-badge')?.textContent === '空闲');
  assert.ok(viewRequests.slice(before).every(id => id === 'parent'), 'Bound child still reads its original parent');
  await tab('note.txt').click();
  await bound().locator('.source-view [data-content]').first().waitFor();
  assert.equal((await bound().locator('.source-view [data-content]').first().innerText()).trim(), 'Independent file');
  assert.ok(await bound().locator('.resource-navigation').evaluate(node => node === window.boundTree), 'Project switching keeps the bound browser mounted');
  await tab('文件').click();
  await page.getByRole('treeitem', {name: 'other.txt', exact: true}).waitFor();
  assert.equal(await page.getByRole('treeitem', {name: 'README.md', exact: true}).count(), 0, 'The fixed tree follows the new project');
  await tab('panel-fixture').click(); await bound().locator('.markdown-preview h2').waitFor();
  await page.getByRole('button', {name: '关闭 panel-fixture', exact: true}).click();
  await tab('panel-fixture').waitFor({state: 'detached'});
  await tab('reviewer').click(); unavailable = true;
  await bound().getByRole('button', {name: '刷新状态'}).click();
  await bound().getByRole('alert').filter({hasText: '原会话已关闭'}).waitFor();
  assert.equal(await bound().locator('[data-agent="child"]').count(), 1, 'Unavailable source retains its last known summary');
  for (const theme of ['light','dark']) {
    await setTheme(page, theme); await page.screenshot({path: `../tmp/ui-review/panel-agent-${theme}.png`});
  }
  await tab('note.txt').click();
  await setTheme(page, 'dark'); await page.screenshot({path: '../tmp/ui-review/panel-explorer-dark.png'});
  await page.setViewportSize({width: 375, height: 812});
  await page.locator('#toggle-agents').click();
  await page.getByRole('dialog', {name: '工作区侧栏', exact: true}).waitFor();
  assert.ok(await bound().getByRole('tree', {name: '项目文件'}).isVisible());
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
  await page.screenshot({path: '../tmp/ui-review/panel-explorer-mobile.png'});
  assert.deepEqual(errors, []);
  console.log('Independent file/folder Explorer, retained trees and selections, isolated split ratios, fixed project following, bound child state and parent-session isolation, unavailable-source handling, themes and mobile passed');
} catch(error) {
  console.error(await page.evaluate(() => ({title: document.querySelector('.conversation-header')?.textContent, tabs: [...document.querySelectorAll('.workspace-tab-list [role="tab"]')].map(node => [node.textContent,node.getAttribute('aria-selected')]), errors: [...document.querySelectorAll('[role="alert"]')].map(node => node.textContent), agents: [...document.querySelectorAll('.standalone-preview [data-agent]')].map(node => node.textContent)})));
  await page.screenshot({path: '../tmp/ui-review/panel-failure.png'});
  throw error;
} finally {await browser.close();}
