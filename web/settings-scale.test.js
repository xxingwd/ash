import assert from 'node:assert/strict';
import { test } from 'node:test';
import { launchBrowser } from './test-fixtures/browser.js';
import { openSettings } from './test-helpers.js';

await test('flat Settings supports direct percentage edits, debounced dragging and narrow layouts', async () => {
  const { browser, page, serve } = await launchBrowser('src/main.tsx');
  try {
    await serve();
    await page.routeWebSocket('**/rpc', (socket) => {
      socket.onMessage((raw) => {
        const call = JSON.parse(raw);
        const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
        switch (call.method) {
          case 'initialize':
            return reply({ instance_id: 'scale-fixture', protocol_version: 25 });
          case 'watch/open':
            assert.deepEqual(call.params, { kind: 'catalog' });
            return reply({ watch_id: '1', seq: '0', bots: [], sessions: [], projects: [] });
          case 'model/defaults':
            return reply({ model: 'fixture/model', child_model: null });
          case 'model/list':
            return reply({ current: 'fixture/model', choices: [] });
          default:
            assert.fail(`Unexpected RPC: ${call.method}`);
        }
      });
    });
    await page.route('**/api/settings/models', (route) => route.fulfill({ json: {} }));
    await page.route('**/api/settings/skills', (route) => route.fulfill({ json: [] }));
    await page.route('**/api/settings/extensions', (route) =>
      route.fulfill({ json: { mcp_servers: [], disabled_skills: [] } }),
    );
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    await page.setViewportSize({ width: 1440, height: 960 });
    await page.goto('https://flat.test/');
    await page.locator('#show-settings').waitFor();
    await openSettings(page);
    await page.getByRole('tab', { name: '模型管理' }).click();
    await page.getByRole('button', { name: '添加供应商' }).click();
    await page.getByText('新供应商', { exact: true }).waitFor();
    await page.getByRole('tab', { name: '扩展' }).click();
    await page.getByRole('tab', { name: /MCP/ }).click();
    await page.getByText('尚未配置 MCP 服务。').waitFor();
    await page.getByRole('tab', { name: '外观' }).click();
    const slider = page.getByRole('slider', { name: '界面缩放', exact: true });
    const percent = page.getByRole('spinbutton', { name: '界面缩放百分比' });
    const sliderValue = () => slider.getAttribute('aria-valuenow');
    const storedScale = () => page.evaluate(() => localStorage.getItem('ash.text-scale'));
    assert.equal(await percent.inputValue(), '100');
    const thumb = await slider.boundingBox();
    const track = await slider.locator('..').boundingBox();
    await page.mouse.move(thumb.x + thumb.width / 2, thumb.y + thumb.height / 2);
    await page.mouse.down();
    await page.mouse.move(thumb.x + thumb.width / 2 + track.width / 4, thumb.y + thumb.height / 2, {
      steps: 4,
    });
    const dragged = Number(await sliderValue());
    assert.ok(Number.isInteger(dragged) && dragged > 100 && dragged < 150);
    assert.equal(await percent.inputValue(), String(dragged));
    assert.equal(await storedScale(), null);
    await page.mouse.up();
    assert.equal(await storedScale(), String(dragged / 100));
    await percent.fill('113');
    assert.equal(await sliderValue(), String(dragged), 'manual drafts must not change the workspace');
    await percent.press('Enter');
    assert.equal(await slider.getAttribute('aria-valuetext'), '113%');
    assert.equal(await storedScale(), '1.13');
    const layout = page.locator('#settings-dialog');
    for (const [width, height] of [
      [1440, 960],
      [375, 812],
      [320, 568],
      [812, 375],
    ]) {
      await page.setViewportSize({ width, height });
      for (const scale of [50, 150]) {
        await percent.fill(String(scale));
        await percent.press('Enter');
        assert.equal(await sliderValue(), String(scale));
        assert.equal(await layout.evaluate((element) => element.scrollWidth > element.clientWidth), false);
        if (width <= 1050) {
          assert.ok((await slider.boundingBox()).height >= 44);
          assert.ok((await percent.boundingBox()).height >= 44);
        }
      }
    }
    await percent.fill('200');
    await percent.blur();
    assert.equal(await percent.inputValue(), '150');
    await page.getByRole('button', { name: '重置界面缩放' }).click();
    assert.equal(await sliderValue(), '100');
    assert.equal(await storedScale(), null);
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});
