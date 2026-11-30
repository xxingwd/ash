import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { conversationTurn, messageItem, mockTurnConversation, waitForApp } from './test-helpers.js';

const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false },
});
const replyText = 'Stable selection in the original reply';
const copiedToast = '已复制到剪贴板';
const failureToast = '无法访问剪贴板，请手动选中复制。';

async function verifyVisualFeedback(page, button, reduced) {
  const paragraph = page.locator('[data-turn="reply"] .markdown p');
  const check = button.locator('svg.lucide-check');
  await button.focus();
  const original = await button.elementHandle();
  const bounds = await button.boundingBox();
  const iconBounds = await button.locator('svg.lucide-copy').boundingBox();
  // Keep a backward selection to check both the original range and its direction.
  await paragraph.evaluate((node) =>
    getSelection().setBaseAndExtent(node.firstChild, 16, node.firstChild, 0),
  );
  const selected = () =>
    paragraph.evaluate((node) => {
      const selection = getSelection();
      return [
        selection.anchorNode === node.firstChild,
        selection.anchorOffset,
        selection.focusNode === node.firstChild,
        selection.focusOffset,
        selection.toString(),
      ];
    });
  const selection = await selected();
  assert.deepEqual(selection, [true, 16, true, 0, replyText.slice(0, 16)]);
  await page.keyboard.press('Enter');
  await check.waitFor();
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), replyText);
  assert.equal(await page.locator('#toast[data-opened]').textContent(), copiedToast);
  assert.deepEqual(await button.boundingBox(), bounds);
  assert.deepEqual(await check.boundingBox(), iconBounds);
  assert.equal(await check.getAttribute('aria-hidden'), 'true');
  assert.ok(await original.evaluate((node) => node === document.activeElement && node.isConnected));
  assert.deepEqual(await selected(), selection);
  assert.equal(
    await check.evaluate((node) => getComputedStyle(node).animationName),
    reduced ? 'none' : 'ash-fade-in',
  );
  if (reduced) {
    assert.equal(await check.evaluate((node) => getComputedStyle(node).opacity), '1');
    assert.ok(bounds.width >= 44 && bounds.height >= 44, 'Narrow-screen touch target stays unchanged');
  }

  // Denial of the modern API must not interfere with the native selection-based fallback.
  await page.evaluate(async () => {
    await navigator.clipboard.writeText('Clipboard fallback sentinel');
    navigator.clipboard.writeText = async () => {
      throw new Error('permission denied');
    };
  });
  await button.click();
  await page.waitForFunction(async (text) => (await navigator.clipboard.readText()) === text, replyText);
  await check.waitFor();
  assert.equal(await page.locator('.clipboard-field').count(), 0);
  assert.deepEqual(await selected(), selection);
  assert.ok(await original.evaluate((node) => node === document.activeElement));

  await page.evaluate(() => {
    document.execCommand = () => false;
  });
  await page.keyboard.press('Enter');
  await button.locator('svg.lucide-copy').waitFor();
  assert.equal(await page.locator('#toast[data-opened]').textContent(), failureToast);
  assert.deepEqual(await selected(), selection);
  assert.ok(await original.evaluate((node) => node === document.activeElement));
}

async function verifyFeedbackLifetime(page, button) {
  const check = button.locator('svg.lucide-check');
  const copy = button.locator('svg.lucide-copy');
  await page.evaluate(() => {
    window.pendingWrites = [];
    navigator.clipboard.writeText = (text) =>
      new Promise((resolve, reject) => {
        window.pendingWrites.push({ text, resolve, reject });
      });
  });
  await button.focus();
  const press = () => page.keyboard.press('Enter');
  const settle = (index, ok = true) =>
    page.evaluate(
      ({ index, ok }) => {
        const write = window.pendingWrites[index];
        if (ok) write.resolve();
        else write.reject(new Error('permission denied'));
      },
      { index, ok },
    );
  await page.clock.install();
  await page.clock.pauseAt(new Date(Date.now() + 1000));
  await press();
  assert.equal(await page.evaluate(() => window.pendingWrites[0].text), replyText);
  assert.equal(await check.count(), 0, 'Pending writes do not display success');
  await settle(0);
  assert.equal(await check.count(), 1);
  await page.clock.runFor(1000);
  await press();
  await settle(1);
  await page.clock.runFor(600);
  assert.equal(await check.count(), 1, 'A second success replaces the first reset deadline');
  await page.clock.runFor(1000);
  assert.equal(await copy.count(), 1, 'Confirmation returns to the copy icon');

  await press();
  await press();
  await settle(3, false);
  await settle(2);
  assert.equal(await copy.count(), 1, 'An older success cannot replace a newer failed attempt');

  await press();
  await settle(4);
  const original = await button.elementHandle();
  await press();
  await page.clock.resume();
  const navigate = async (href) => {
    await page.evaluate((href) => {
      const link = document.createElement('a');
      link.href = href;
      document.body.append(link);
      link.click();
      link.remove();
    }, href);
    await page.waitForURL((url) => url.pathname === href);
  };
  await navigate('/projects/render-project');
  await button.waitFor({ state: 'detached' });
  assert.ok(await original.evaluate((node) => !node.isConnected));
  await navigate('/sessions/render-session');
  await copy.waitFor();
  const focused = await page.evaluateHandle(() => document.activeElement);
  await settle(5);
  assert.equal(await check.count(), 0, 'A late clipboard result does not confirm a remounted button');
  assert.ok(await focused.evaluate((node) => document.activeElement === node));
}

let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const [width, colorScheme, reduced] of [
    [1440, 'light', false],
    [375, 'dark', true],
  ]) {
    const page = await browser.newPage({
      viewport: { width, height: width === 1440 ? 960 : 812 },
      colorScheme,
      reducedMotion: reduced ? 'reduce' : 'no-preference',
      permissions: ['clipboard-read', 'clipboard-write'],
    });
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    try {
      const item = messageItem('reply', 'reply-text', 0, replyText);
      const { has_detail: _preview, ...body } = item.body;
      await mockTurnConversation(page, {
        turns: [conversationTurn('reply')],
        items: [item],
        details: [{ ...item, body }],
      });
      await page.goto(server.resolvedUrls.local[0]);
      await waitForApp(page);
      const button = page
        .locator('[data-turn="reply"] .message-actions')
        .getByRole('button', { name: '复制', exact: true });
      await verifyVisualFeedback(page, button, reduced);
      if (!reduced) await verifyFeedbackLifetime(page, button);
      assert.deepEqual(errors, []);
    } finally {
      await page.close();
    }
  }
  console.log(
    'Message copy confirmation preserves layout, focus and selection and respects motion preferences.',
  );
} finally {
  await browser?.close();
  await server.close();
}
