import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { makeMessage, mockConversation, textPart, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
try {
  const fixture = await mockConversation(page, 'Earlier answer');
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  const contextPart = (id, update) => ({ id, body: { kind: 'context', update } });
  fixture.emit(
    makeMessage(
      'prompt-entry',
      'render-session',
      [
        contextPart('section', {
          kind: 'section',
          source: 'custom-source',
          key: 'rules',
          text: 'Recorded paragraph\n<verbatim> & body',
        }),
        contextPart('environment', {
          kind: 'environment',
          environment: {
            cwd: '/historical/workspace',
            date: '2025-01-02',
            utc_offset: '-05:00',
            os: 'linux',
            arch: 'aarch64',
          },
        }),
        textPart('prompt-answer', 'Current answer'),
      ],
      { parent_id: 'output-entry' },
    ),
  );
  const message = page.locator('#message-prompt-entry');
  await message.getByRole('button', { name: '展开过程' }).click();
  const section = message.locator('.context-update[data-part="section"]');
  const environment = message.locator('.context-update[data-part="environment"]');
  assert.equal(await section.locator('.context-preview').innerText(), 'custom-source/rules');
  assert.equal(await environment.locator('.context-preview').innerText(), '/historical/workspace');
  await section.getByRole('button', { name: '提示词已更新' }).click();
  await environment.getByRole('button', { name: '环境已更新' }).click();
  assert.equal(await section.locator('.prose').innerText(), 'Recorded paragraph\n<verbatim> & body');
  assert.match(await environment.locator('.prose').innerText(), /2025-01-02\nUTC 偏移：-05:00/);
  const sectionNode = await section.elementHandle();
  await section.getByRole('button').focus();
  fixture.emit(
    makeMessage('later-entry', 'render-session', [textPart('later-answer', 'Later answer')], {
      parent_id: 'prompt-entry',
    }),
  );
  await page.locator('#message-later-entry').waitFor();
  assert.ok(await sectionNode.evaluate((node) => node.isConnected), 'Unrelated replies retain context DOM');
  assert.equal(await section.getByRole('button').getAttribute('aria-expanded'), 'true');
  assert.ok(await section.getByRole('button').evaluate((node) => node === document.activeElement));
  assert.deepEqual(errors, []);
  console.log('Prompt context browser regression passed');
} finally {
  await browser.close();
}
