import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { makeSession, mockConversation, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const frames = () =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const copyButtons = () => page.locator('#conversation .assistant-message > .message-actions > button');
const tool = {
  kind: 'tool_call',
  call: {
    id: 'review-tool',
    name: 'bash',
    arguments: { command: 'pwd' },
    result: { kind: 'ok', text: 'tool result', attachments: [], messages: [] },
  },
};
const text = (value) => ({ kind: 'text', text: value });
const output = (id, seq, items, turnId = `turn-${id}`) => ({
  id,
  session_id: 'render-session',
  created_at: '',
  discarded_at: null,
  body: { kind: 'output', turn_id: turnId, history_seq: String(seq), items },
});

try {
  const fixture = await mockConversation(page, 'Earlier reply', { thought: 'Earlier thought' });
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5207');
  await waitForApp(page);
  await page.locator('#entry-output-entry .markdown p').last().waitFor();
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
  const emit = async (event) => {
    for (const socket of fixture.sockets)
      socket.send(
        JSON.stringify({ jsonrpc: '2.0', method: 'event', params: { subscription_id: '3', event } }),
      );
    await frames();
    assert.equal(
      await page.locator('#conversation .step-actions:empty, #conversation .message-actions:empty').count(),
      0,
      `No empty action bar after ${event.kind}`,
    );
    assert.ok(
      (await page.locator('#conversation .assistant-message > .message-actions').count()) <= 1,
      `At most one AI action bar after ${event.kind}`,
    );
  };
  await emit({
    kind: 'entry',
    entry: output('latest', 3, [text('Intermediate text'), text('Final answer'), tool]),
  });
  const latest = page.locator('#entry-latest .assistant-message');
  await latest.locator('[data-step="text"]').last().waitFor();
  assert.equal(await copyButtons().count(), 1, 'Only the latest AI message owns a message copy button');
  assert.equal(
    await latest.locator('.conversation-step > .step-actions').count(),
    0,
    'Intermediate Steps have no message actions',
  );
  assert.equal(
    await page.locator('#entry-output-entry .message-actions').count(),
    0,
    'Historical messages have no empty message action bars',
  );
  await emit({
    kind: 'entry',
    entry: {
      id: 'agent-input',
      session_id: 'render-session',
      created_at: '',
      discarded_at: null,
      body: {
        kind: 'input',
        source: {
          kind: 'agent',
          turn_id: 'source-turn',
          entry_id: 'source-entry',
          tool_call_id: 'source-tool',
        },
        in_reply_to: null,
        input: { content: [text('Agent input')] },
        queue_order: '2',
        processing: { kind: 'turn', turn_id: 'turn-latest', history_seq: '4' },
      },
    },
  });
  assert.equal(
    await page.locator('#entry-agent-input .step-actions').count(),
    0,
    'Non-user inputs do not create an empty action bar',
  );

  const geometry = await latest.evaluate((node) => {
    const box = node.getBoundingClientRect();
    const user = document.querySelector('.user-step').getBoundingClientRect();
    const actions = node.querySelector('.message-actions').getBoundingClientRect();
    const steps = node.querySelectorAll('.conversation-step');
    return {
      left: box.left,
      width: box.width,
      userLeft: user.left,
      userWidth: user.width,
      below: actions.top >= steps[steps.length - 1].getBoundingClientRect().bottom,
    };
  });
  assert.equal(geometry.width, geometry.userWidth, 'AI and user messages share the full reading column');
  assert.equal(geometry.left, geometry.userLeft);
  assert.ok(geometry.below, 'The AI footer follows all Steps, including a trailing tool');
  await page.mouse.move(0, 0);
  assert.equal(await copyButtons().evaluate((node) => getComputedStyle(node).opacity), '0');
  const initialBox = await latest.boundingBox();
  await latest.locator('[data-step="text"]').first().hover();
  await page.waitForFunction(
    () => getComputedStyle(document.querySelector('#entry-latest .message-actions button')).opacity === '1',
  );
  assert.deepEqual(
    await latest.boundingBox(),
    initialBox,
    'Hover reveals buttons without changing message height',
  );
  await copyButtons().click();
  assert.equal(
    await page.evaluate(() => window.copiedMessage),
    'Final answer',
    'Copy uses the last Text and excludes tools and intermediate text',
  );
  await page.mouse.move(0, 0);
  await copyButtons().focus();
  await page.waitForFunction(() => getComputedStyle(document.activeElement).opacity === '1');
  await page.keyboard.press('Enter');
  assert.equal(await page.evaluate(() => window.copiedMessage), 'Final answer');
  await page.locator('#message-input').focus();

  const stableText = await latest.locator('[data-step="text"] .markdown p').first().elementHandle();
  const preview = {
    session_id: 'render-session',
    turn_id: 'live-turn',
    entry_id: 'live-one',
    text: 'Streaming prefix',
    thought: '',
    tool: null,
    truncated: false,
  };
  const running = makeSession('render-session', 'render-project', {
    active_turn: {
      id: 'live-turn',
      session_id: 'render-session',
      kind: 'input',
      started_at: '',
      result: null,
      confirmed_usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
    },
  });
  await emit({ kind: 'session', view: running });
  assert.equal(await copyButtons().count(), 0, 'Starting a turn cannot revive the previous output action');
  await emit({ kind: 'preview', preview });
  await page.locator('#entry-live-one [data-step="text"]').waitFor();
  assert.equal(await copyButtons().count(), 1, 'Starting a preview transfers copy eligibility');
  assert.deepEqual(
    await latest.boundingBox(),
    initialBox,
    'Moving copy eligibility preserves the historical footer height',
  );
  assert.ok(
    await stableText.evaluate((node) => node.isConnected),
    'Copy eligibility updates preserve historical text nodes',
  );
  const firstPreviewNode = await page.locator('#entry-live-one .markdown p').elementHandle();
  await emit({
    kind: 'preview',
    preview: { ...preview, entry_id: 'live-two', text: 'Newest streaming text' },
  });
  await page.getByText('Newest streaming text', { exact: true }).waitFor();
  assert.equal(
    await page.locator('#entry-live-one [data-step="text"]').count(),
    1,
    'Losing copy eligibility never hides preview text',
  );
  assert.ok(await firstPreviewNode.evaluate((node) => node.isConnected));
  assert.equal(await copyButtons().count(), 1, 'Multiple previews still expose only one message copy');
  await emit({ kind: 'preview', preview: { ...preview, text: 'Streaming prefix extended' } });
  assert.equal(
    await page.locator('#entry-live-two .message-actions button').count(),
    1,
    'Updating an older preview does not steal the copy action',
  );
  await page.locator('#entry-live-two .assistant-message').hover();
  await copyButtons().click();
  assert.equal(await page.evaluate(() => window.copiedMessage), 'Newest streaming text');
  await emit({ kind: 'entry', entry: output('live-two', 6, [text('Committed final'), tool], 'live-turn') });
  assert.equal(
    await copyButtons().count(),
    0,
    'Committing the newest preview never transfers copy back to an older preview',
  );
  await emit({ kind: 'entry', entry: output('live-one', 5, [text('Committed first')], 'live-turn') });
  assert.equal(
    await page.locator('#conversation .assistant-message > .message-actions').count(),
    0,
    'Committing previews during an active turn never revives an intermediate action bar',
  );
  await emit({
    kind: 'turn',
    turn: { ...running.active_turn, result: { kind: 'stopped', reason: 'EndTurn' } },
  });
  assert.equal(await copyButtons().count(), 0, 'A turn event alone does not bypass the active session state');
  await emit({ kind: 'session', view: { ...running, active_turn: null } });
  assert.equal(await page.locator('#entry-live-two').count(), 1);
  assert.equal(await copyButtons().count(), 1, 'Commit replaces previews with a single footer');

  await emit({ kind: 'entry', entry: output('empty-last-text', 7, [text('Do not fall back'), text('')]) });
  assert.equal(await copyButtons().count(), 0, 'An empty last Text never falls back to intermediate text');
  await emit({
    kind: 'entry',
    entry: output('whitespace-last-text', 8, [text('Do not fall back'), text(' \n ')]),
  });
  assert.equal(await copyButtons().count(), 0, 'A whitespace-only last Text has nothing to copy');
  await emit({ kind: 'entry', entry: output('tool-only', 9, [tool]) });
  assert.equal(
    await copyButtons().count(),
    0,
    'A tool-only latest message does not expose earlier message copies',
  );
  await emit({ kind: 'entry', entry: output('visual-check', 10, [text('Review reply'), tool]) });
  await page.locator('#entry-visual-check .assistant-message').scrollIntoViewIfNeeded();
  const artifacts = new URL('../tmp/ui-review/', import.meta.url);
  await mkdir(artifacts, { recursive: true });
  for (const width of [1440, 375, 320]) {
    await page.setViewportSize({ width, height: 812 });
    for (const scheme of ['light', 'dark']) {
      await page.emulateMedia({ colorScheme: scheme, reducedMotion: 'reduce' });
      await page.mouse.move(0, 0);
      await page.locator('#message-input').focus();
      await frames();
      const message = page.locator('#entry-visual-check .assistant-message');
      await message.scrollIntoViewIfNeeded();
      await frames();
      const bounds = await message.boundingBox();
      await message.hover();
      const hovered = await message.boundingBox();
      assert.equal(hovered.height, bounds.height, 'Footer keeps its height across themes and viewports');
      assert.equal(hovered.width, bounds.width);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      assert.equal(await copyButtons().count(), 1);
      if (width < 1050) {
        const button = await copyButtons().boundingBox();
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
  await touchPage.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5207');
  await waitForApp(touchPage);
  await touchPage.locator('#entry-output-entry .message-actions button').waitFor();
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
  const touchCopy = touchPage.locator('#entry-output-entry .message-actions button');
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
    'Message copy ownership, no empty bars, active-turn commit gaps, last Text, hover, stable height, preview content, keyboard and responsive geometry pass',
  );
} finally {
  await browser.close();
}
