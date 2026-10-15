import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { waitForApp, openSettings } from './test-helpers.js';

const browser = await chromium.launch({ headless: true, executablePath: process.env.ASH_WEB_BROWSER_PATH, args: ['--no-sandbox'] });
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const directory = process.env.ASH_WEB_TEST_PROJECT;
assert.ok(directory, 'Set ASH_WEB_TEST_PROJECT to the isolated browser fixture directory');
const artifacts = new URL('../tmp/ui-review/', import.meta.url);
await mkdir(artifacts, { recursive: true });
try {
  const url = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
  assert.equal((await page.request.put(`${url}/api/settings/models`, { data: { providers: { fixture: { api_key: 'test-secret', models: { coding: { protocol: 'openai', context_window: 8192, options: { temperature: 0.2 } } } } } } })).status(), 204);
  assert.equal((await page.request.put(`${url}/api/settings/extensions`, { data: { mcp_servers: [], disabled_skills: [] } })).status(), 204);
  await page.goto(url); await waitForApp(page);
  assert.equal(await page.locator('#refresh-projects, #toggle-terminal').count(), 0);
  await page.locator('#workspace-menu').click();
  assert.equal(await page.locator('#context-menu [data-theme-choice]').count(), 0);
  await page.getByRole('menuitem', { name: '全局设置', exact: true }).click();
  await page.locator('#settings-dialog').waitFor();
  await page.keyboard.press('Escape');
  await page.locator('#settings-dialog').waitFor({ state: 'hidden' });

  await page.locator('#show-commands').focus();
  await page.keyboard.press('Control+k');
  await page.locator('#command-palette').waitFor();
  await page.waitForFunction(() => document.querySelector('#command-search') === document.activeElement);
  for (let i = 0; i < 4; i++) {
    await page.keyboard.press('Escape');
    await page.locator('#command-palette').waitFor({ state: 'hidden' });
    await page.locator('#workspace-menu').click();
    await page.locator('#context-menu').waitFor();
    await page.keyboard.press('Escape');
    await page.locator('#show-commands').focus();
    await page.keyboard.press('Control+k');
    await page.locator('#command-palette').waitFor();
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    assert.ok(await page.locator('#command-search').evaluate(node => node === document.activeElement), 'Menu dismissal must not take focus from the palette');
  }
  await page.locator('#command-search').fill('不存在的命令');
  await page.getByText('没有匹配的命令或会话').waitFor();
  await page.locator('#command-search').fill('模型');
  await page.keyboard.press('Enter');
  await page.locator('#settings-dialog').waitFor();
  assert.equal(await page.getByRole('tab', { name: '模型管理', exact: true }).getAttribute('aria-selected'), 'true');
  assert.equal(await page.locator('.settings-panel:not([hidden])').count(), 1);
  const key = page.getByRole('textbox', { name: '供应商 API 密钥', exact: true });
  await key.waitFor(); assert.equal(await key.inputValue(), '');
  assert.ok((await key.getAttribute('placeholder')).includes('已配置'));
  await page.getByRole('textbox', { name: '供应商名称', exact: true }).fill('gateway');
  await page.getByRole('button', { name: '添加', exact: true }).click();
  await page.getByRole('textbox', { name: '供应商 API 地址', exact: true }).fill('https://example.invalid');
  await key.fill('gateway-secret');
  await page.getByRole('combobox', { name: '模型默认协议', exact: true }).selectOption('openai-responses');
  await page.route('**/api/settings/models/discover', route => route.fulfill({ json: [{ id: 'remote-model' }] }));
  await page.getByRole('button', { name: '拉取模型', exact: true }).click();
  await page.locator('.remote-model-list').getByRole('button', { name: '添加', exact: true }).click();
  await page.locator('.model-editor summary').click();
  await page.getByRole('textbox', { name: 'remote-model 显示名称', exact: true }).fill('远程模型');
  await page.getByRole('spinbutton', { name: 'remote-model 上下文窗口', exact: true }).fill('32000');
  const options = page.getByRole('textbox', { name: 'remote-model 模型参数', exact: true });
  await options.fill('{broken');
  await page.getByRole('button', { name: '保存模型配置', exact: true }).click();
  await page.locator('.models-settings [role=alert]').waitFor();
  await options.fill('{"reasoning":{"effort":"high"}}');
  // Switching sections keeps the in-progress model form.
  await page.getByRole('tab', { name: '快捷键', exact: true }).click();
  await page.getByRole('tab', { name: '模型管理', exact: true }).click();
  assert.equal(await options.inputValue(), '{"reasoning":{"effort":"high"}}');
  await page.getByRole('button', { name: '保存模型配置', exact: true }).click();
  await page.getByText('模型配置已保存，重启 Ash 后生效。', { exact: true }).waitFor();
  const saved = await (await page.request.get(`${url}/api/settings/models`)).json();
  assert.equal(saved.gateway.has_api_key, true); assert.equal(saved.gateway.api_key, undefined);
  assert.equal(saved.gateway.models['remote-model'].context_window, 32000);
  assert.equal(saved.gateway.models['remote-model'].protocol, 'openai-responses');
  assert.equal(await key.inputValue(), '', 'Credentials are cleared from the form after saving');
  await page.screenshot({ path: new URL('settings-models.png', artifacts).pathname });

  await page.getByRole('tab', { name: '扩展', exact: true }).click();
  await page.getByRole('button', { name: '添加 MCP', exact: true }).click();
  await page.getByRole('textbox', { name: 'MCP 1 名称', exact: true }).fill('test-server');
  await page.getByRole('textbox', { name: 'MCP 1 启动命令', exact: true }).fill('npx');
  await page.getByRole('textbox', { name: 'MCP 1 参数', exact: true }).fill('["-y","example-mcp"]');
  await page.getByRole('checkbox', { name: '启用服务', exact: true }).uncheck();
  const skill = page.locator('.skill-setting input').first();
  const skillName = await skill.locator('..').locator('strong').textContent();
  await skill.uncheck();
  await page.getByRole('button', { name: '保存扩展配置', exact: true }).click();
  await page.getByText('扩展配置已保存，重启 Ash 后生效。', { exact: true }).waitFor();
  const extensions = await (await page.request.get(`${url}/api/settings/extensions`)).json();
  assert.deepEqual(extensions.mcp_servers[0].args, ['-y', 'example-mcp']);
  assert.equal(extensions.mcp_servers[0].enabled, false); assert.ok(extensions.disabled_skills.includes(skillName));
  await page.keyboard.press('Escape');
  await page.locator('#settings-dialog').waitFor({ state: 'hidden' });
  await page.keyboard.press('Control+k'); await page.locator('#command-search').fill('打开项目');
  await page.keyboard.press('Enter'); await page.locator('#project-dialog').waitFor();
  await page.locator('#project-directory').fill(directory); await page.locator('#save-project').click();
  await page.locator('#project-dialog').waitFor({ state: 'hidden' });
  await page.locator('.new-session').first().click();
  await page.locator('#message-input').focus();
  await page.keyboard.press('Control+k'); await page.keyboard.press('ArrowDown');
  assert.equal(await page.locator('#command-search').getAttribute('aria-activedescendant'), 'command-option-1');
  await page.keyboard.press('Escape');
  await page.waitForFunction(() => document.querySelector('#message-input') === document.activeElement);
  await page.keyboard.press('Control+k'); await page.locator('#command-search').fill('显示 / 隐藏终端');
  await page.keyboard.press('Enter'); await page.locator('.terminal-dock').waitFor();
  await page.keyboard.press('Control+Backquote');

  for (const size of [{ width: 1440, height: 960 }, { width: 375, height: 812 }, { width: 320, height: 568 }, { width: 812, height: 375 }]) {
    await page.setViewportSize(size); await page.emulateMedia({ reducedMotion: 'reduce' });
    await page.keyboard.press('Control+,'); await page.locator('#settings-dialog').waitFor();
    for (const name of ['外观', '快捷键', '模型管理', '扩展']) {
      await page.getByRole('tab', { name, exact: true }).click();
      const geometry = await page.locator('#settings-dialog').evaluate(node => { const box = node.getBoundingClientRect(); return { left: box.left, top: box.top, right: box.right, bottom: box.bottom, width: box.width, overflow: node.scrollWidth > node.clientWidth }; });
      assert.ok(geometry.left >= 0 && geometry.top >= 0 && geometry.right <= size.width && geometry.bottom <= size.height && !geometry.overflow, JSON.stringify(geometry));
      if (size.width === 1440) assert.equal(geometry.width, 900, 'Desktop settings should have room for the model editor');
      for (let i = 0; i < 8; i++) { await page.keyboard.press('Tab'); assert.ok(await page.locator('#settings-dialog').evaluate(node => node.contains(document.activeElement))); }
    }
    await page.getByRole('tab', { name: '外观', exact: true }).click();
    await page.getByLabel('配色', { exact: true }).selectOption('dark');
    await page.screenshot({ path: new URL(`settings-${size.width}-dark.png`, artifacts).pathname });
    await page.getByLabel('配色', { exact: true }).selectOption('light');
    await page.screenshot({ path: new URL(`settings-${size.width}-light.png`, artifacts).pathname });
    await page.keyboard.press('Escape');
    await page.keyboard.press('Control+k'); await page.locator('#command-palette').waitFor();
    await page.screenshot({ path: new URL(`commands-${size.width}.png`, artifacts).pathname });
    await page.keyboard.press('Control+k'); await page.locator('#command-palette').waitFor({ state: 'hidden' });
  }
  assert.deepEqual(errors, []);
  console.log('Command search/navigation/focus, global settings, provider/model persistence, masked keys, MCP/skills, modal keyboard isolation and responsive themes passed');
} finally { await browser.close(); }
