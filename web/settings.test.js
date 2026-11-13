import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir, writeFile, rm } from 'node:fs/promises';
import { execFileSync } from 'node:child_process';
import { EventEmitter, once } from 'node:events';
import { join } from 'node:path';
import { waitForApp, rpcCall, clickNewSession } from './test-helpers.js';

const browser = await chromium.launch({
  headless: true,
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
// HTTP origins outside localhost do not expose crypto.randomUUID.
await context.addInitScript(() => {
  Object.defineProperty(crypto, 'randomUUID', { value: undefined, configurable: true });
});
const page = await context.newPage();
function observeModelRequests(target) {
  const catalogs = new EventEmitter();
  const observed = {
    count: 0,
    catalog: null,
    nextCatalog: async () => {
      const [catalog] = await once(catalogs, 'catalog', { signal: AbortSignal.timeout(30_000) });
      return catalog;
    },
  };
  target.on('websocket', (socket) => {
    if (!new URL(socket.url()).pathname.endsWith('/rpc')) return;
    const pending = new Set();
    socket.on('framesent', ({ payload }) => {
      const request = JSON.parse(String(payload));
      if (request.method === 'model/list') {
        observed.count++;
        pending.add(request.id);
      }
    });
    socket.on('framereceived', ({ payload }) => {
      const response = JSON.parse(String(payload));
      if (pending.delete(response.id) && response.result) {
        observed.catalog = response.result;
        catalogs.emit('catalog', response.result);
      }
    });
  });
  return observed;
}
const modelRequests = observeModelRequests(page);
async function chooseOption(field, label) {
  await field.click();
  await page.getByRole('option', { name: label, exact: true }).click();
}
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const directory = process.env.ASH_WEB_TEST_PROJECT;
assert.ok(directory, 'Set ASH_WEB_TEST_PROJECT to the isolated browser fixture directory');
const artifacts = new URL('../tmp/ui-review/', import.meta.url);
await mkdir(artifacts, { recursive: true });
let isolated = false;
try {
  const url = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
  // Check the backend behind Vite before any local or configuration writes.
  // A caller-supplied temporary path alone does not prove that the proxy is isolated.
  assert.match(directory, /[/\\]ash-browser-[^/\\]+[/\\]workspace$/);
  const existingProjects = await rpcCall(url, 'project/list');
  assert.deepEqual(
    existingProjects.map(({ directory, name }) => ({ directory, name })),
    [{ directory, name: 'Browser fixture' }],
    'Settings writes require a fresh browser_fixture backend matching ASH_WEB_TEST_PROJECT',
  );
  isolated = true;
  await rm(join(directory, '.agents/skills/browser-installed-skill'), { recursive: true, force: true });
  await rm(join(directory, 'skill-source'), { recursive: true, force: true });
  const project = await rpcCall(url, 'project/create', { directory });
  await page.addInitScript((id) => {
    if (window.top === window) localStorage.setItem('ash.last-project', id);
  }, project.id);
  assert.equal(
    (
      await page.request.put(`${url}/api/settings/models`, {
        data: {
          providers: {
            fixture: {
              api_key: 'test-secret',
              models: { coding: { protocol: 'openai', context_window: 8192, options: { temperature: 0.2 } } },
            },
          },
        },
      })
    ).status(),
    204,
  );
  assert.equal(
    (
      await page.request.put(`${url}/api/settings/extensions`, {
        data: { mcp_servers: [], disabled_skills: [] },
      })
    ).status(),
    204,
  );
  await page.goto(url);
  await waitForApp(page);
  assert.equal(await page.evaluate(() => typeof crypto.randomUUID), 'undefined');
  assert.equal(await page.locator('#refresh-projects, #toggle-terminal').count(), 0);
  await page.locator('#show-settings').click();
  await page.locator('#settings-dialog').waitFor();
  await page.locator('#close-settings').click();
  await page.locator('#settings-dialog').waitFor({ state: 'hidden' });

  await page.locator('#show-commands').focus();
  await page.keyboard.press('Control+k');
  await page.locator('#command-palette').waitFor();
  await page.waitForFunction(() => document.querySelector('#command-search') === document.activeElement);
  for (let i = 0; i < 4; i++) {
    await page.keyboard.press('Escape');
    await page.locator('#command-palette').waitFor({ state: 'hidden' });
    await page.getByRole('tab', { name: '信息', exact: true }).click({ button: 'right' });
    await page.locator('#context-menu').waitFor();
    await page.keyboard.press('Escape');
    await page.locator('#show-commands').focus();
    await page.keyboard.press('Control+k');
    await page.locator('#command-palette').waitFor();
    await page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
    assert.ok(
      await page.locator('#command-search').evaluate((node) => node === document.activeElement),
      'Menu dismissal must not take focus from the palette',
    );
  }
  await page.locator('#command-search').fill('不存在的命令');
  await page.getByText('没有匹配的命令或会话').waitFor();
  await page.locator('#command-search').fill('模型');
  await page.keyboard.press('Enter');
  await page.locator('#settings-dialog').waitFor();
  assert.equal(
    await page.getByRole('tab', { name: '模型管理', exact: true }).getAttribute('aria-selected'),
    'true',
  );
  assert.equal(await page.locator('.settings-panel:not([hidden])').count(), 1);
  const group = (name) =>
    page
      .locator('.provider-section')
      .filter({ has: page.locator('.provider-trigger strong').filter({ hasText: new RegExp(`^${name}$`) }) });
  const fixture = group('fixture');
  const fixtureKey = fixture.getByRole('textbox', { name: '供应商 API 密钥', exact: true });
  const workspaceSize = await page
    .locator('.project-label')
    .first()
    .evaluate((node) => getComputedStyle(node).fontSize);
  for (const control of [
    page.getByRole('tab', { name: '模型管理', exact: true }),
    fixture.locator('.provider-trigger'),
    fixtureKey,
    page.getByRole('button', { name: '保存模型配置', exact: true }),
  ]) {
    assert.equal(
      await control.evaluate((node) => getComputedStyle(node).fontSize),
      workspaceSize,
      'Settings UI uses the workspace label scale rather than conversation body text',
    );
  }
  assert.equal(await fixtureKey.inputValue(), '');
  const keyDescriptionId = await fixtureKey.getAttribute('aria-describedby');
  assert.ok(keyDescriptionId, 'Key retention guidance remains associated with the field after typing');
  assert.ok((await page.locator(`[id="${keyDescriptionId}"]`).textContent()).includes('已配置密钥'));
  await fixture.locator('.settings-item-trigger').click();
  const fixtureWindow = fixture.getByRole('spinbutton', { name: '模型上下文窗口', exact: true });
  assert.equal(await fixtureWindow.inputValue(), '8192');
  await fixtureWindow.fill('');
  assert.equal(await fixtureWindow.inputValue(), '');
  await page.getByRole('button', { name: '添加供应商', exact: true }).click();
  await page
    .locator('.provider-section')
    .last()
    .getByRole('textbox', { name: '供应商名称', exact: true })
    .fill('gateway');
  const gateway = group('gateway');
  const trigger = gateway.locator('.provider-trigger');
  assert.equal(await trigger.getAttribute('aria-expanded'), 'true');
  assert.equal(
    await fixture.locator('.provider-trigger').getAttribute('aria-expanded'),
    'true',
    'Providers expand independently',
  );
  assert.equal(
    (await (await page.request.get(`${url}/api/settings/models`)).json()).gateway,
    undefined,
    'Adding a row does not submit the form',
  );
  await gateway
    .getByRole('textbox', { name: '供应商 API 地址', exact: true })
    .fill('https://example.invalid');
  const key = gateway.getByRole('textbox', { name: '供应商 API 密钥', exact: true });
  await key.fill('gateway-secret');
  for (const provider of [fixture, gateway]) {
    const modelList = provider.locator('.model-list');
    const heading = modelList.getByRole('heading', { name: '模型', exact: true });
    assert.equal(await heading.count(), 1, 'Each provider has a model list heading');
    for (const name of ['拉取模型', '添加模型']) {
      const action = modelList.getByRole('button', { name, exact: true });
      assert.equal(await action.count(), 1, 'Model actions belong to the provider’s model list');
      assert.equal(
        await heading.locator('..').getByRole('button', { name, exact: true }).count(),
        1,
        'Fetch and add actions share the model list heading, not the provider heading or list footer',
      );
    }
  }
  await gateway.locator('.model-list').getByRole('button', { name: '添加模型', exact: true }).click();
  const model = gateway.locator('.model-editor').first();
  const id = model.getByRole('textbox', { name: '模型 ID', exact: true });
  await id.fill('original-model');
  assert.equal(
    await id.evaluate((node) => node === document.activeElement),
    true,
    'Editing identity preserves focus',
  );
  const displayName = model.getByRole('textbox', { name: '模型显示名称', exact: true });
  const protocol = model.locator('button[aria-label="模型协议"]');
  const contextWindow = model.getByRole('spinbutton', { name: '模型上下文窗口', exact: true });
  const modelAdvanced = model.getByRole('button', { name: '高级设置', exact: true });
  const modelTitle = model.locator('.settings-item-trigger');
  const endpointHint = modelTitle.getByText('已覆盖请求地址', { exact: true });
  assert.equal(await modelAdvanced.getAttribute('aria-expanded'), 'false');
  assert.equal(await model.getByRole('textbox', { name: '模型请求地址', exact: true }).count(), 0);
  assert.equal(await endpointHint.count(), 0, 'Models without an endpoint have no override hint');
  await id.focus();
  for (const control of [displayName, protocol, contextWindow, modelAdvanced]) {
    await page.keyboard.press('Tab');
    assert.equal(
      await control.evaluate((node) => node === document.activeElement),
      true,
      'Common model fields precede advanced settings in keyboard order',
    );
  }
  await displayName.fill('编码模型');
  await chooseOption(protocol, 'OpenAI Responses');
  await modelAdvanced.click();
  assert.equal(await modelAdvanced.getAttribute('aria-expanded'), 'true');
  const endpoint = model.getByRole('textbox', { name: '模型请求地址', exact: true });
  const options = model.getByRole('textbox', { name: '模型参数', exact: true });
  assert.equal(await model.getByText('请求地址覆盖', { exact: true }).isVisible(), true);
  await modelAdvanced.focus();
  for (const control of [endpoint, options]) {
    await page.keyboard.press('Tab');
    assert.equal(
      await control.evaluate((node) => node === document.activeElement),
      true,
      'Advanced settings expose the endpoint before JSON parameters',
    );
  }
  const customEndpoint = 'https://gateway.example/custom/responses?version=1';
  await endpoint.fill(customEndpoint);
  assert.equal(await endpointHint.isVisible(), true);
  assert.equal(await endpointHint.getAttribute('title'), customEndpoint);
  await endpoint.fill('');
  assert.equal(await endpointHint.count(), 0, 'Clearing the endpoint removes the override hint');
  await endpoint.fill(customEndpoint);
  const endpointNode = await endpoint.elementHandle();
  const optionsNode = await options.elementHandle();
  await modelAdvanced.focus();
  await page.keyboard.press('Enter');
  assert.equal(await modelAdvanced.getAttribute('aria-expanded'), 'false');
  assert.ok(
    await endpointNode.evaluate((node, value) => node.isConnected && node.value === value, customEndpoint),
    'Collapsing advanced settings keeps the endpoint node and draft mounted',
  );
  assert.ok(await optionsNode.evaluate((node) => node.isConnected));
  assert.equal(await endpointNode.isVisible(), false);
  assert.equal(await optionsNode.isVisible(), false);
  assert.equal(
    await endpointHint.isVisible(),
    true,
    'The override hint remains visible outside advanced settings',
  );
  assert.equal(await endpointHint.getAttribute('title'), customEndpoint);
  await page.keyboard.press('Space');
  assert.equal(await modelAdvanced.getAttribute('aria-expanded'), 'true');
  assert.equal(await endpoint.evaluate((node, original) => node === original, endpointNode), true);
  assert.equal(await endpoint.inputValue(), customEndpoint);
  await modelAdvanced.click();
  await contextWindow.fill('32000');
  assert.equal(await contextWindow.inputValue(), '32000', 'Tokens are not locale-formatted');
  await contextWindow.focus();
  await page.keyboard.press('ArrowUp');
  assert.equal(await contextWindow.inputValue(), '32001');
  await page.mouse.move((await contextWindow.boundingBox()).x + 5, (await contextWindow.boundingBox()).y + 5);
  await page.mouse.wheel(0, -100);
  assert.equal(await contextWindow.inputValue(), '32001', 'Scrolling does not change tokens');
  await page.keyboard.press('ArrowDown');
  assert.equal(await contextWindow.inputValue(), '32000');
  await contextWindow.fill('1');
  await page.keyboard.press('ArrowDown');
  assert.equal(await contextWindow.inputValue(), '1', 'Keyboard stepping respects the minimum');
  await contextWindow.fill('0');
  const modelIdNode = await id.elementHandle();
  await model.locator('.settings-item-trigger').click();
  assert.ok(await modelIdNode.evaluate((node) => node.isConnected), 'Collapsed model fields remain mounted');
  assert.equal(await endpointHint.isVisible(), true, 'Collapsed models still identify endpoint overrides');
  assert.equal(await endpointHint.getAttribute('title'), customEndpoint);
  await page.getByRole('button', { name: '保存模型配置', exact: true }).click();
  await page.getByText('gateway/original-model 的上下文窗口必须是正整数。', { exact: true }).waitFor();
  await model.locator('.settings-item-trigger').click();
  await contextWindow.fill('1.5');
  await page.getByRole('button', { name: '保存模型配置', exact: true }).click();
  await page.getByText('gateway/original-model 的上下文窗口必须是正整数。', { exact: true }).waitFor();
  await contextWindow.fill('32000');
  await modelAdvanced.click();
  assert.equal(
    await endpoint.inputValue(),
    customEndpoint,
    'Reopening advanced settings preserves the endpoint',
  );
  await options.fill('{broken');
  await page.getByRole('button', { name: '保存模型配置', exact: true }).click();
  await page.locator('.models-settings [role=alert]').waitFor();
  await options.fill('{"reasoning":{"effort":"high"}}');
  await endpoint.fill('not-a-url');
  await page.getByRole('button', { name: '保存模型配置', exact: true }).click();
  await page.getByText(/invalid model endpoint/).waitFor();
  assert.equal(
    (await (await page.request.get(`${url}/api/settings/models`)).json()).gateway,
    undefined,
    'An invalid endpoint does not replace the saved model configuration',
  );
  await endpoint.fill(customEndpoint);
  await id.fill('renamed-model');
  await gateway.locator('.model-list').getByRole('button', { name: '添加模型', exact: true }).click();
  const second = gateway.locator('.model-editor').nth(1);
  await second.getByRole('textbox', { name: '模型 ID', exact: true }).fill('renamed-model');
  await page.getByRole('button', { name: '保存模型配置', exact: true }).click();
  await page.getByText('gateway 的模型 ID 不能重复。', { exact: true }).waitFor();
  await second.getByRole('textbox', { name: '模型 ID', exact: true }).fill('manual-model');
  await second.getByRole('textbox', { name: '模型显示名称', exact: true }).fill('手动模型');
  assert.equal(
    await second.locator('.settings-item-trigger').getByText('已覆盖请求地址', { exact: true }).count(),
    0,
    'A model without an override does not inherit another model’s hint',
  );
  await chooseOption(second.locator('button[aria-label="模型协议"]'), 'OpenAI Responses');
  const draftNode = await options.elementHandle();
  await trigger.focus();
  await page.keyboard.press('Enter');
  assert.ok(
    await draftNode.evaluate((node) => node.isConnected),
    'Collapsed provider keeps nested drafts mounted',
  );
  assert.equal(await trigger.getAttribute('aria-expanded'), 'false');
  assert.equal(await fixture.locator('.provider-trigger').getAttribute('aria-expanded'), 'true');
  await page.keyboard.press('Space');
  assert.equal(
    await options.inputValue(),
    '{"reasoning":{"effort":"high"}}',
    'Collapse keeps unsaved drafts',
  );
  assert.equal(await key.inputValue(), 'gateway-secret');
  await page.route('**/api/settings/models/discover', (route) =>
    route.fulfill({
      json: [{ id: 'remote-model' }, ...Array.from({ length: 24 }, (_, i) => ({ id: `remote-${i}` }))],
    }),
  );
  await gateway.locator('.model-list').getByRole('button', { name: '拉取模型', exact: true }).click();
  await chooseOption(gateway.locator('button[aria-label="拉取协议"]'), 'OpenAI Responses');
  await gateway.locator('.model-list').getByRole('button', { name: '拉取模型', exact: true }).click();
  const remoteList = gateway.locator('.remote-model-list');
  await remoteList.getByRole('button', { name: '添加', exact: true }).last().waitFor();
  const beforeScroll = await remoteList.evaluate((node) => ({
    width: node.clientWidth,
    height: node.clientHeight,
    contentHeight: node.scrollHeight,
    scrollbar: getComputedStyle(node).scrollbarWidth,
  }));
  assert.ok(beforeScroll.contentHeight > beforeScroll.height && beforeScroll.height <= 240);
  assert.equal(beforeScroll.scrollbar, 'none');
  await remoteList.focus();
  await page.keyboard.press('PageDown');
  await page.waitForFunction(() => document.querySelector('.remote-model-list').scrollTop > 0);
  assert.equal(await remoteList.evaluate((node) => node.clientWidth), beforeScroll.width);
  assert.equal(await remoteList.locator('..').locator('.scroll-track').isVisible(), true);
  await remoteList.getByRole('button', { name: '添加', exact: true }).first().click();
  assert.match(await trigger.textContent(), /3 个模型/);
  await page.getByRole('tab', { name: '快捷键', exact: true }).click();
  assert.equal(await page.locator('.settings-panels').evaluate((node) => node.scrollTop), 0);
  await page.getByRole('tab', { name: '模型管理', exact: true }).click();
  assert.equal(await options.inputValue(), '{"reasoning":{"effort":"high"}}');
  assert.equal(await endpoint.inputValue(), customEndpoint, 'Changing settings tabs preserves the endpoint');
  const peer = await page.context().newPage();
  const peerModelRequests = observeModelRequests(peer);
  await peer.goto(url);
  await waitForApp(peer);
  await peer.locator('.model-trigger').waitFor();
  const peerRequestsBeforeSave = peerModelRequests.count;
  const requestsBeforeSave = modelRequests.count;
  const refreshedCatalog = modelRequests.nextCatalog();
  await page.getByRole('button', { name: '保存模型配置', exact: true }).click();
  await page.getByText('模型配置已保存并生效。', { exact: true }).waitFor();
  assert.ok((await refreshedCatalog).choices.some((model) => model.id === 'gateway/renamed-model'));
  assert.equal(
    modelRequests.count,
    requestsBeforeSave + 1,
    'Saving model configuration explicitly refreshes this page’s model catalog without a broadcast',
  );
  const saved = await (await page.request.get(`${url}/api/settings/models`)).json();
  assert.equal(saved.fixture.models.coding.context_window, null);
  assert.equal(saved.gateway.has_api_key, true);
  assert.equal(saved.gateway.api_key, undefined);
  assert.equal(saved.gateway.models['renamed-model'].context_window, 32000);
  assert.equal(saved.gateway.models['manual-model'].context_window, null);
  assert.equal(saved.gateway.models['renamed-model'].protocol, 'openai-responses');
  assert.equal(saved.gateway.models['renamed-model'].endpoint, customEndpoint);
  assert.equal(saved.gateway.models['manual-model'].endpoint ?? null, null);
  assert.deepEqual(saved.gateway.models['renamed-model'].options, { reasoning: { effort: 'high' } });
  assert.equal(saved.gateway.models['renamed-model'].name, '编码模型');
  assert.equal(saved.gateway.models['original-model'], undefined);
  assert.equal(saved.gateway.models['remote-model'].protocol, 'openai-responses');
  assert.equal(await key.inputValue(), '');
  const liveModels = await rpcCall(url, 'model/list');
  assert.ok(
    liveModels.choices.some((m) => m.id === 'gateway/renamed-model' && m.name === '编码模型'),
    'The host catalog changes without restarting',
  );
  await id.fill('edited-model');
  await model.getByRole('textbox', { name: '模型显示名称', exact: true }).fill('编码模型更新');
  const editedCatalog = modelRequests.nextCatalog();
  await page.getByRole('button', { name: '保存模型配置', exact: true }).click();
  await page.getByText('模型配置已保存并生效。', { exact: true }).waitFor();
  assert.ok((await editedCatalog).choices.some((model) => model.id === 'gateway/edited-model'));
  assert.equal(
    modelRequests.count,
    requestsBeforeSave + 2,
    'Each successful save refreshes the local catalog',
  );
  const renamed = await (await page.request.get(`${url}/api/settings/models`)).json();
  assert.equal(renamed.gateway.models['renamed-model'], undefined);
  assert.equal(renamed.gateway.models['edited-model'].endpoint, customEndpoint);
  assert.equal(
    renamed.gateway.models['edited-model'].name,
    '编码模型更新',
    'Saved model IDs and names remain editable',
  );
  await peer.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  assert.equal(
    peerModelRequests.count,
    peerRequestsBeforeSave,
    'Saving configuration does not proactively refresh another page’s model catalog',
  );
  assert.equal(
    peerModelRequests.catalog.choices.some((model) => model.id.startsWith('gateway/')),
    false,
    'The peer retains its catalog until it opens the model selector',
  );
  await peer.locator('.model-trigger').click();
  await peer.getByRole('option').filter({ hasText: '编码模型更新' }).waitFor();
  assert.equal(
    peerModelRequests.count,
    peerRequestsBeforeSave + 1,
    'Opening the peer selector reloads models',
  );
  await peer.close();
  await model.locator('.settings-item-trigger').click();
  await second.locator('.settings-item-trigger').click();
  await page.screenshot({ path: new URL('settings-models.png', artifacts).pathname });

  await page.getByRole('tab', { name: '扩展', exact: true }).click();
  const unsavedExtensions = page.locator('#settings-dialog').getByText('有未保存的更改', { exact: true });
  const extensionsFooter = page.locator('#settings-dialog .settings-footer');
  const saveExtensions = extensionsFooter.getByRole('button', { name: '保存扩展配置', exact: true });
  assert.equal(await extensionsFooter.locator('.settings-save[data-docked]').count(), 1);
  assert.equal(
    await saveExtensions.evaluate((node) => node.form?.id === 'extensions-form' && !node.form.contains(node)),
    true,
    'The docked save button remains associated with the extensions form outside its DOM subtree',
  );
  assert.equal(await unsavedExtensions.count(), 0, 'Loaded extensions have no unsaved changes');
  const skillsTab = page.getByRole('tab', { name: /^Skills \d+$/ });
  const mcpTab = page.getByRole('tab', { name: /^MCP \d+$/ });
  assert.equal(await skillsTab.getAttribute('aria-selected'), 'true');
  await skillsTab.focus();
  await page.keyboard.press('ArrowRight');
  assert.equal(
    await mcpTab.getAttribute('aria-selected'),
    'true',
    'Extension tabs support horizontal arrow navigation',
  );
  await page.getByRole('button', { name: '添加 MCP', exact: true }).click();
  await unsavedExtensions.waitFor();
  assert.equal(
    await page.getByRole('switch', { name: '启用 MCP 新服务', exact: true }).isChecked(),
    true,
    'New MCP services expose an accessible enable switch',
  );
  await page.getByText('导入 MCP 配置', { exact: true }).click();
  await page
    .getByRole('textbox', { name: '导入 MCP 配置 JSON', exact: true })
    .fill(JSON.stringify({ mcpServers: { 'imported-server': { command: 'example-mcp' } } }));
  await page.getByRole('button', { name: '导入配置', exact: true }).click();
  const imported = page.locator('.mcp-setting').filter({ hasText: 'imported-server' });
  await imported.waitFor();
  assert.equal(await page.locator('.mcp-setting').count(), 2, 'Imported and new MCP rows stay distinct');
  const importedTrigger = imported.getByRole('button', { name: /^(展开|收起) imported-server 详情$/ });
  assert.equal(await imported.getByRole('button', { name: '移除 MCP', exact: true }).isVisible(), false);
  await importedTrigger.locator('strong').click();
  assert.equal(await importedTrigger.getAttribute('aria-expanded'), 'true');
  await imported.getByRole('button', { name: '移除 MCP', exact: true }).click();
  const server = page.locator('.mcp-setting').first();
  await server.getByRole('textbox', { name: 'MCP 名称', exact: true }).fill('test-server');
  const serverTrigger = server.getByRole('button', { name: /^(展开|收起) test-server 详情$/ });
  assert.equal(await serverTrigger.locator('strong').textContent(), 'test-server');
  assert.equal(await serverTrigger.getByRole('textbox').count(), 0, 'MCP row headings are static titles');
  await server.getByRole('textbox', { name: 'MCP 启动命令', exact: true }).fill('npx');
  assert.equal(await unsavedExtensions.isVisible(), true, 'MCP edits remain visibly unsaved');
  const serverSwitch = server.getByRole('switch', { name: '启用 MCP test-server', exact: true });
  const serverControl = serverSwitch.locator('..').locator('[aria-hidden="true"]');
  const advanced = server.locator('.settings-advanced-trigger');
  await advanced.click();
  await server.getByRole('textbox', { name: 'MCP 参数', exact: true }).fill('["-y","example-mcp"]');
  const serverDraft = await server.getByRole('textbox', { name: 'MCP 参数', exact: true }).elementHandle();
  await advanced.focus();
  await page.keyboard.press('Enter');
  assert.equal(await advanced.getAttribute('aria-expanded'), 'false');
  assert.ok(await serverDraft.evaluate((node) => node.isConnected && node.value === '["-y","example-mcp"]'));
  assert.equal(await serverDraft.isVisible(), false, 'Advanced fields stay mounted but hidden');
  await page.keyboard.press('Space');
  assert.equal(await advanced.getAttribute('aria-expanded'), 'true');
  assert.ok(await serverDraft.isVisible());
  await serverSwitch.focus();
  await page.keyboard.press('Space');
  assert.equal(await serverSwitch.isChecked(), false);
  await serverControl.locator(':scope > span').click();
  assert.equal(await serverSwitch.isChecked(), true, 'Clicking the MCP switch control toggles once');
  await serverControl.locator(':scope > span > *').click();
  assert.equal(await serverSwitch.isChecked(), false, 'Clicking the MCP switch thumb toggles once');
  assert.equal(await serverSwitch.evaluate((node) => node === document.activeElement), true);
  assert.equal(
    await serverTrigger.getAttribute('aria-expanded'),
    'true',
    'Changing MCP enablement does not collapse its configuration',
  );
  await serverTrigger.locator('strong').click();
  assert.equal(await serverTrigger.getAttribute('aria-expanded'), 'false');
  assert.equal(await serverSwitch.isChecked(), false, 'Clicking an MCP name does not toggle enablement');
  assert.equal(await server.getByRole('button', { name: '移除 MCP', exact: true }).isVisible(), false);
  assert.ok(await serverDraft.evaluate((node) => node.isConnected && node.value === '["-y","example-mcp"]'));
  await serverTrigger.focus();
  await page.keyboard.press('Enter');
  assert.equal(await serverTrigger.getAttribute('aria-expanded'), 'true');
  assert.equal(await serverDraft.evaluate((node) => node === document.getElementById(node.id)), true);
  await page.keyboard.press('Space');
  assert.equal(await serverTrigger.getAttribute('aria-expanded'), 'false');
  assert.ok(await serverDraft.evaluate((node) => node.isConnected && node.value === '["-y","example-mcp"]'));
  await serverTrigger.click();
  assert.equal(
    await server
      .getByRole('textbox', { name: 'MCP 参数', exact: true })
      .evaluate((node, original) => node === original, serverDraft),
    true,
  );
  await serverTrigger.click();
  assert.equal(
    await server.getByRole('textbox', { name: 'MCP 启动命令', exact: true }).isVisible(),
    false,
    'MCP rows show names until expanded',
  );
  await skillsTab.click();
  assert.ok(await serverDraft.evaluate((node) => node.isConnected && node.value === '["-y","example-mcp"]'));
  assert.equal(await serverDraft.isVisible(), false, 'Inactive MCP tab stays mounted but hidden');
  const firstSkill = page.locator('.skill-setting').first();
  await firstSkill.waitFor();
  const skillName = (await firstSkill.locator('strong').textContent()).trim();
  const skill = page.locator('.skill-setting').filter({ has: page.getByText(skillName, { exact: true }) });
  const skillSwitch = skill.getByRole('switch', { name: `启用技能 ${skillName}`, exact: true });
  const skillControl = skillSwitch.locator('..').locator('[aria-hidden="true"]');
  const expandSkill = skill.getByRole('button', { name: `展开 ${skillName} 详情`, exact: true });
  const collapseSkill = skill.getByRole('button', { name: `收起 ${skillName} 详情`, exact: true });
  assert.equal(await skill.locator('.skill-description').isVisible(), false);
  assert.equal(
    await skill.locator('.skill-summary').isVisible(),
    true,
    'Skill summaries are visible without opening details',
  );
  assert.deepEqual(
    await skill.locator('.skill-summary').evaluate((node) => {
      const style = getComputedStyle(node);
      return [style.whiteSpace, style.overflow, style.textOverflow];
    }),
    ['nowrap', 'hidden', 'ellipsis'],
    'Skill summaries occupy one line and truncate with an ellipsis',
  );
  assert.equal(await expandSkill.locator('strong').textContent(), skillName);
  assert.equal(await expandSkill.locator('.skill-summary').count(), 1);
  assert.equal(
    await expandSkill.getByRole('switch').count(),
    0,
    'The enable switch is outside the disclosure',
  );
  assert.equal(
    await skill.getByRole('button', { name: /^(展开|收起) .+ 描述$/ }).count(),
    0,
    'Skill details use the name and summary trigger, not a separate description button',
  );
  const skillDescription = await skill.locator('.skill-description').elementHandle();
  assert.ok(skillDescription, 'Collapsed skill details remain mounted');
  const skillEnabled = await skillSwitch.isChecked();
  await skill.locator('strong').click();
  assert.equal(await collapseSkill.getAttribute('aria-expanded'), 'true');
  assert.equal(await skill.locator('.skill-description').isVisible(), true);
  assert.equal(await skillSwitch.isChecked(), skillEnabled, 'Clicking a skill name only expands details');
  await skill.locator('.skill-summary').click();
  assert.equal(await expandSkill.getAttribute('aria-expanded'), 'false');
  assert.equal(await skill.locator('.skill-description').isVisible(), false);
  assert.equal(
    await skillSwitch.isChecked(),
    skillEnabled,
    'Clicking a skill summary only collapses details',
  );
  await expandSkill.focus();
  await page.keyboard.press('Enter');
  assert.equal(await collapseSkill.getAttribute('aria-expanded'), 'true');
  assert.equal(
    await skillSwitch.isChecked(),
    skillEnabled,
    'Expanding the description does not change skill enablement',
  );
  assert.ok(await skillDescription.evaluate((node) => node.isConnected));
  assert.equal(await skill.locator('.skill-description').isVisible(), true);
  await skillSwitch.focus();
  await page.keyboard.press('Space');
  assert.equal(await skillSwitch.isChecked(), false);
  await skillControl.locator(':scope > span').click();
  assert.equal(await skillSwitch.isChecked(), true, 'Clicking the skill switch control toggles once');
  await skillControl.locator(':scope > span > *').click();
  assert.equal(await skillSwitch.isChecked(), false, 'Clicking the skill switch thumb toggles once');
  assert.equal(await skillSwitch.evaluate((node) => node === document.activeElement), true);
  assert.equal(await unsavedExtensions.isVisible(), true, 'Skill switches expose unsaved changes');
  assert.equal(
    await collapseSkill.getAttribute('aria-expanded'),
    'true',
    'Changing skill enablement does not collapse its description',
  );
  assert.equal(
    await skill.locator('.skill-summary').isVisible(),
    true,
    'Expanded descriptions keep the single-line summary in the header',
  );
  await collapseSkill.focus();
  await page.keyboard.press('Space');
  assert.equal(await expandSkill.getAttribute('aria-expanded'), 'false');
  assert.equal(await skill.locator('.skill-summary').isVisible(), true);
  assert.equal(await skillDescription.isVisible(), false);
  assert.equal(await skillSwitch.isChecked(), false, 'Collapsing descriptions does not enable skills');
  await skill.locator('.skill-summary').click();
  assert.equal(await collapseSkill.getAttribute('aria-expanded'), 'true');
  assert.equal(await skillSwitch.isChecked(), false, 'Disabled skills can still expand their details');
  assert.ok(await skillDescription.evaluate((node) => node.isConnected));
  assert.equal(
    await skill
      .locator('.skill-description')
      .evaluate((node, original) => node === original, skillDescription),
    true,
    'Expanding a disabled skill preserves its description node',
  );
  const skillNode = await skill.elementHandle();
  await mcpTab.click();
  await serverTrigger.click();
  assert.equal(await serverDraft.isVisible(), true);
  assert.equal(await serverDraft.evaluate((node) => node.value), '["-y","example-mcp"]');
  assert.equal(await serverSwitch.isChecked(), false);
  await skillsTab.click();
  assert.ok(await skillNode.evaluate((node) => node.isConnected));
  assert.equal(await skillSwitch.isChecked(), false);
  assert.equal(
    await skillDescription.isVisible(),
    true,
    'Tab switching preserves skill expansion and enablement drafts',
  );
  const saveExtensionsNode = await saveExtensions.elementHandle();
  for (const category of ['模型管理', '快捷键']) {
    await page.getByRole('tab', { name: category, exact: true }).click();
    assert.equal(
      await extensionsFooter.isVisible(),
      false,
      'Other settings categories hide the extensions footer',
    );
    assert.equal(await saveExtensionsNode.isVisible(), false);
    assert.ok(await saveExtensionsNode.evaluate((node) => node.isConnected));
    assert.equal(await unsavedExtensions.isVisible(), false);
    await page.getByRole('tab', { name: '扩展', exact: true }).click();
    assert.equal(await extensionsFooter.isVisible(), true);
    assert.equal(
      await unsavedExtensions.isVisible(),
      true,
      'Changing settings categories preserves dirty state',
    );
    assert.equal(
      await saveExtensions.evaluate((node, original) => node === original, saveExtensionsNode),
      true,
      'Returning to extensions preserves the docked save button node',
    );
    assert.ok(await skillNode.evaluate((node) => node.isConnected));
    assert.equal(await skillSwitch.isChecked(), false);
    assert.equal(await skillDescription.isVisible(), true);
  }
  let finishSave;
  const saving = new Promise((resolve) => {
    finishSave = resolve;
  });
  let extensionSaveRequests = 0;
  const holdSave = async (route) => {
    if (route.request().method() === 'PUT') {
      extensionSaveRequests++;
      await saving;
    }
    await route.continue();
  };
  await page.route('**/api/settings/extensions', holdSave);
  await saveExtensions.click();
  try {
    await page.waitForFunction(
      () => document.querySelector('.extensions-settings form')?.getAttribute('aria-busy') === 'true',
    );
    assert.equal(await unsavedExtensions.isVisible(), true, 'Pending changes remain visible while saving');
    assert.equal(await page.getByRole('button', { name: '正在保存…', exact: true }).isDisabled(), true);
    assert.equal(await page.locator('.extensions-settings fieldset').evaluate((node) => node.disabled), true);
    assert.equal(await collapseSkill.isDisabled(), true, 'Saving also disables skill disclosure triggers');
    assert.equal(
      await server
        .getByRole('button', { name: /^(展开|收起) test-server 详情$/, includeHidden: true })
        .isDisabled(),
      true,
      'Saving disables MCP disclosure triggers through the parent fieldset',
    );
    for (const enableSwitch of [
      server.getByRole('switch', { name: '启用 MCP test-server', exact: true, includeHidden: true }),
      skillSwitch,
    ]) {
      assert.equal(await enableSwitch.isDisabled(), true, 'Saving disables extension switches');
      await enableSwitch.locator('..').locator('[aria-hidden="true"]').dispatchEvent('click');
      assert.equal(await enableSwitch.isChecked(), false, 'Disabled control clicks cannot change the draft');
    }
  } finally {
    finishSave();
  }
  await page.getByText('扩展配置已保存，后续执行立即使用新配置。', { exact: true }).waitFor();
  assert.equal(await unsavedExtensions.count(), 0, 'Saving clears the unsaved changes hint');
  assert.equal(
    extensionSaveRequests,
    1,
    'The docked save button submits one extensions PUT after category changes',
  );
  await page.unroute('**/api/settings/extensions', holdSave);
  const extensions = await (await page.request.get(`${url}/api/settings/extensions`)).json();
  assert.deepEqual(extensions.mcp_servers[0].args, ['-y', 'example-mcp']);
  assert.equal(extensions.mcp_servers[0].enabled, false);
  assert.ok(extensions.disabled_skills.includes(skillName));
  const repository = join(directory, 'skill-source');
  await mkdir(join(repository, 'browser-installed-skill'), { recursive: true });
  await writeFile(
    join(repository, 'browser-installed-skill', 'SKILL.md'),
    '---\nname: browser-installed-skill\ndescription: Installed from a local Git repository\n---\nFixture instructions\n',
  );
  for (const args of [
    ['init'],
    ['add', '.'],
    [
      '-c',
      'user.name=Fixture',
      '-c',
      'user.email=fixture@example.invalid',
      '-c',
      'core.hooksPath=/dev/null',
      'commit',
      '-m',
      'fixture',
    ],
  ])
    execFileSync('git', args, { cwd: repository, stdio: 'ignore' });
  await page.getByRole('button', { name: '添加技能', exact: true }).click();
  await page.getByRole('textbox', { name: '技能 Git 地址', exact: true }).fill(repository);
  const installerDraft = await page
    .getByRole('textbox', { name: '技能 Git 地址', exact: true })
    .elementHandle();
  await mcpTab.click();
  assert.ok(await installerDraft.evaluate((node) => node.isConnected));
  assert.equal(await installerDraft.isVisible(), false);
  await skillsTab.click();
  assert.equal(
    await installerDraft.evaluate((node) => node.value),
    repository,
    'Git installer drafts survive tab switching',
  );
  assert.equal(await installerDraft.isVisible(), true);
  await chooseOption(page.locator('button[aria-label="技能安装位置"]'), '当前项目');
  await page.getByRole('button', { name: '安装技能', exact: true }).click();
  await page.getByText('已安装 browser-installed-skill，后续执行立即可用。', { exact: true }).waitFor();
  const installed = page.locator('.skill-setting').filter({ hasText: 'browser-installed-skill' });
  await installed.waitFor();
  assert.equal(await installed.locator('.skill-summary').isVisible(), true);
  assert.equal(
    await installed.locator('.skill-summary').textContent(),
    'Installed from a local Git repository',
  );
  const installedTrigger = installed.getByRole('button', {
    name: /^(展开|收起) browser-installed-skill 详情$/,
  });
  assert.equal(await installedTrigger.getAttribute('aria-expanded'), 'false');
  const installedDescription = await installed.locator('.skill-description').elementHandle();
  assert.ok(installedDescription, 'Short skill descriptions remain mounted while collapsed');
  assert.equal(await installedDescription.isVisible(), false);
  await installedTrigger.locator('strong').click();
  assert.equal(await installedTrigger.getAttribute('aria-expanded'), 'true');
  assert.equal(
    await installedDescription.isVisible(),
    true,
    'Short descriptions can expand just like long ones',
  );
  assert.equal(await installed.locator('.skill-summary').isVisible(), true);
  await installed.locator('.skill-summary').click();
  assert.equal(await installedTrigger.getAttribute('aria-expanded'), 'false');
  assert.equal(await installedDescription.isVisible(), false);
  assert.ok(await installedDescription.evaluate((node) => node.isConnected));
  assert.equal(
    await installed
      .getByRole('switch', { name: '启用技能 browser-installed-skill', exact: true })
      .isChecked(),
    true,
  );
  const installedNode = await installed.elementHandle();
  const refreshedSkills = page.waitForResponse(
    (response) =>
      response.request().method() === 'GET' && new URL(response.url()).pathname === '/api/settings/skills',
  );
  await page.getByRole('button', { name: '刷新技能', exact: true }).click();
  await refreshedSkills;
  await page.waitForFunction(
    () => document.querySelector('#extensions-form')?.getAttribute('aria-busy') === 'false',
  );
  assert.ok(
    await installedNode.evaluate((node) => node.isConnected),
    'Refreshing skills preserves installed skill rows',
  );
  await mcpTab.click();
  await skillsTab.click();
  assert.ok(
    await installedNode.evaluate((node) => node.isConnected),
    'Tab switching preserves installed skill rows',
  );
  assert.equal(
    await installed.locator('.skill-summary').isVisible(),
    true,
    'Tab switching keeps short skill descriptions visible',
  );
  await page.screenshot({ path: new URL('settings-extensions.png', artifacts).pathname });
  await page.keyboard.press('Escape');
  await page.locator('#settings-dialog').waitFor({ state: 'hidden' });
  await page.keyboard.press('Control+k');
  await page.locator('#command-search').fill('打开项目');
  await page.keyboard.press('Enter');
  await page.locator('#project-dialog').waitFor();
  await page.locator('#project-directory').fill(directory);
  await page.locator('#save-project').click();
  await page.locator('#project-dialog').waitFor({ state: 'hidden' });
  await clickNewSession(page);
  await page.mouse.move(700, 500);
  await page.getByRole('tooltip').waitFor({ state: 'hidden' });
  await page.locator('#message-input').focus();
  await page.keyboard.press('Control+k');
  await page.waitForFunction(() => document.getElementById('command-search') === document.activeElement);
  await page.keyboard.press('ArrowDown');
  assert.equal(
    await page.locator('#command-search').getAttribute('aria-activedescendant'),
    'command-option-open-project',
  );
  await page.keyboard.press('Escape');
  await page.waitForFunction(() => document.querySelector('#message-input') === document.activeElement);
  await page.keyboard.press('Control+k');
  await page.locator('#command-search').fill('显示 / 隐藏终端');
  await page.keyboard.press('Enter');
  await page.locator('.terminal-dock').waitFor();
  await page.keyboard.press('Control+Backquote');

  for (const size of [
    { width: 1440, height: 960 },
    { width: 375, height: 812 },
    { width: 320, height: 568 },
    { width: 812, height: 375 },
  ]) {
    await page.setViewportSize(size);
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await page.keyboard.press('Control+,');
    await page.locator('#settings-dialog').waitFor();
    for (const name of ['外观', '快捷键', '模型管理', '扩展']) {
      await page.getByRole('tab', { name, exact: true }).click();
      const geometry = await page.locator('#settings-dialog').evaluate((node) => {
        const box = node.getBoundingClientRect();
        return {
          left: box.left,
          top: box.top,
          right: box.right,
          bottom: box.bottom,
          width: box.width,
          overflow: node.scrollWidth > node.clientWidth,
        };
      });
      assert.ok(
        geometry.left >= 0 &&
          geometry.top >= 0 &&
          geometry.right <= size.width &&
          geometry.bottom <= size.height &&
          !geometry.overflow,
        JSON.stringify(geometry),
      );
      if (size.width === 1440)
        assert.equal(geometry.width, 1120, 'Desktop settings provide more room for configuration');
      assert.equal(
        await page.locator('.settings-panels').evaluate((node) => node.scrollWidth > node.clientWidth),
        false,
        'Settings content must fit the viewport',
      );
      if (name === '模型管理') {
        if (size.width === 1440) {
          const savedModel = gateway.locator('.model-editor').first();
          const savedTitle = savedModel.locator('.settings-item-trigger');
          const savedHint = savedTitle.getByText('已覆盖请求地址', { exact: true });
          await savedHint.waitFor();
          assert.equal(await savedHint.isVisible(), true, 'Reopened settings show saved endpoint overrides');
          assert.equal(await savedHint.getAttribute('title'), customEndpoint);
          await savedTitle.click();
          const savedAdvanced = savedModel.getByRole('button', { name: '高级设置', exact: true });
          assert.equal(await savedAdvanced.getAttribute('aria-expanded'), 'false');
          assert.equal(
            await savedModel.getByRole('textbox', { name: '模型请求地址', exact: true }).count(),
            0,
          );
          await savedAdvanced.click();
          assert.equal(
            await savedModel.getByRole('textbox', { name: '模型请求地址', exact: true }).inputValue(),
            customEndpoint,
            'Saved endpoints remain accessible inside advanced settings after reopening the dialog',
          );
          assert.equal(
            await savedModel.getByRole('textbox', { name: '模型参数', exact: true }).inputValue(),
            JSON.stringify({ reasoning: { effort: 'high' } }, null, 2),
          );
          await savedAdvanced.click();
          assert.equal(await savedHint.isVisible(), true);
          await savedTitle.click();
        }
        const model = page.locator('.model-editor').first();
        await model.locator('.settings-item-trigger').focus();
        await page.keyboard.press('Space');
        assert.equal(await model.locator('.settings-item-trigger').getAttribute('aria-expanded'), 'true');
        assert.equal(
          await page.locator('.settings-panels').evaluate((node) => node.scrollWidth > node.clientWidth),
          false,
          'Expanded fields fit the viewport',
        );
        await page.keyboard.press('Space');
      }
      if (name === '扩展') {
        await mcpTab.click();
        const server = page.locator('.mcp-setting').first();
        const serverTrigger = server.getByRole('button', { name: /^(展开|收起) test-server 详情$/ });
        await serverTrigger.click();
        await server.locator('.settings-advanced-trigger').click();
        assert.equal(
          await page.locator('.settings-panels').evaluate((node) => node.scrollWidth > node.clientWidth),
          false,
          'Expanded MCP fields fit the viewport',
        );
        await skillsTab.click();
        const firstSkill = page.locator('.skill-setting').first();
        await firstSkill.waitFor();
        const name = (await firstSkill.locator('strong').textContent()).trim();
        const skill = page.locator('.skill-setting').filter({ has: page.getByText(name, { exact: true }) });
        const enableSwitch = skill.getByRole('switch', { name: `启用技能 ${name}`, exact: true });
        const enabled = await enableSwitch.isChecked();
        await skill.getByRole('button', { name: `展开 ${name} 详情`, exact: true }).click();
        assert.equal(await skill.locator('.skill-description').isVisible(), true);
        assert.equal(await enableSwitch.isChecked(), enabled);
        assert.equal(
          await page.locator('.settings-panels').evaluate((node) => node.scrollWidth > node.clientWidth),
          false,
          'Expanded skill descriptions and separate enable switches fit the viewport',
        );
        await skill.getByRole('button', { name: `收起 ${name} 详情`, exact: true }).click();
        await page.getByRole('button', { name: '添加技能', exact: true }).click();
        assert.equal(
          await page.locator('.settings-panels').evaluate((node) => node.scrollWidth > node.clientWidth),
          false,
          'Expanded MCP fields and the Git installer fit the viewport',
        );
        await page.getByRole('button', { name: '取消添加技能', exact: true }).click();
        await mcpTab.click();
        await server.locator('.settings-advanced-trigger').click();
        await serverTrigger.click();
        await skillsTab.click();
      }
      for (let i = 0; i < 8; i++) {
        await page.keyboard.press('Tab');
        await page.waitForFunction(() =>
          document.getElementById('settings-dialog')?.contains(document.activeElement),
        );
      }
    }
    await page.getByRole('tab', { name: '外观', exact: true }).click();
    await chooseOption(page.locator('button[aria-label="配色"]'), '深色');
    await page.getByRole('tab', { name: '模型管理', exact: true }).click();
    await page.screenshot({ path: new URL(`settings-${size.width}-dark.png`, artifacts).pathname });
    await page.getByRole('tab', { name: '扩展', exact: true }).click();
    await page.screenshot({ path: new URL(`extensions-${size.width}-dark.png`, artifacts).pathname });
    await mcpTab.click();
    await page.screenshot({ path: new URL(`extensions-mcp-${size.width}-dark.png`, artifacts).pathname });
    await skillsTab.click();
    await page.getByRole('tab', { name: '外观', exact: true }).click();
    await chooseOption(page.locator('button[aria-label="配色"]'), '浅色');
    await page.getByRole('tab', { name: '模型管理', exact: true }).click();
    await page.screenshot({ path: new URL(`settings-${size.width}-light.png`, artifacts).pathname });
    await page.getByRole('tab', { name: '扩展', exact: true }).click();
    await page.screenshot({ path: new URL(`extensions-${size.width}-light.png`, artifacts).pathname });
    await mcpTab.click();
    await page.screenshot({ path: new URL(`extensions-mcp-${size.width}-light.png`, artifacts).pathname });
    await skillsTab.click();
    await page.keyboard.press('Escape');
    await page.keyboard.press('Control+k');
    await page.locator('#command-palette').waitFor();
    await page.screenshot({ path: new URL(`commands-${size.width}.png`, artifacts).pathname });
    await page.keyboard.press('Control+k');
    await page.locator('#command-palette').waitFor({ state: 'hidden' });
  }
  assert.deepEqual(errors, []);
  console.log(
    'Command search/navigation/focus, global settings, provider/model persistence, masked keys, MCP/skills, modal keyboard isolation and responsive themes passed',
  );
} finally {
  await browser.close();
  if (isolated) {
    await rm(join(directory, '.agents/skills/browser-installed-skill'), { recursive: true, force: true });
    await rm(join(directory, 'skill-source'), { recursive: true, force: true });
  }
}
