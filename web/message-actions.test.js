import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import {
  makeMessage,
  textPart,
  toolPart,
  zeroUsage,
  mockConversation,
  waitForApp,
  toolPreview,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const frames = () =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const copyButtons = (id) =>
  page.locator(
    `${id ? `#message-${id}` : '#conversation'} .assistant-message > .message-actions > button[aria-label="复制"]`,
  );
const text = (value, id = 'text') => textPart(id, value);
const tool = toolPart({
  id: 'review-tool',
  name: 'bash',
  preview: toolPreview('pwd'),
  input: { command: 'pwd' },
  result: { kind: 'ok', text: 'tool result', attachments: [] },
});
try {
  const fixture = await mockConversation(page, 'Earlier reply', { thought: 'Earlier thought' });
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5178');
  await waitForApp(page);
  await page.evaluate(() =>
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (value) => {
          window.copiedMessage = value;
        },
      },
    }),
  );
  let parent = 'output-entry';
  const output = (id, parts, running = false) => {
    const message = makeMessage(id, 'render-session', parts, {
      parent_id: parent,
      reply_to: { session_id: 'render-session', message_id: 'input-entry', part_id: null },
      ...(running ? { execution: { kind: 'running', started_at: '', usage: zeroUsage } } : {}),
    });
    parent = id;
    return message;
  };
  const emit = async (message) => {
    fixture.emit(message);
    await frames();
    assert.equal(
      await page.locator('#conversation .step-actions:empty,#conversation .message-actions:empty').count(),
      0,
    );
    assert.ok(
      (await page.locator('#conversation .message-actions > button[aria-label="重新生成"]').count()) <= 1,
    );
  };
  const earlierCopy = await copyButtons('output-entry').elementHandle();
  const finalText = '  Final answer\n';
  const latestMessage = output('latest', [text('Intermediate text', 'middle'), text(finalText), tool]);
  await emit(latestMessage);
  const latest = page.locator('#message-latest .assistant-message');
  await latest.waitFor();
  assert.equal(await copyButtons().count(), 2, 'Historical replies keep their copy buttons');
  assert.equal(await page.locator('#message-output-entry .message-actions').count(), 1);
  assert.ok(
    await earlierCopy.evaluate((node) => node.isConnected),
    'A new reply preserves the historical copy button',
  );
  assert.equal(await page.locator('#message-output-entry button[aria-label="重新生成"]').count(), 0);
  await page.locator('#message-output-entry .assistant-message').hover();
  await copyButtons('output-entry').click();
  assert.equal(await page.evaluate(() => window.copiedMessage), 'Earlier reply');
  // A tool after the final text puts this completed reply in its process region.
  // Read it through the public disclosure before asserting stable Part identity.
  await latest.getByRole('button', { name: '展开过程', exact: true }).click();
  await latest.locator('[data-part="text"] .markdown p').first().waitFor();
  const initialBox = await latest.boundingBox();
  await latest.hover();
  await copyButtons('latest').click();
  assert.equal(
    await page.evaluate(() => window.copiedMessage),
    finalText,
    'Copy uses the last Text and preserves whitespace',
  );
  await copyButtons('latest').focus();
  await page.keyboard.press('Enter');
  assert.equal(await page.evaluate(() => window.copiedMessage), finalText);
  const focusedCopy = await copyButtons('latest').elementHandle();
  const originalText = await latest.locator('[data-part="text"] .markdown p').first().elementHandle();
  const live = output('live', [text('Streaming prefix', 'live-text')], true);
  await emit(live);
  await page.getByText('Streaming prefix', { exact: true }).waitFor();
  const liveMessage = page.locator('#message-live .assistant-message');
  assert.equal(await copyButtons('live').count(), 0, 'A running reply has no copy button');
  assert.equal(await copyButtons().count(), 2, 'Historical replies remain copyable while a new reply runs');
  assert.equal(await latest.locator('button[aria-label="重新生成"]').count(), 0);
  assert.equal(await liveMessage.locator('.message-actions').count(), 0);
  assert.equal(
    await liveMessage.evaluate((node) => getComputedStyle(node).paddingBottom),
    '0px',
    'A running reply does not reserve action-bar space',
  );
  assert.deepEqual(await latest.boundingBox(), initialBox);
  assert.ok(await originalText.evaluate((n) => n.isConnected));
  assert.ok(
    await focusedCopy.evaluate((node) => node.isConnected && document.activeElement === node),
    'A new reply preserves focus on the historical copy button',
  );
  await page.locator('#message-input').focus();
  const stable = await page.locator('#message-live .markdown p').elementHandle();
  await stable.evaluate((node) => {
    const range = document.createRange();
    range.setStart(node.firstChild, 0);
    range.setEnd(node.firstChild, 9);
    getSelection().removeAllRanges();
    getSelection().addRange(range);
  });
  live.parts = [text('Streaming prefix extended', 'live-text'), text('Newest streaming text', 'next-text')];
  await emit(live);
  await page.getByText('Newest streaming text', { exact: true }).waitFor();
  assert.ok(await stable.evaluate((n) => n.isConnected));
  assert.equal(
    await page.evaluate(() => getSelection().toString()),
    'Streaming',
    'Appending a new Text preserves the selected prefix',
  );
  await page.evaluate(() => getSelection().removeAllRanges());
  assert.equal(await copyButtons('live').count(), 0, 'Streaming updates do not mount the action bar');
  live.parts = [text('Streaming prefix extended', 'live-text')];
  await emit(live);
  await page.getByText('Newest streaming text', { exact: true }).waitFor({ state: 'detached' });
  assert.ok(await stable.evaluate((n) => n.isConnected), 'Full replacement removes only the temporary tail');
  live.execution = {
    ...live.execution,
    kind: 'finished',
    finished_at: '',
    result: { kind: 'stopped', reason: 'end_turn' },
  };
  await emit(live);
  await page.locator('#message-live').getByText('Worked', { exact: true }).waitFor();
  assert.equal(
    await copyButtons().count(),
    3,
    'Completion adds a copy button without removing historical ones',
  );
  assert.equal(await copyButtons('live').count(), 1, 'Completion mounts the action bar once');
  assert.ok(await stable.evaluate((n) => n.isConnected), 'Completion keeps the streamed text node');
  await liveMessage.hover();
  await copyButtons('live').click();
  assert.equal(await page.evaluate(() => window.copiedMessage), 'Streaming prefix extended');
  live.execution = { ...live.execution, kind: 'finished', finished_at: '', result: { kind: 'cancelled' } };
  live.parts = [];
  await emit(live);
  await page.getByText('Cancel', { exact: true }).waitFor();
  assert.equal(
    await liveMessage.locator('.message-actions').count(),
    0,
    'An empty cancellation has no action bar',
  );
  await emit(output('empty-last-text', [text('Do not fall back', 'first'), text('')]));
  assert.equal(await copyButtons('empty-last-text').count(), 0);
  await emit(output('whitespace-last-text', [text('Do not fall back', 'first-space'), text(' \n ')]));
  assert.equal(await copyButtons('whitespace-last-text').count(), 0);
  await emit(output('whitespace-tool', [text(' \n '), tool]));
  assert.equal(
    await copyButtons('whitespace-tool').count(),
    0,
    'A regenerate action does not expose whitespace-only copy',
  );
  await emit(output('tool-only', [tool]));
  assert.equal(await copyButtons('tool-only').count(), 0);
  const toolOnly = page.locator('#message-tool-only .assistant-message');
  const toolStatus = await toolOnly.locator('.message-status').boundingBox();
  const toolActions = await toolOnly.locator('.message-actions').boundingBox();
  assert.ok(
    toolActions.y >= toolStatus.y + toolStatus.height - 1,
    'Tool-only regenerate actions sit below the status without overlap',
  );
  assert.equal(
    await page.locator('#message-whitespace-tool .message-actions').count(),
    0,
    'Historical tool-only replies do not retain empty action bars',
  );
  await emit(output('visual-check', [text('Review reply'), { ...tool, id: 'visual-tool' }]));
  await page.locator('#message-visual-check .assistant-message').scrollIntoViewIfNeeded();
  const artifacts = new URL('../tmp/ui-review/', import.meta.url);
  await mkdir(artifacts, { recursive: true });
  for (const width of [1440, 375, 320]) {
    await page.setViewportSize({ width, height: 812 });
    for (const scheme of ['light', 'dark']) {
      await page.emulateMedia({ colorScheme: scheme, reducedMotion: 'reduce' });
      await page.mouse.move(0, 0);
      await page.locator('#message-input').focus();
      await frames();
      const message = page.locator('#message-visual-check .assistant-message');
      await message.scrollIntoViewIfNeeded();
      await frames();
      const bounds = await message.boundingBox();
      await message.hover();
      const hovered = await message.boundingBox();
      assert.equal(hovered.height, bounds.height, 'Footer keeps its height across themes and viewports');
      assert.equal(hovered.width, bounds.width);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      assert.equal(await copyButtons('visual-check').count(), 1);
      assert.equal(await copyButtons('output-entry').count(), 1);
      if (width < 1050) {
        const button = await copyButtons('visual-check').boundingBox();
        assert.ok(button.width >= 44 && button.height >= 44);
      }
      await page.screenshot({ path: new URL(`message-actions-${width}-${scheme}.png`, artifacts).pathname });
    }
  }
  const touchPage = await browser.newPage({
    viewport: { width: 375, height: 812 },
    hasTouch: true,
    isMobile: true,
  });
  touchPage.on('pageerror', (error) => errors.push(error.message));
  await mockConversation(touchPage, 'Touch reply');
  await touchPage.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5178');
  await waitForApp(touchPage);
  await touchPage.locator('#message-output-entry .message-actions button[aria-label="复制"]').waitFor();
  await touchPage.evaluate(() =>
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (value) => {
          window.copiedMessage = value;
        },
      },
    }),
  );
  const touchCopy = touchPage.locator('#message-output-entry .message-actions button[aria-label="复制"]');
  assert.equal(
    await touchCopy.evaluate((node) => getComputedStyle(node).opacity),
    '1',
    'Devices without hover expose the copy action directly',
  );
  await touchCopy.tap();
  assert.equal(await touchPage.evaluate(() => window.copiedMessage), 'Touch reply');
  await touchPage.close();
  assert.deepEqual(errors, []);
  console.log(
    'Historical and latest replies copy their last Text, only the latest can regenerate, running replies hide actions, no empty bars, stable nodes and height, keyboard, touch and responsive geometry pass',
  );
} finally {
  await browser.close();
}
