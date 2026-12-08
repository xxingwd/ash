import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mockTextConversation, setTheme, waitForApp } from './test-helpers.js';
// Run against ASH_WEB_TEST_URL (for example http://127.0.0.1:5173); all settings IO is mocked.
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const reads = { skills: 0, extensions: 0 };
const skillDirectories = [];
let writes = 0;
let skills = [{ name: 'alpha-skill', description: 'Original description' }];
const server = (name, command = 'original-command') => ({
  name,
  command,
  args: [],
  env: null,
  enabled: true,
});
let config = { mcp_servers: [server('alpha-server')], disabled_skills: [] };
let pending;
let release;
let fail = false;
await page.route('**/api/settings/**', async (route) => {
  const request = route.request();
  const url = new URL(request.url());
  if (request.method() !== 'GET') {
    writes++;
    await route.fulfill({ status: 405, json: { error: 'This regression must not write settings' } });
    return;
  }
  const resource = url.pathname.split('/').at(-1);
  if (resource in reads) reads[resource]++;
  if (resource === 'skills') skillDirectories.push(url.searchParams.get('directory'));
  if (pending && resource === 'skills') {
    await pending;
    pending = undefined;
  }
  if (fail && resource === 'skills') {
    fail = false;
    await route.fulfill({ status: 500, json: { error: 'Fixture refresh failed' } });
    return;
  }
  assert.ok(
    ['models', 'skills', 'extensions'].includes(resource),
    `Unexpected settings API: ${url.pathname}`,
  );
  await route.fulfill({ json: resource === 'skills' ? skills : resource === 'extensions' ? config : {} });
});
const button = (name) => page.getByRole('button', { name, exact: true });
const skillsTab = page.getByRole('tab', { name: /^Skills\s*\d+$/ });
const mcpTab = page.getByRole('tab', { name: /^MCP\s*\d+$/ });
const dirty = page.getByText('有未保存的更改', { exact: true });
const idle = () =>
  page.waitForFunction(
    () => document.querySelector('#extensions-form')?.getAttribute('aria-busy') === 'false',
  );
const connected = async (node) => assert.ok(await node.evaluate((element) => element.isConnected));
try {
  await mockTextConversation(page, 'Extension refresh regression', {
    directory: '/fixture/extensions-refresh',
  });
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  for (const theme of ['light', 'dark']) {
    await setTheme(page, theme);
    for (const width of [1440, 320]) {
      await page.setViewportSize({ width, height: width === 320 ? 568 : 960 });
      await page.keyboard.press('Control+,');
      await page.getByRole('tab', { name: '扩展', exact: true }).click();
      await skillsTab.waitFor();
      for (const { tab, suffix } of [
        { tab: skillsTab, suffix: '技能' },
        { tab: mcpTab, suffix: ' MCP' },
      ]) {
        await tab.click();
        const refresh = await button(`刷新${suffix}`).boundingBox();
        const add = await button(`添加${suffix}`).boundingBox();
        const toolbar = await page.getByRole('tablist', { name: '扩展分类' }).locator('..').boundingBox();
        assert.ok(add.x >= refresh.x + refresh.width, 'Refresh precedes the rightmost add action');
        assert.ok(
          Math.abs(add.x + add.width - toolbar.x - toolbar.width) <= 1,
          'Add aligns to the toolbar right edge',
        );
        assert.equal(
          await page.locator('.settings-panels').evaluate((node) => node.scrollWidth > node.clientWidth),
          false,
          `${width}px ${theme} has no horizontal overflow`,
        );
      }
      await page.locator('#close-settings').click();
      await page.locator('#settings-dialog').waitFor({ state: 'hidden' });
    }
  }
  await page.setViewportSize({ width: 1440, height: 960 });
  await page.keyboard.press('Control+,');
  await page.getByRole('tab', { name: '扩展', exact: true }).click();
  await skillsTab.click();
  const skill = page.locator('.skill-setting').filter({ hasText: 'alpha-skill' });
  const skillTrigger = skill.getByRole('button', { name: /^(展开|收起) alpha-skill 详情$/ });
  await skill.locator('.skill-summary').click();
  assert.equal(await skillTrigger.getAttribute('aria-expanded'), 'true', 'The preview opens details');
  const skillNode = await skill.elementHandle();
  const descriptionNode = await skill.locator('.skill-description').elementHandle();
  const enable = skill.getByRole('switch');
  await enable.focus();
  await page.keyboard.press('Space');
  assert.equal(await enable.isChecked(), false);
  assert.equal(
    await skillTrigger.getAttribute('aria-expanded'),
    'true',
    'The switch does not toggle details',
  );
  assert.ok(await enable.evaluate((node) => document.activeElement === node), 'Switch keeps keyboard focus');
  await button('添加技能').click();
  const git = page.getByRole('textbox', { name: '技能 Git 地址', exact: true });
  await git.fill('https://example.invalid/draft.git');
  const gitNode = await git.elementHandle();
  await mcpTab.click();
  const mcp = page.locator('.mcp-setting').filter({ hasText: 'alpha-server' });
  await mcp.locator('strong').click();
  const command = mcp.getByRole('textbox', { name: 'MCP 启动命令', exact: true });
  const commandNode = await command.elementHandle();
  assert.equal(
    await button('刷新 MCP').isEnabled(),
    true,
    'Skill enablement drafts do not block MCP refresh',
  );
  config = {
    mcp_servers: [server('alpha-server', 'updated-command'), server('beta-server')],
    disabled_skills: [],
  };
  let before = { ...reads };
  await button('刷新 MCP').click();
  await idle();
  assert.deepEqual(
    reads,
    { skills: before.skills, extensions: before.extensions + 1 },
    'MCP refresh only reads configuration',
  );
  assert.equal(await command.inputValue(), 'updated-command');
  await connected(commandNode);
  assert.ok(await commandNode.isVisible(), 'MCP refresh retains the expanded editor');
  await page.locator('.mcp-setting').filter({ hasText: 'beta-server' }).waitFor();
  assert.equal(await dirty.isVisible(), true, 'MCP refresh does not mark the skill draft saved');
  await command.fill('unsaved-command');
  await page.getByText('导入 MCP 配置', { exact: true }).click();
  const imported = page.getByRole('textbox', { name: '导入 MCP 配置 JSON', exact: true });
  await imported.fill('{"draft":true}');
  const importNode = await imported.elementHandle();
  assert.equal(await button('刷新 MCP').isDisabled(), true, 'Unsaved MCP configuration blocks its refresh');
  await skillsTab.click();
  skills = [
    { name: 'alpha-skill', description: 'Updated description' },
    { name: 'beta-skill', description: 'New skill' },
  ];
  before = { ...reads };
  await button('刷新技能').click();
  await idle();
  assert.deepEqual(
    reads,
    { skills: before.skills + 1, extensions: before.extensions },
    'Skills refresh only reads the skill catalog',
  );
  assert.equal(await page.locator('.skill-setting').count(), 2);
  assert.equal(await skill.locator('.skill-description').textContent(), 'Updated description');
  for (const node of [skillNode, descriptionNode, gitNode, commandNode, importNode]) await connected(node);
  assert.equal(await descriptionNode.isVisible(), true, 'Metadata updates retain skill expansion');
  assert.equal(await enable.isChecked(), false, 'Catalog refresh preserves skill enablement drafts');
  assert.equal(await git.inputValue(), 'https://example.invalid/draft.git');
  pending = new Promise((resolve) => {
    release = resolve;
  });
  fail = true;
  before = { ...reads };
  await button('刷新技能').click();
  await page.waitForFunction(
    () => document.querySelector('#extensions-form')?.getAttribute('aria-busy') === 'true',
  );
  assert.equal(
    await button('刷新技能').locator('.loading-spinner').count(),
    0,
    'Fast reads do not flash a spinner',
  );
  assert.equal(await button('安装技能').locator('.loading-spinner').count(), 0, 'Refresh is not an install');
  await button('刷新技能').locator('.loading-spinner').waitFor();
  assert.equal(
    await button('安装技能').locator('.loading-spinner').count(),
    0,
    'Slow refresh is not an install',
  );
  assert.equal(await page.locator('#extensions-form fieldset').evaluate((node) => node.disabled), true);
  for (const control of [button('刷新技能'), button('保存扩展配置'), enable, git, mcpTab]) {
    assert.equal(await control.isDisabled(), true, 'Pending refresh disables settings controls');
  }
  for (const node of [skillNode, descriptionNode, gitNode, commandNode]) await connected(node);
  release();
  await page.getByText('Fixture refresh failed', { exact: true }).waitFor();
  await idle();
  assert.deepEqual(reads, { skills: before.skills + 1, extensions: before.extensions });
  assert.equal(await button('刷新技能').isEnabled(), true, 'Failed refresh can be retried');
  assert.equal(await descriptionNode.evaluate((node) => node.textContent), 'Updated description');
  assert.equal(await enable.isChecked(), false);
  await mcpTab.click();
  assert.equal(await command.inputValue(), 'unsaved-command');
  assert.equal(await imported.inputValue(), '{"draft":true}');
  assert.equal(await button('刷新 MCP').isDisabled(), true, 'Failure retains the MCP dirty baseline');
  assert.equal(await dirty.isVisible(), true);
  assert.ok(
    skillDirectories.every((directory) => directory === '/fixture/extensions-refresh'),
    'Skill scans use the current project',
  );
  assert.equal(writes, 0, 'No settings writes reach the backend');
  assert.deepEqual(errors, []);
  console.log('Extension refresh layout, scoped reads, drafts, DOM, pending and failure checks passed');
} finally {
  release?.();
  await browser.close();
}
