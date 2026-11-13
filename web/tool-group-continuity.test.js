import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  makeMessage,
  mockConversation,
  textPart,
  toolPart,
  toolPreview,
  waitForApp,
  zeroUsage,
} from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const readPreview = (id) =>
  toolPreview(`${id}.rs`, { kind: 'file', path: `${id}.rs`, line: null, limit: null, read: true });
const readTool = (id, result) => ({
  id,
  name: 'read',
  preview: readPreview(id),
  input: { path: `${id}.rs` },
  ...(result ? { result } : {}),
});
const runningRead = (id) => toolPart(readTool(id));
const finishedRead = (id, result) => toolPart(readTool(id, result));
const sameNode = (locator, node) =>
  locator.evaluate((element, expected) => element === expected && element.isConnected, node);

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});

try {
  // A running Read is already a group member; appending siblings must retain its node and selection.
  {
    const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    const fixture = await mockConversation(page, 'Read continuity');
    await page.goto(base);
    await waitForApp(page);
    const requests = [];
    page.on('request', (request) => {
      if (request.url().includes('/api/workspace/file')) requests.push(request.url());
    });
    const emit = (parts) =>
      fixture.emit(
        makeMessage('live-entry', 'render-session', [textPart('live-text', 'Read continuity'), ...parts], {
          parent_id: 'output-entry',
          reply_to: { session_id: 'render-session', message_id: 'input-entry', part_id: null },
          execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
        }),
      );
    emit([runningRead('a')]);
    const card = page.locator('.tool-card[data-tool="read"]');
    await card.waitFor();
    const files = card.locator('.tool-files button.tool-file');
    assert.equal(await files.count(), 1, 'A running Read uses the group header structure');
    assert.equal(await files.first().getAttribute('aria-busy'), 'true');
    assert.notEqual(
      await files
        .first()
        .locator('.tool-file-label')
        .evaluate((node) => getComputedStyle(node).animationName),
      'none',
      'The running member itself shows progress',
    );
    const first = await files.first().elementHandle();
    await files.first().click();
    await card.locator('.tool-result[data-call="a"] .tool-input pre').waitFor();
    assert.match(await card.locator('.tool-input pre').textContent(), /"a\.rs"/);
    assert.equal(requests.length, 0, 'A Read file button opens call detail, not the workspace file');

    emit([runningRead('a'), runningRead('b')]);
    await page.waitForFunction(() => document.querySelectorAll('.tool-files button.tool-file').length === 2);
    assert.ok(await sameNode(files.first(), first), 'The first group member keeps its DOM node');
    await files.nth(1).click();
    await card.locator('.tool-result[data-call="b"] .tool-input pre').waitFor();
    assert.equal(await card.locator('.tool-result').count(), 1, 'Only the chosen call is displayed');
    assert.match(await card.locator('.tool-input pre').textContent(), /"b\.rs"/);
    assert.equal(await files.first().getAttribute('aria-pressed'), 'false');
    assert.equal(await files.nth(1).getAttribute('aria-pressed'), 'true');

    const second = await files.nth(1).elementHandle();
    emit([runningRead('a'), runningRead('b'), runningRead('c')]);
    await page.waitForFunction(() => document.querySelectorAll('.tool-files button.tool-file').length === 3);
    assert.ok(await sameNode(files.first(), first), 'Appending a member keeps the first node');
    assert.ok(await sameNode(files.nth(1), second), 'Appending a member keeps the selected node');
    assert.equal(await files.nth(1).getAttribute('aria-pressed'), 'true');
    await card.locator('.tool-result[data-call="b"] .tool-input pre').waitFor();
    assert.match(await card.locator('.tool-input pre').textContent(), /"b\.rs"/);
    assert.equal(requests.length, 0);
    assert.deepEqual(errors, []);
    await page.close();
  }

  // A group whose first member finished before a later sibling is still running.
  {
    const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    const fixture = await mockConversation(page, 'Sequential reads');
    await page.goto(base);
    await waitForApp(page);
    fixture.emit(
      makeMessage(
        'sequential-entry',
        'render-session',
        [
          textPart('sequential-text', 'Sequential reads'),
          finishedRead('a', { kind: 'ok', text: 'finished a', attachments: [] }),
          runningRead('b'),
        ],
        {
          parent_id: 'output-entry',
          reply_to: { session_id: 'render-session', message_id: 'input-entry', part_id: null },
          execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
        },
      ),
    );
    const card = page.locator('.tool-card[data-tool="read"]');
    await card.waitFor();
    const files = card.locator('.tool-files button.tool-file');
    assert.equal(
      await files.count(),
      2,
      'The finished first member remains grouped with the running sibling',
    );
    assert.equal(await files.first().getAttribute('aria-busy'), 'false');
    assert.equal(await files.nth(1).getAttribute('aria-busy'), 'true');
    assert.equal(
      await files
        .first()
        .locator('.tool-file-label')
        .evaluate((node) => getComputedStyle(node).animationName),
      'none',
      'A completed member no longer shows progress while its sibling runs',
    );
    assert.notEqual(
      await files
        .nth(1)
        .locator('.tool-file-label')
        .evaluate((node) => getComputedStyle(node).animationName),
      'none',
    );
    assert.equal(
      await card.locator('button.tool-name').getAttribute('aria-busy'),
      'true',
      'A running sibling keeps the whole group busy after the first member finishes',
    );
    assert.equal(await card.isVisible(), true, 'A running group remains visible instead of folding away');
    await files.first().click();
    await card
      .locator('.tool-result[data-call="a"] .tool-output')
      .getByText('finished a', { exact: true })
      .waitFor();
    assert.equal(await card.locator('button.tool-name').getAttribute('aria-busy'), 'true');
    await files.nth(1).click();
    await card.locator('.tool-result[data-call="b"] .tool-input pre').waitFor();
    assert.equal(await card.locator('.tool-result').count(), 1);
    assert.deepEqual(errors, []);
    await page.close();
  }

  // Known non-Read resources keep one control node; running/failed only blocks activation.
  for (const result of [
    { kind: 'ok', text: 'fetched', attachments: [] },
    { kind: 'error', error: 'fetch failed' },
  ]) {
    const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    const fixture = await mockConversation(page, 'Stable non-read');
    await page.goto(base);
    await waitForApp(page);
    const emit = (result) =>
      fixture.emit(
        makeMessage(
          'live-entry',
          'render-session',
          [
            textPart('live-text', 'Stable non-read'),
            toolPart({
              id: 'web',
              name: 'webfetch',
              preview: toolPreview('https://example.invalid/x', {
                kind: 'url',
                url: 'https://example.invalid/x',
              }),
              input: { url: 'https://example.invalid/x' },
              ...(result ? { result } : {}),
            }),
          ],
          {
            parent_id: 'output-entry',
            reply_to: { session_id: 'render-session', message_id: 'input-entry', part_id: null },
            execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
          },
        ),
      );
    emit();
    const card = page.locator('.tool-card[data-tool="webfetch"]');
    await card.waitFor();
    const link = card.locator('a.tool-file');
    const control = await link.elementHandle();
    assert.equal(await link.getAttribute('aria-disabled'), 'true');
    assert.equal(
      await link.getAttribute('href'),
      null,
      'Unavailable links expose no native navigation target',
    );
    const opened = [];
    page.context().on('page', (next) => opened.push(next));
    const assertUnavailable = async () => {
      assert.equal(await link.getAttribute('aria-disabled'), 'true');
      assert.equal(await link.getAttribute('href'), null);
      assert.equal(await link.getAttribute('role'), 'link');
      const cancelled = await link.evaluate((node) =>
        [
          new MouseEvent('click', { bubbles: true, cancelable: true }),
          new MouseEvent('click', { bubbles: true, cancelable: true, ctrlKey: true }),
          new MouseEvent('click', { bubbles: true, cancelable: true, metaKey: true }),
          new MouseEvent('auxclick', { bubbles: true, cancelable: true, button: 1 }),
          new MouseEvent('contextmenu', { bubbles: true, cancelable: true, button: 2 }),
        ].map((event) => !node.dispatchEvent(event)),
      );
      assert.deepEqual(cancelled, [true, true, true, true, true]);
      const location = page.url();
      await link.focus();
      await page.keyboard.press('Enter');
      await link.click({ force: true, modifiers: ['ControlOrMeta'] });
      await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(resolve)));
      assert.equal(page.url(), location, 'An unavailable link cannot navigate the current page');
      assert.equal(opened.length, 0, 'An unavailable link cannot open another page');
      assert.equal(await page.locator('.web-preview:visible').count(), 0);
    };
    await assertUnavailable();
    emit(result);
    await page.waitForFunction((failed) => {
      const card = document.querySelector('.tool-card[data-tool="webfetch"]');
      return failed
        ? card?.classList.contains('failed')
        : card && !card.querySelector('a.tool-file')?.hasAttribute('aria-disabled');
    }, result.kind === 'error');
    assert.ok(await sameNode(link, control), 'Finishing a non-Read call keeps its link node');
    if (result.kind === 'error') await assertUnavailable();
    else assert.equal(await link.getAttribute('href'), 'https://example.invalid/x');
    assert.deepEqual(errors, []);
    await page.close();
  }

  // Mixed outcomes stay per-file: only the failed member's name is red.
  {
    const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    await mockConversation(page, 'Mixed reads', {
      tools: [
        readTool('a', { kind: 'ok', text: 'output a', attachments: [] }),
        readTool('b', { kind: 'error', error: 'output b failed' }),
      ],
    });
    await page.goto(base);
    await waitForApp(page);
    await page.getByRole('button', { name: '展开过程', exact: true }).click();
    const card = page.locator('.tool-card[data-tool="read"]');
    await card.waitFor();
    const files = card.locator('.tool-files button.tool-file');
    assert.equal(await files.count(), 2);
    const danger = await page.evaluate(() => {
      const probe = document.createElement('span');
      probe.style.color = 'var(--danger)';
      document.body.append(probe);
      const color = getComputedStyle(probe).color;
      probe.remove();
      return color;
    });
    const successColor = await files
      .first()
      .locator('.tool-file-label')
      .evaluate((node) => getComputedStyle(node).color);
    const failedColor = await files
      .nth(1)
      .locator('.tool-file-label')
      .evaluate((node) => getComputedStyle(node).color);
    assert.notEqual(successColor, danger, 'A successful member is not painted as failed');
    assert.equal(failedColor, danger, 'Only the failed member name uses the danger color');
    assert.notEqual(
      await card.locator('button.tool-name').evaluate((node) => getComputedStyle(node).color),
      danger,
      'A failed member does not paint the group title red',
    );
    assert.equal(await card.evaluate((node) => node.classList.contains('failed')), false);
    assert.equal(await files.first().getAttribute('aria-busy'), 'false');
    assert.equal(await files.nth(1).getAttribute('aria-busy'), 'false');

    await files.nth(1).click();
    await card.locator('.tool-result[data-call="b"] .tool-error').waitFor();
    assert.equal(await card.locator('.tool-result').count(), 1);
    assert.equal(await card.locator('.tool-error').textContent(), 'output b failed');
    await files.first().click();
    await card.locator('.tool-output').getByText('output a', { exact: true }).waitFor();
    assert.equal(await card.locator('.tool-error').count(), 0);
    assert.equal(await files.first().getAttribute('aria-pressed'), 'true');
    assert.deepEqual(errors, []);
    await page.close();
  }
} finally {
  await browser.close();
}
