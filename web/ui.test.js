import { setFixtureBranch } from './test-fixtures/rpc.js';
import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  conversationTurn,
  messageItem,
  mockTextConversation,
  mockTurnConversation,
  waitForApp,
  setTheme,
} from './test-helpers.js';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } }),
  errors = [];
page.on('pageerror', (e) => errors.push(e.message));
try {
  await mockTextConversation(page, 'Responsive conversation\n\n```rust\nfn main() {}\n```');
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  await page.locator('.conversation-step[data-step="text"]').waitFor();
  assert.equal(
    await page.locator('.sidebar-header .ash-logo').count(),
    1,
    'Navigation uses the shared Ash mark',
  );
  const composer = page.locator('.composer');
  const before = await composer.boundingBox();
  assert.equal(before.height, 94, 'The desktop composer has two shorter input rows and one control row');
  await page.locator('#message-input').click();
  const focused = await page.locator('#message-input').evaluate((node) => {
    const input = getComputedStyle(node),
      shell = getComputedStyle(node.closest('.composer'));
    return {
      inputOutline: input.outlineStyle,
      inputBorder: input.borderWidth,
      shellOutline: shell.outlineStyle,
      shellBorder: shell.borderWidth,
    };
  });
  assert.deepEqual(
    focused,
    { inputOutline: 'none', inputBorder: '0px', shellOutline: 'none', shellBorder: '0px' },
    'Focusing the composer adds no border or outline',
  );
  assert.deepEqual(await composer.boundingBox(), before, 'Focusing does not shift the composer');
  await page.locator('#message-input').press('Tab');
  assert.ok(
    await page.evaluate(
      () =>
        document.activeElement.matches(':focus-visible') &&
        getComputedStyle(document.activeElement).outlineStyle !== 'none',
    ),
    'Keyboard navigation retains a visible control focus',
  );
  await page.locator('#message-input').fill(Array(12).fill('A multiline draft').join('\n'));
  await page.waitForFunction(() => document.querySelector('#message-input').clientHeight > 100);
  await page.locator('#message-input').fill('');
  await page.waitForFunction(() => document.querySelector('#composer').clientHeight === 94);

  await page.keyboard.press('Control+,');
  const tabs = page.locator('.settings-nav');
  assert.equal(await tabs.getAttribute('aria-orientation'), 'vertical');
  await page.getByRole('tab', { name: '外观', exact: true }).focus();
  await page.keyboard.press('ArrowDown');
  assert.equal(
    await page.getByRole('tab', { name: '通知', exact: true }).getAttribute('aria-selected'),
    'true',
  );
  await page.keyboard.press('ArrowDown');
  assert.equal(
    await page.getByRole('tab', { name: '快捷键', exact: true }).getAttribute('aria-selected'),
    'true',
  );
  await page.setViewportSize({ width: 375, height: 812 });
  await page.waitForFunction(
    () => document.querySelector('.settings-nav').getAttribute('aria-orientation') === 'horizontal',
  );
  await page.getByRole('tab', { name: '外观', exact: true }).focus();
  await page.keyboard.press('ArrowRight');
  assert.equal(
    await page.getByRole('tab', { name: '通知', exact: true }).getAttribute('aria-selected'),
    'true',
  );
  await page.keyboard.press('ArrowRight');
  assert.equal(
    await page.getByRole('tab', { name: '快捷键', exact: true }).getAttribute('aria-selected'),
    'true',
  );
  await page.locator('#close-settings').click();
  await tabs.waitFor({ state: 'hidden' });
  assert.equal(
    await page.locator('#toggle-agents').getAttribute('aria-expanded'),
    'false',
    'Narrow layout exposes the actual drawer state',
  );

  for (const width of [1440, 812, 375, 320]) {
    await page.setViewportSize({ width, height: 812 });
    // ScrollArea measures the resized viewport in its ResizeObserver and next animation frame.
    await page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth > innerWidth),
      false,
      `No page overflow at ${width}px`,
    );
    const input = page.locator('#message-input');
    await input.fill('line one\nline two');
    const geometry = await page.locator('.composer').boundingBox();
    assert.ok(geometry.y >= 0 && geometry.y + geometry.height <= 812);
    await input.press('Shift+Enter');
    assert.equal((await input.inputValue()).split('\n').length, 3);
    await input.evaluate((node) => {
      node.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
      node.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', isComposing: true, bubbles: true }));
      node.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true }));
    });
    assert.ok((await input.inputValue()).includes('line one'));
  }
  await setTheme(page, 'dark');
  assert.equal(await page.locator('html').getAttribute('data-theme'), 'dark');
  await page.reload();
  await waitForApp(page);
  assert.equal(await page.locator('html').getAttribute('data-theme'), 'dark');
  await page.keyboard.press('Control+k');
  await page.locator('#command-palette').waitFor();
  await page.locator('#command-search').fill('不存在的命令');
  await page.getByText('没有匹配的命令或会话').waitFor();
  await page.keyboard.press('Escape');
  await page.locator('#command-palette').waitFor({ state: 'hidden' });
  const streamPage = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const earlier = conversationTurn('earlier');
  const liveTurn = conversationTurn('live-turn', {
    parent: { kind: 'end_of_turn', turn_id: earlier.id },
    running: true,
  });
  const live = messageItem(liveTurn.id, 'live-text', 0, 'Initial stream', {}, 'temporary');
  const fixture = await mockTurnConversation(streamPage, {
    turns: [earlier, liveTurn],
    items: [
      messageItem(earlier.id, 'history-text', 0, Array(100).fill('Long conversation history.').join('\n\n')),
      live,
    ],
  });
  await streamPage.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(streamPage);
  const atBottom = () => {
    const node = document.querySelector('#conversation');
    return node.scrollHeight - node.clientHeight - node.scrollTop <= 1;
  };
  await streamPage.getByText('Initial stream', { exact: true }).waitFor();
  await streamPage.locator('#conversation').evaluate((node) => {
    node.scrollTop = node.scrollHeight;
  });
  await streamPage.waitForFunction(atBottom);
  const history = streamPage.locator('#conversation');
  await history.evaluate((node) => {
    node.scrollTop = 100;
  });
  await streamPage.locator('#scroll-bottom').waitFor({ state: 'visible' });
  live.body.content[0].text = 'New streaming output';
  fixture.event({
    kind: 'items_changed',
    session_id: 'render-session',
    turn_id: liveTurn.id,
    item_ids: [live.id],
  });
  await streamPage.getByText('New streaming output', { exact: true }).waitFor();
  assert.equal(
    await history.evaluate((node) => node.scrollTop),
    100,
    'Streaming does not interrupt reading earlier messages',
  );
  await history.evaluate((node) => {
    node.scrollTop = node.scrollHeight;
  });
  await streamPage.locator('#scroll-bottom').waitFor({ state: 'hidden' });
  live.body.content[0].text = Array(30).fill('Continuing the response.').join('\n\n');
  fixture.event({
    kind: 'items_changed',
    session_id: 'render-session',
    turn_id: liveTurn.id,
    item_ids: [live.id],
  });
  await streamPage.getByText('Continuing the response.', { exact: true }).nth(29).waitFor();
  await streamPage.waitForFunction(atBottom);
  await history.focus();
  await history.press('Home');
  await streamPage.waitForFunction(() => document.querySelector('#conversation').scrollTop === 0);
  await streamPage.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  await streamPage.locator('#scroll-bottom').waitFor({ state: 'visible' });
  await streamPage.locator('#scroll-bottom').click();
  await streamPage.waitForFunction(atBottom);
  await streamPage.close();
  const sendPage = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  sendPage.on('pageerror', (error) => errors.push(error.message));
  const sendHistory = Array.from({ length: 40 }, (_, index) => `History line ${index}`).join('\n\n');
  const historyTurn = conversationTurn('send-history');
  const turns = [historyTurn];
  const items = [messageItem(historyTurn.id, 'send-history-text', 0, sendHistory)];
  let releaseSend = () => {};
  let sendStarted;
  const sendPending = new Promise((resolve) => {
    sendStarted = resolve;
  });
  let extendReply = () => {};
  let sendFixture;
  sendFixture = await mockTurnConversation(sendPage, {
    turns,
    items,
    handle: async (call) => {
      if (call.method !== 'session/send') return undefined;
      const messageId = call.params.input_item_id;
      const text = call.params.input.content[0].text;
      await new Promise((resolve) => {
        releaseSend = resolve;
        sendStarted();
      });
      const turn = conversationTurn(`${messageId}-turn`, {
        parent: { kind: 'end_of_turn', turn_id: historyTurn.id },
        running: true,
      });
      const sent = messageItem(turn.id, messageId, 0, text, {
        source: { kind: 'user' },
        submission: {
          original_branch_id: turn.branch_id,
          original_mode: 'followup',
          queue_order: '1',
          created_at: turn.created_at,
        },
      });
      const reply = messageItem(
        turn.id,
        `${messageId}-reply`,
        1,
        `Reply ${text}\n\n`.repeat(12),
        {},
        'temporary',
      );
      turns.push(turn);
      items.push(sent, reply);
      sendFixture.event({ kind: 'history_changed', session_id: turn.session_id });
      (() => {
        const branch = {
          id: turn.branch_id,
          session_id: turn.session_id,
          fork: null,
          head: { kind: 'running', turn_id: turn.id },
        };
        setFixtureBranch(sendFixture.sockets.metadata, branch);
        return sendFixture.event({ kind: 'branches_changed', session_id: branch.session_id });
      })();
      extendReply = () => {
        reply.body.content[0].text += '\n\nLater stream';
        sendFixture.event({
          kind: 'items_changed',
          session_id: turn.session_id,
          turn_id: turn.id,
          item_ids: [reply.id],
        });
      };
      return null;
    },
  });
  await sendPage.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(sendPage);
  await sendPage.waitForFunction(atBottom);
  await sendPage.locator('#message-input').fill('Jump after send');
  await sendPage.locator('#conversation').evaluate((node) => {
    node.scrollTop = 80;
  });
  await sendPage.locator('#scroll-bottom').waitFor({ state: 'visible' });
  await sendPage.locator('#send').click();
  await sendPending;
  assert.equal(
    await sendPage.locator('#conversation').evaluate((node) => node.scrollTop),
    80,
    'A pending send stays put until accepted content changes the transcript',
  );
  releaseSend();
  await sendPage.getByText('Reply Jump after send').first().waitFor();
  await sendPage.waitForFunction(atBottom);
  assert.equal(
    await sendPage.locator('#scroll-bottom').getAttribute('aria-hidden'),
    'true',
    'Sending returns to the conversation tail, including the new AI output',
  );
  await sendPage.locator('#conversation').evaluate((node) => {
    node.scrollTop = 40;
    node.dispatchEvent(new Event('scroll'));
  });
  extendReply();
  await sendPage.getByText('Later stream', { exact: true }).waitFor();
  assert.equal(
    await sendPage.locator('#conversation').evaluate((node) => node.scrollTop),
    40,
    'Reading upward after sending still pauses tail following',
  );
  await sendPage.close();
  assert.deepEqual(errors, []);
  console.log(
    'Desktop/mobile layout, IME-safe Enter, multiline drafts, theme persistence, keyboard palette and send-to-tail pass',
  );
} finally {
  await browser.close();
}
