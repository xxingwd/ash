import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  makeMessage,
  makeBranch,
  makeSession,
  textPart,
  toolPart,
  mockRpc,
  waitForApp,
  zeroUsage,
  toolPreview,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
await page.addInitScript(() => {
  window.scrollErrors = [];
  window.addEventListener('error', (event) => window.scrollErrors.push(event.message));
});
const project = { id: 'scroll-project', directory: '/fixture/scroll', name: '滚动检查', archived: false };
const session = makeSession('scroll-session', project.id);
const short = makeSession('scroll-short', project.id, { title: '短滚动会话' });
const tools = Array.from({ length: 30 }, (_, i) =>
  toolPart({
    id: `tool-${i}`,
    name: 'bash',
    preview: toolPreview(`echo ${i}`),
    input: { command: `echo ${i}` },
    result: {
      kind: 'ok',
      text: Array.from({ length: 80 }, (_, line) => `输出 ${i}:${line} ${'内容 '.repeat(12)}`).join('\n'),
      attachments: [],
    },
  }),
);
const messages = Array.from({ length: 80 }, (_, i) =>
  makeMessage(
    `row-${i}`,
    session.id,
    i === 60
      ? [...tools, textPart('answer', '工具执行完成。')]
      : [textPart(`text-${i}`, Array(8).fill(`历史消息 ${i}，检查卸载和恢复后的阅读位置。`).join('\n\n'))],
    { parent_id: i ? `row-${i - 1}` : null },
  ),
);
messages[61] = makeMessage(
  'row-61',
  session.id,
  [
    {
      id: 'live-thought',
      body: {
        kind: 'reasoning',
        text: Array.from({ length: 20 }, (_, i) => `正在处理内容 ${i}。`).join('\n\n'),
        elapsed_seconds: 1,
        finished: false,
      },
    },
  ],
  {
    parent_id: 'row-60',
    execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
  },
);
messages[62] = makeMessage(
  'row-62',
  session.id,
  tools.slice(0, 3).map((part) => ({
    ...part,
    id: `sizing-${part.id}`,
    body: { ...part.body, call_id: `sizing-${part.id}` },
  })),
  { parent_id: 'row-61' },
);
messages[63] = makeMessage(
  'row-63',
  session.id,
  [
    {
      id: 'stream-thought',
      body: {
        kind: 'reasoning',
        text: 'Expanded reasoning survives remount.',
        elapsed_seconds: 1,
        finished: true,
      },
    },
    ...tools.map((part) => ({
      ...part,
      id: `stream-${part.id}`,
      body: { ...part.body, call_id: `stream-${part.id}` },
    })),
  ],
  {
    parent_id: 'row-62',
    execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
  },
);
messages[64] = makeMessage(
  'row-64',
  session.id,
  [
    ...Array.from({ length: 30 }, (_, index) =>
      textPart(
        `font-part-${index}`,
        `Part ${index}: ${'Reviewing font changes must refresh the natural height of offscreen paragraphs. '.repeat(20)}`,
      ),
    ),
    textPart('font-answer', 'Font change answer.'),
  ],
  { parent_id: 'row-63' },
);
let serial = 0;
let sessionRegistration;
await page.addInitScript(
  ({ project, session }) =>
    localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id })),
  { project, session },
);
const sockets = await mockRpc(page, (call) => {
  if (call.method === 'initialize') return { protocol_version: 12, instance_id: 'fixture-instance' };
  if (call.method === 'model/list') return { current: '', choices: [] };
  if (call.method === 'subscription/unsubscribe') return null;
  if (call.method === 'subscription/subscribe') {
    const scope = call.params.scope;
    const subscription_id = String(++serial);
    if (scope.kind === 'session' && scope.session_id === session.id) sessionRegistration = subscription_id;
    return {
      subscription_id,
      snapshot: {
        scope,
        projects: scope.kind === 'projects' ? [project] : [],
        sessions: scope.kind === 'projects' ? [] : [session, short],
        messages:
          scope.kind !== 'session'
            ? []
            : scope.session_id === session.id
              ? messages
              : [makeMessage('short-message', short.id, [textPart('short-text', '短会话正文。')])],
        branches:
          scope.kind === 'session'
            ? [makeBranch(scope.session_id, scope.session_id === session.id ? 'row-79' : 'short-message')]
            : [],
      },
    };
  }
  throw new Error(`Unexpected scroll RPC: ${call.method}`);
});
const emit = (message) => {
  for (const socket of sockets) sockets.emitMessage(socket, message, sessionRegistration);
};
const frames = () =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const waitForBottom = () =>
  page.waitForFunction(() => {
    const host = document.querySelector('#conversation');
    return host && host.scrollHeight - host.clientHeight - host.scrollTop <= 1;
  });
const pauseFrames = () =>
  page.evaluate(() => {
    const request = window.requestAnimationFrame.bind(window);
    const cancel = window.cancelAnimationFrame.bind(window);
    const pending = new Map();
    let serial = 0;
    window.requestAnimationFrame = (callback) => {
      const id = --serial;
      pending.set(id, callback);
      return id;
    };
    window.cancelAnimationFrame = (id) => {
      if (id < 0) pending.delete(id);
      else cancel(id);
    };
    window.resumeScrollFrames = () => {
      window.requestAnimationFrame = request;
      window.cancelAnimationFrame = cancel;
      for (const callback of pending.values()) request(callback);
      pending.clear();
    };
  });
const processAnchor = (node) => {
  const rect = node.getBoundingClientRect();
  const part = [...node.querySelectorAll('[data-part]')].find((part) => {
    const bounds = part.getBoundingClientRect();
    return bounds.top < rect.bottom && bounds.bottom > rect.top;
  });
  return { id: part.dataset.part, offset: part.getBoundingClientRect().top - rect.top };
};
async function assertProcessAnchor(scroller, expected, message) {
  const actual = await scroller.evaluate(processAnchor);
  assert.equal(actual.id, expected.id, message);
  assert.ok(
    Math.abs(actual.offset - expected.offset) < 1,
    `${message}: ${JSON.stringify({ actual, expected })}`,
  );
}
const slot = (id) => page.locator(`.conversation-slot[data-message-key="row-${id}"]`);
async function reveal(id) {
  await slot(id).evaluate((node) => {
    const host = document.querySelector('#conversation');
    host.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -1 }));
    node.scrollIntoView({ block: 'center' });
  });
  await page.locator(`#message-row-${id}`).waitFor({ state: 'attached' });
  await frames();
}
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  const returnButton = page.locator('#scroll-bottom');
  await page.locator('.session-row[data-session="scroll-short"]').first().click();
  await page.locator('#message-short-message').waitFor({ state: 'attached' });
  await frames();
  await returnButton.waitFor({ state: 'hidden' });
  assert.equal(await returnButton.isVisible(), false, 'A short session starts at the bottom');
  await page.locator('.session-row[data-session="scroll-session"]').first().click();
  await frames();
  const readingTop = await page.locator('#conversation').evaluate((host) => {
    host.scrollTop = host.scrollHeight - host.clientHeight - 200;
    host.dispatchEvent(new Event('scroll'));
    return host.scrollTop;
  });
  assert.equal(await returnButton.isVisible(), true, 'Reading upward shows the return button');
  await page.locator('.session-row[data-session="scroll-short"]').first().click();
  await page.locator('#message-short-message').waitFor({ state: 'attached' });
  await frames();
  await returnButton.waitFor({ state: 'hidden' });
  assert.equal(
    await returnButton.isVisible(),
    false,
    'Switching to a cached session already at the bottom clears the previous return button',
  );
  await page.locator('.session-row[data-session="scroll-session"]').first().click();
  await frames();
  assert.equal(await returnButton.isVisible(), true, 'Returning to a paused session restores its button');
  assert.ok(
    Math.abs((await page.locator('#conversation').evaluate((host) => host.scrollTop)) - readingTop) <= 1,
    'Switching sessions preserves the paused reading position',
  );
  await page.getByRole('link', { name: 'Agent 看板', exact: true }).click();
  await page.locator('.agent-card[data-session="scroll-session"] .agent-card-title:visible').first().click();
  await frames();
  const previewTop = await page.locator('#conversation-preview').evaluate((host) => {
    host.scrollTop = host.scrollHeight - host.clientHeight - 300;
    host.dispatchEvent(new Event('scroll'));
    return host.scrollTop;
  });
  assert.equal(await page.locator('#scroll-bottom-preview').isVisible(), true);
  await page.getByRole('tab', { name: '信息', exact: true }).click();
  await frames();
  await page.locator('.right-rail').getByRole('tab', { name: '会话', exact: true }).click();
  await frames();
  assert.ok(
    Math.abs((await page.locator('#conversation-preview').evaluate((host) => host.scrollTop)) - previewTop) <=
      1,
    'Hiding and revealing the preview preserves its independent paused reading position',
  );
  assert.equal(await page.locator('#scroll-bottom-preview').isVisible(), true);
  await page
    .getByRole('navigation', { name: '导航模式' })
    .getByRole('link', { name: '会话', exact: true })
    .click();
  await frames();
  assert.ok(
    Math.abs((await page.locator('#conversation').evaluate((host) => host.scrollTop)) - readingTop) <= 1,
    'Remounting the conversation after visiting the board restores its paused reading position',
  );
  assert.equal(await returnButton.isVisible(), true, 'Remounting restores the paused return button');
  await pauseFrames();
  await page
    .locator('.session-row[data-session="scroll-short"]')
    .first()
    .evaluate((node) => node.click());
  await page
    .locator('.session-row[data-session="scroll-session"]')
    .first()
    .evaluate((node) => node.click());
  await page.evaluate(() => window.resumeScrollFrames());
  await frames();
  assert.ok(
    Math.abs((await page.locator('#conversation').evaluate((host) => host.scrollTop)) - readingTop) <= 1,
    'Rapid session switches discard stale frame work without losing the final reading position',
  );
  assert.equal(await returnButton.isVisible(), true);
  await page.locator('.session-row[data-session="scroll-short"]').first().click();
  await frames();
  await page.locator('#conversation').evaluate((host) => (host.style.display = 'none'));
  await page.locator('.session-row[data-session="scroll-session"]').first().click();
  await frames();
  await page.locator('#conversation').evaluate((host) => host.style.removeProperty('display'));
  await frames();
  assert.ok(
    Math.abs((await page.locator('#conversation').evaluate((host) => host.scrollTop)) - readingTop) <= 1,
    'A hidden viewport defers target restoration until it can be measured',
  );
  assert.equal(await returnButton.isVisible(), true);
  await returnButton.click();
  await page.locator('.session-row[data-session="scroll-short"]').first().click();
  await page.locator('.session-row[data-session="scroll-session"]').first().click();
  await frames();
  await waitForBottom();
  await returnButton.waitFor({ state: 'hidden' });
  assert.equal(await returnButton.isVisible(), false, 'A long session at the bottom keeps the button hidden');
  await page.setViewportSize({ width: 1440, height: 700 });
  await frames();
  assert.ok(
    await page
      .locator('#conversation')
      .evaluate((host) => host.scrollHeight - host.clientHeight - host.scrollTop <= 1),
    'Shrinking the viewport keeps a tail-following conversation at the bottom',
  );
  await page.locator('#message-input').fill(Array(8).fill('输入区变高时继续跟随末尾').join('\n'));
  await frames();
  assert.ok(
    await page
      .locator('#conversation')
      .evaluate((host) => host.scrollHeight - host.clientHeight - host.scrollTop <= 1),
    'Growing the composer keeps a tail-following conversation at the bottom',
  );
  await returnButton.waitFor({ state: 'hidden' });
  assert.equal(await returnButton.isVisible(), false, 'Layout changes keep the tail button synchronized');
  await page.locator('#message-input').fill('');
  await page.setViewportSize({ width: 1440, height: 960 });
  await frames();

  await page.getByRole('button', { name: '更早的记录', exact: true }).evaluate((node) => node.click());
  await page.waitForFunction(
    () => document.querySelector('.conversation-list')?.dataset.messageCount === '80',
  );
  await page.waitForFunction(() => document.querySelectorAll('.conversation-entry').length < 20);
  const mounted = await page.locator('.conversation-entry').count();
  await page.evaluate(async () => {
    const { actions } = await import('/src/actions.ts');
    const { ui } = await import('/src/store.ts');
    const descriptor = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
    const host = document.querySelector('#conversation');
    window.messagePlacements = [];
    Object.defineProperty(host, 'scrollTop', {
      configurable: true,
      get() {
        return descriptor.get.call(this);
      },
      set(top) {
        window.messagePlacements.push(top);
        descriptor.set.call(this, top);
      },
    });
    window.restoreMessagePlacement = () => delete host.scrollTop;
    actions.jumpToMessage('row-0', { paneId: 'primary', view: ui.opened });
  });
  await page.locator('#message-row-0 .conversation-step').waitFor({ state: 'attached' });
  await frames();
  const placements = await page.evaluate(() => {
    window.restoreMessagePlacement();
    return window.messagePlacements;
  });
  assert.equal(placements.length, 1, 'Message navigation mounts its target before placing it exactly once');
  assert.ok(
    await page.locator('#message-row-0 .conversation-step').evaluate((node) => {
      const bounds = node.getBoundingClientRect();
      const host = document.querySelector('#conversation').getBoundingClientRect();
      return bounds.bottom > host.top && bounds.top < host.bottom;
    }),
    'The mounted navigation target is visible',
  );
  await page.evaluate(async () => {
    const { actions } = await import('/src/actions.ts');
    const { ui } = await import('/src/store.ts');
    const host = document.querySelector('#conversation');
    const scrolled = new Promise((resolve) => host.addEventListener('scroll', resolve, { once: true }));
    actions.jumpToMessage('row-79', { paneId: 'primary', view: ui.opened });
    await scrolled;
  });
  await frames();
  assert.equal(
    await page.evaluate(
      async () =>
        (await import('/src/pane-state.ts')).readingFor('primary', 'scroll-project/scroll-session').following,
    ),
    false,
    'Programmatic message navigation preserves the explicit decision to pause following',
  );
  await pauseFrames();
  await page.evaluate(async () => {
    const { actions } = await import('/src/actions.ts');
    const { ui } = await import('/src/store.ts');
    actions.jumpToMessage('row-79', { paneId: 'primary', view: ui.opened });
    document.querySelector('#scroll-bottom').click();
    window.resumeScrollFrames();
  });
  await waitForBottom();
  assert.ok(
    await page
      .locator('#conversation')
      .evaluate((host) => host.scrollHeight - host.clientHeight - host.scrollTop <= 1),
    'An explicit return to bottom supersedes an earlier queued message navigation',
  );
  await returnButton.waitFor({ state: 'hidden' });
  assert.equal(await returnButton.isVisible(), false);
  await page.locator('#conversation').evaluate((host) => (host.style.display = 'none'));
  await page.evaluate(async () => {
    const { actions } = await import('/src/actions.ts');
    const { ui } = await import('/src/store.ts');
    actions.jumpToMessage('row-0', { paneId: 'primary', view: ui.opened });
  });
  await frames();
  assert.equal(
    await page.evaluate(
      async () =>
        (await import('/src/pane-state.ts')).readingFor('primary', 'scroll-project/scroll-session').jumpTo,
    ),
    'row-0',
    'A hidden viewport does not consume its pending message navigation',
  );
  await page.locator('#conversation').evaluate((host) => host.style.removeProperty('display'));
  await frames();
  assert.ok(
    await page.locator('#message-row-0 .conversation-step').evaluate((node) => {
      const bounds = node.getBoundingClientRect();
      const host = document.querySelector('#conversation').getBoundingClientRect();
      return bounds.bottom > host.top && bounds.top < host.bottom;
    }),
    'Showing the viewport completes pending navigation',
  );
  const historyBeforeMissing = await page.evaluate(async () => {
    const { actions } = await import('/src/actions.ts');
    const { ui } = await import('/src/store.ts');
    const reading = (await import('/src/pane-state.ts')).readingFor(
      'primary',
      'scroll-project/scroll-session',
    );
    const saved = reading.historyStart;
    actions.jumpToMessage('missing-message', { paneId: 'primary', view: ui.opened });
    return saved;
  });
  await frames();
  assert.deepEqual(
    await page.evaluate(async () => {
      const reading = (await import('/src/pane-state.ts')).readingFor(
        'primary',
        'scroll-project/scroll-session',
      );
      return { jumpTo: reading.jumpTo, historyStart: reading.historyStart };
    }),
    { jumpTo: undefined, historyStart: historyBeforeMissing },
    'A target absent from loaded history is discarded without replacing the loaded-history boundary',
  );
  for (const top of [3000, 6000, 9000, 6000]) {
    await page.locator('#conversation').evaluate((node, top) => {
      node.scrollTop = top;
    }, top);
    await frames();
    assert.ok(
      Math.abs((await page.locator('#conversation').evaluate((node) => node.scrollTop)) - top) < 1,
      'Virtualization does not fight scrolling without wheel events',
    );
  }
  await reveal(60);
  const row = page.locator('#message-row-60');
  assert.equal(
    await row.locator('.message-status').getAttribute('aria-expanded'),
    'false',
    'Finished messages default to a collapsed process',
  );
  await row.locator('.message-status').click();
  await row.locator('button.tool-block').evaluateAll((nodes) => nodes.forEach((node) => node.click()));
  for (const detail of await row.locator('.tool-result').all()) {
    await detail.scrollIntoViewIfNeeded();
    await detail.locator('.tool-output').waitFor({ state: 'attached' });
  }
  await page.waitForFunction(() => document.querySelectorAll('#message-row-60 .tool-output').length === 30);
  const processWindow = row.locator('.process-window');
  await row
    .locator('.process-window > .conversation-step[data-measured]')
    .first()
    .waitFor({ state: 'attached' });
  await frames();

  // Skipping offscreen rendering must preserve the full natural content height at every width.
  for (const width of [1440, 375, 1440]) {
    await page.setViewportSize({ width, height: 960 });
    await frames();
    const measured = await processWindow.evaluate((node) => node.scrollHeight);
    const override = await page.addStyleTag({
      content:
        '.process-window > .conversation-step { content-visibility: visible !important; contain-intrinsic-block-size: none !important; }',
    });
    const natural = await processWindow.evaluate((node) => node.scrollHeight);
    await override.evaluate((node) => node.remove());
    await frames();
    const gaps = await page.locator('.conversation-slot:has(> .conversation-content)').evaluateAll((nodes) =>
      nodes
        .map((node) => ({
          id: node.dataset.messageKey,
          gap: node.getBoundingClientRect().height - node.firstElementChild.getBoundingClientRect().height,
        }))
        .filter(({ gap }) => gap > 1),
    );
    assert.deepEqual(gaps, [], `Resizing to ${width}px leaves no stale message shell height`);
    assert.ok(
      Math.abs(measured - natural) <= 2,
      `Measured process height matches natural layout at ${width}px: ${measured}/${natural}`,
    );
  }
  const largerText = await page.addStyleTag({ content: 'html { font-size: 20px !important; }' });
  await frames();
  const enlarged = await processWindow.evaluate((node) => node.scrollHeight);
  const naturalText = await page.addStyleTag({
    content:
      '.process-window > .conversation-step { content-visibility: visible !important; contain-intrinsic-block-size: none !important; }',
  });
  const naturalEnlarged = await processWindow.evaluate((node) => node.scrollHeight);
  await naturalText.evaluate((node) => node.remove());
  assert.ok(
    Math.abs(enlarged - naturalEnlarged) <= 2,
    `Text scaling refreshes intrinsic heights: ${enlarged}/${naturalEnlarged}`,
  );
  await largerText.evaluate((node) => node.remove());
  await frames();
  await processWindow.evaluate((node) => {
    node.scrollTop = 120;
  });
  const output = row.locator('[data-call="tool-0"] .tool-output-content .tool-scroll');
  await frames();
  const processTop = await processWindow.evaluate((node) => node.scrollTop);
  assert.ok(processTop > 0);
  assert.equal(
    await output.evaluate((node) => node.scrollHeight - node.clientHeight),
    0,
    'Expanded output uses the process scrollport rather than a nested one',
  );
  const before = await slot(60).evaluate((node) => node.getBoundingClientRect().height);
  await page.locator('#message-input').focus();
  await reveal(79);
  await row.waitFor({ state: 'detached' });
  const placeholder = await slot(60).evaluate((node) => node.getBoundingClientRect().height);
  assert.ok(Math.abs(before - placeholder) < 1, 'Unloaded messages retain their exact measured height');
  await reveal(60);
  assert.equal(await row.locator('.message-status').getAttribute('aria-expanded'), 'true');
  assert.equal(await row.locator('button.tool-block[aria-expanded="true"]').count(), 30);
  await frames();
  assert.ok(
    Math.abs((await processWindow.evaluate((node) => node.scrollTop)) - processTop) < 1,
    'Process scroll position survives message remount',
  );
  // Offscreen details load only when their call becomes visible again.
  await row.locator('[data-call="tool-0"]').scrollIntoViewIfNeeded();
  await output.waitFor({ state: 'attached' });
  await frames();
  assert.equal(
    await output.evaluate((node) => node.scrollHeight - node.clientHeight),
    0,
    'Remounting keeps tool output in the shared process scrollport',
  );
  await processWindow.evaluate((node, top) => {
    node.scrollTop = top;
  }, processTop);
  await frames();

  await page.locator('.session-row[data-session="scroll-short"]').first().click();
  await page.locator('#message-short-message').waitFor({ state: 'attached' });
  await page.locator('.session-row[data-session="scroll-session"]').first().click();
  await row.waitFor({ state: 'attached' });
  await frames();
  assert.equal(await row.locator('.message-status').getAttribute('aria-expanded'), 'true');
  assert.equal(await row.locator('button.tool-block[aria-expanded="true"]').count(), 30);
  assert.equal(
    await processWindow.evaluate((node) => node.scrollTop),
    processTop,
    'Session switching preserves process reading',
  );
  await row.locator('[data-call="tool-0"]').scrollIntoViewIfNeeded();
  await output.waitFor({ state: 'attached' });
  await frames();
  assert.equal(
    await output.evaluate((node) => node.scrollHeight - node.clientHeight),
    0,
    'Session switching does not introduce nested output scrolling',
  );
  // A focused control must keep its exact DOM identity even when scrolled far away.
  const button = row.locator('button.tool-block').first();
  await button.focus();
  const focused = await button.elementHandle();
  await reveal(79);
  assert.ok(await focused.evaluate((node) => node.isConnected && node === document.activeElement));
  await page.locator('#message-input').focus();
  await row.waitFor({ state: 'detached' });

  await reveal(55);
  await page
    .locator('#message-row-55 .markdown p')
    .first()
    .evaluate((node) => {
      const range = document.createRange();
      range.selectNodeContents(node);
      const selection = getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      window.selectedParagraph = node;
      window.originalSelection = {
        anchor: selection.anchorNode,
        anchorOffset: selection.anchorOffset,
        focus: selection.focusNode,
        focusOffset: selection.focusOffset,
      };
    });
  await frames();
  const selected = await page.evaluate(() => getSelection().toString());
  await reveal(79);
  assert.ok(
    await page.evaluate(() => window.selectedParagraph.isConnected && getSelection().toString().length > 0),
  );
  assert.equal(await page.evaluate(() => getSelection().toString()), selected);
  assert.ok(
    await page.evaluate(() => {
      const selection = getSelection(),
        original = window.originalSelection;
      return (
        selection.anchorNode === original.anchor &&
        selection.anchorOffset === original.anchorOffset &&
        selection.focusNode === original.focus &&
        selection.focusOffset === original.focusOffset
      );
    }),
    'Selection keeps its original boundary nodes and offsets',
  );
  await page.evaluate(() => getSelection().removeAllRanges());
  await page.locator('#message-row-55').waitFor({ state: 'detached' });
  await reveal(61);
  const thoughtClock = new Date(await page.evaluate(() => Date.now()));
  await page.clock.install({ time: thoughtClock });
  await page.clock.setFixedTime(thoughtClock);
  // Use elapsed text as the baseline: the thought can mount while revealing older rows.
  const initialThoughtSeconds = await page
    .locator('#message-row-61 .thought-time')
    .evaluate((node) => Number(node.textContent.match(/(\d+)s/)[1]));
  await page.clock.setFixedTime(thoughtClock.getTime() + 2000);
  await page.clock.runFor(1000);
  const thoughtScroll = page.locator('#message-row-61 .thought-scroll');
  await thoughtScroll.evaluate((node) => {
    node.scrollTop = 20;
    node.dispatchEvent(new Event('scroll'));
  });
  await frames();
  await page.locator('#message-input').focus();
  await reveal(79);
  await page.locator('#message-row-61').waitFor({ state: 'detached' });
  await page.clock.setFixedTime(thoughtClock.getTime() + 6000);
  await page.clock.runFor(1000);
  await reveal(61);
  assert.equal(
    await thoughtScroll.evaluate((node) => node.scrollTop),
    20,
    'Remount preserves the paused thought reading position',
  );
  const remountedSeconds = await page
    .locator('#message-row-61 .thought-time')
    .evaluate((node) => Number(node.textContent.match(/(\d+)s/)[1]));
  assert.ok(remountedSeconds >= initialThoughtSeconds + 6, 'Remount does not restart the thought clock');
  messages[61].parts[0].body.text += '\n\n更多思考';
  emit(messages[61]);
  await frames();
  assert.equal(
    await thoughtScroll.evaluate((node) => node.scrollTop),
    20,
    'Streaming after remount keeps following paused',
  );
  const thoughtStatus = page.locator('#message-row-61 .message-status');
  assert.equal(
    await thoughtStatus.getAttribute('aria-expanded'),
    null,
    'A lone live thought has no completed process to toggle',
  );
  assert.ok(
    await thoughtScroll.evaluate((node) => {
      const step = node.closest('.conversation-step');
      return (
        !!node.closest('.process-window') &&
        !!step &&
        step.hasAttribute('data-retained') &&
        !step.hasAttribute('data-process') &&
        !step.hidden
      );
    }),
    'A lone live thought stays retained in the same process timeline',
  );
  await page.locator('#message-row-61 .thought-block > .disclosure-trigger').click();
  await page.locator('#message-input').focus();
  await reveal(79);
  await page.locator('#message-row-61').waitFor({ state: 'detached' });
  await reveal(61);
  assert.equal(
    await page
      .locator('#message-row-61 .thought-block')
      .evaluate((node) => node.hasAttribute('data-expanded')),
    false,
    'A manually folded live thought stays folded after remount',
  );
  await reveal(62);
  const sizing = page.locator('#message-row-62');
  await sizing.getByRole('button', { name: '展开过程', exact: true }).click();
  await sizing.locator('button.tool-block').evaluateAll((nodes) => nodes.forEach((node) => node.click()));
  await sizing.locator('.process-window').evaluate((node) => {
    node.scrollTop = 0;
  });
  await frames();
  await sizing.locator('button.tool-block').first().click();
  await page.waitForFunction(() => {
    const frame = document.querySelector('#message-row-62 .process-frame');
    if (
      frame
        .getAnimations({ subtree: true })
        .some(
          (animation) =>
            animation.effect.getComputedTiming().iterations !== Infinity &&
            (animation.playState === 'running' || animation.pending),
        )
    )
      return false;
    const node = frame.querySelector('.process-window');
    const thumb = frame.querySelector(
      ':scope > .scroll-area > .scroll-viewport > .scroll-overlay > .scroll-track > .scroll-thumb',
    );
    return (
      Math.abs(parseFloat(thumb.style.height) - Math.max(28, node.clientHeight ** 2 / node.scrollHeight)) < 1
    );
  });
  const thumbSize = await sizing.locator('.process-frame').evaluate((frame) => {
    const node = frame.querySelector('.process-window');
    return {
      actual: parseFloat(
        frame.querySelector(
          ':scope > .scroll-area > .scroll-viewport > .scroll-overlay > .scroll-track > .scroll-thumb',
        ).style.height,
      ),
      expected: Math.max(28, node.clientHeight ** 2 / node.scrollHeight),
    };
  });
  assert.ok(
    Math.abs(thumbSize.actual - thumbSize.expected) < 1,
    `Tool disclosure updates the scroll thumb without scrolling: ${JSON.stringify(thumbSize)}`,
  );
  const processViewport = sizing.locator('.process-window');
  await processViewport.evaluate((node) => {
    node.scrollTop = 100;
  });
  await frames();
  const processThumb = sizing.locator(
    '.process-frame > .scroll-area > .scroll-viewport > .scroll-overlay > .scroll-track > .scroll-thumb',
  );
  const thumbBox = await processThumb.boundingBox();
  await page.mouse.move(thumbBox.x + thumbBox.width / 2, thumbBox.y + thumbBox.height / 2);
  await page.mouse.down();
  await page.mouse.move(thumbBox.x + thumbBox.width / 2, thumbBox.y + thumbBox.height / 2 + 60, { steps: 5 });
  await page.mouse.up();
  assert.ok(
    await processViewport.evaluate((node) => node.scrollTop > 100),
    'Dragging the visible process thumb scrolls its viewport',
  );

  await reveal(64);
  const fontRow = page.locator('#message-row-64');
  await fontRow.getByRole('button', { name: '展开过程', exact: true }).click();
  await fontRow.locator('[data-part="font-part-29"]').waitFor();
  await frames();
  await page.evaluate(() => {
    document.documentElement.style.setProperty('--font-family', 'monospace');
    window.dispatchEvent(new Event('ash-font-change'));
  });
  await frames();
  const fontHeight = await fontRow.locator('.process-window').evaluate((node) => node.scrollHeight);
  const naturalFont = await page.addStyleTag({
    content:
      '.process-window > .conversation-step { content-visibility: visible !important; contain-intrinsic-block-size: none !important; }',
  });
  const naturalFontHeight = await fontRow.locator('.process-window').evaluate((node) => node.scrollHeight);
  await naturalFont.evaluate((node) => node.remove());
  await page.evaluate(() => {
    document.documentElement.style.removeProperty('--font-family');
    window.dispatchEvent(new Event('ash-font-change'));
  });
  await frames();
  assert.ok(
    Math.abs(fontHeight - naturalFontHeight) <= 2,
    `Changing fonts at the same width refreshes offscreen process heights: ${fontHeight}/${naturalFontHeight}`,
  );
  await page.waitForFunction(() => document.querySelectorAll('.conversation-entry').length < 20, undefined, {
    timeout: 5000,
  });

  await reveal(63);
  const runningStatus = page.locator('#message-row-63 .message-status');
  assert.equal(
    await runningStatus.getAttribute('aria-expanded'),
    'true',
    'Completed work defaults to open while the message is running',
  );
  await runningStatus.click();
  await runningStatus.click();
  const streaming = page.locator('#message-row-63 .process-window');
  await streaming.evaluate((node) => {
    node.scrollIntoView({ block: 'center' });
    node.scrollTop = node.scrollHeight;
  });
  await frames();
  await page.locator('#message-row-63 button.tool-block').last().click();
  await page.locator('#message-row-63 [data-call="stream-tool-29"] .tool-output').waitFor({
    state: 'attached',
  });
  await frames();
  // Disclosure motion can replace an animation; wait for the current subtree to settle
  // rather than rejecting when a superseded animation's finished promise is canceled.
  await page.waitForFunction(
    () =>
      !document
        .querySelector('#message-row-63 .process-window')
        .getAnimations({ subtree: true })
        .some(
          (animation) =>
            animation.effect.getComputedTiming().iterations !== Infinity &&
            (animation.playState === 'running' || animation.pending),
        ),
  );
  const openedToolTop = await streaming.evaluate((node) => node.scrollTop);
  messages[63] = {
    ...messages[63],
    execution: { ...messages[63].execution, usage: { ...zeroUsage, output_tokens: 16 } },
  };
  emit(messages[63]);
  await frames();
  assert.equal(
    await streaming.evaluate((node) => node.scrollTop),
    openedToolTop,
    'Opening tool details pauses process following during subsequent streaming updates',
  );
  const growth = textPart('stream-growth', 'Growth after opening. '.repeat(40));
  messages[63] = { ...messages[63], parts: [...messages[63].parts, growth] };
  emit(messages[63]);
  await frames();
  assert.equal(
    await streaming.evaluate((node) => node.scrollTop),
    openedToolTop,
    'Growth after opening a tool does not resume tail following',
  );
  assert.ok(
    await streaming.evaluate((node) => {
      const control = node.querySelector('button.tool-block[aria-expanded="true"]').getBoundingClientRect();
      const view = node.getBoundingClientRect();
      return control.bottom > view.top && control.top < view.bottom;
    }),
    'The opened tool stays in view while later output arrives',
  );
  await page.locator('#message-row-63 button.tool-block').last().click();
  await streaming.evaluate((node) => {
    node.scrollTop = 120;
  });
  await frames();
  const streamingAnchor = await streaming.evaluate(processAnchor);
  await page.locator('#message-input').focus();
  await reveal(79);
  await page.locator('#message-row-63').waitFor({ state: 'detached' });
  // Control the projection/render boundary to cover an update before the first restored frame.
  await pauseFrames();
  await slot(63).evaluate((node) => node.scrollIntoView({ block: 'center' }));
  await page.locator('#message-row-63').waitFor({ state: 'attached' });
  messages[63] = {
    ...messages[63],
    execution: { ...messages[63].execution, usage: { ...zeroUsage, output_tokens: 17 } },
  };
  await page.evaluate(async (execution) => {
    const { facts, conversation } = await import('/src/store.ts');
    facts.apply({
      kind: 'message_update',
      update: {
        session_id: 'scroll-session',
        message_id: 'row-63',
        state: { role: 'assistant', execution },
        overview: null,
        parts: [],
        operations: [],
      },
    });
    conversation.publish();
  }, messages[63].execution);
  await page
    .locator('#message-row-63 .message-stats')
    .getByText('17 out', { exact: true })
    .waitFor({ state: 'attached' });
  await page.evaluate(() => window.resumeScrollFrames());
  await frames();
  assert.equal(
    await streaming.evaluate((node) => node.scrollTop),
    120,
    'A stream update before the first restored frame preserves the process reading position',
  );
  await assertProcessAnchor(
    streaming,
    streamingAnchor,
    'A stream update before the first restored frame preserves the visible Part and offset',
  );
  await reveal(79);
  await page.locator('#message-row-63').waitFor({ state: 'detached' });
  await pauseFrames();
  await slot(63).evaluate((node) => node.scrollIntoView({ block: 'center' }));
  await page.locator('#message-row-63').waitFor({ state: 'attached' });
  await slot(79).evaluate((node) => node.scrollIntoView({ block: 'center' }));
  await page.locator('#message-row-63').waitFor({ state: 'detached' });
  await page.evaluate(() => window.resumeScrollFrames());
  await frames();
  await reveal(63);
  assert.equal(
    await streaming.evaluate((node) => node.scrollTop),
    120,
    'Unmounting before restoration paints keeps the pending reading position',
  );
  await assertProcessAnchor(
    streaming,
    streamingAnchor,
    'Unmounting before restoration paints preserves the visible Part and offset',
  );
  await page.locator('#message-row-63 .thought-block > .disclosure-trigger').evaluate((node) => node.click());
  await frames();
  await page.waitForFunction(
    () =>
      !document
        .querySelector('#message-row-63 .process-window')
        .getAnimations({ subtree: true })
        .some(
          (animation) =>
            animation.effect.getComputedTiming().iterations !== Infinity &&
            (animation.playState === 'running' || animation.pending),
        ),
  );
  await streaming.evaluate((node) => {
    node.scrollTop = 0;
  });
  await frames();
  await streaming.evaluate((node) => {
    node.dispatchEvent(new WheelEvent('wheel', { deltaY: 1 }));
    node.scrollTop = node.scrollHeight;
    node.dispatchEvent(new Event('scroll'));
  });
  await frames();
  assert.equal(
    await page.evaluate(async () => {
      const { readingFor } = await import('/src/pane-state.ts');
      return readingFor('primary', 'scroll-project/scroll-session').messages.get('row-63').process.following;
    }),
    true,
    'Returning to the process tail resumes following before remount',
  );
  await page.locator('#message-input').focus();
  await reveal(79);
  await page.locator('#message-row-63').waitFor({ state: 'detached' });
  await reveal(63);
  assert.equal(
    await page
      .locator('#message-row-63 .thought-block')
      .evaluate((node) => node.hasAttribute('data-expanded')),
    true,
  );
  assert.equal(
    await page.evaluate(async () => {
      const { readingFor } = await import('/src/pane-state.ts');
      return readingFor('primary', 'scroll-project/scroll-session').messages.get('row-63').process.following;
    }),
    true,
    'Restoring an expanded disclosure preserves the resumed following intent',
  );
  assert.ok(
    await streaming.evaluate((node) => node.scrollHeight - node.clientHeight - node.scrollTop <= 1),
    'Restoring a following process stays at its tail as the disclosure height is remeasured',
  );
  messages[63] = {
    ...messages[63],
    parts: [
      ...messages[63].parts,
      textPart('stream-tail', Array(20).fill('More streaming text after restoration.').join('\n\n')),
      {
        id: 'stream-last-thought',
        body: {
          kind: 'reasoning',
          text: 'Keyboard disclosure content. '.repeat(100),
          elapsed_seconds: 1,
          finished: false,
        },
      },
    ],
  };
  emit(messages[63]);
  await frames();
  assert.ok(
    await streaming.evaluate((node) => node.scrollHeight - node.clientHeight - node.scrollTop <= 1),
    'Restoring an expanded disclosure preserves a resumed tail-following state',
  );
  // Programmatic following keeps the idle scrollbar hidden. Activate it as a reader would,
  // then return to the live tail before testing that a thumb drag pauses following.
  await streaming.evaluate((node) => {
    node.closest('.conversation').dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -1 }));
    node.scrollIntoView({ block: 'center' });
  });
  await page.waitForFunction(() => {
    const node = document.querySelector('#message-row-63 .process-window');
    const view = node.getBoundingClientRect();
    const host = node.closest('.conversation').getBoundingClientRect();
    return view.top >= host.top && view.bottom <= host.bottom;
  });
  const processBox = await streaming.boundingBox();
  // Disclosure measurement can still move preceding messages. Let Playwright check
  // stable geometry and pointer hit testing instead of reusing absolute page coordinates.
  await streaming.hover({ position: { x: processBox.width - 1, y: processBox.height / 2 } });
  await page.mouse.wheel(0, -120);
  await page.waitForFunction(() => {
    const node = document.querySelector('#message-row-63 .process-window');
    return (
      node.scrollHeight - node.clientHeight - node.scrollTop > 24 &&
      node.parentElement.classList.contains('scroll-active')
    );
  });
  await page.mouse.wheel(0, 200);
  await page.waitForFunction(() => {
    const node = document.querySelector('#message-row-63 .process-window');
    return (
      node.scrollHeight - node.clientHeight - node.scrollTop <= 1 &&
      node.parentElement.classList.contains('scroll-active')
    );
  });
  assert.equal(
    await page.evaluate(async () => {
      const { readingFor } = await import('/src/pane-state.ts');
      return readingFor('primary', 'scroll-project/scroll-session').messages.get('row-63').process.following;
    }),
    true,
    'Returning to the live tail resumes process following before the drag',
  );
  const liveThumb = page.locator(
    '#message-row-63 .process-frame > .scroll-area > .scroll-viewport > .scroll-overlay > .scroll-track > .scroll-thumb',
  );
  await liveThumb.hover();
  assert.ok(
    await liveThumb.evaluate((node) => {
      const rect = node.getBoundingClientRect();
      return document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2) === node;
    }),
    'The active process thumb is the actual pointer hit target',
  );
  const liveBox = await liveThumb.boundingBox();
  await page.mouse.move(liveBox.x + liveBox.width / 2, liveBox.y + liveBox.height / 2);
  await page.mouse.down();
  await page.mouse.move(liveBox.x + liveBox.width / 2, liveBox.y + liveBox.height / 2 - 60, { steps: 5 });
  await page.mouse.up();
  const draggedReading = await streaming.evaluate((node) => node.scrollTop);
  assert.ok(
    await streaming.evaluate((node) => node.scrollHeight - node.clientHeight - node.scrollTop > 24),
    'Dragging the process scrollbar moves away from the live tail',
  );
  messages[63] = {
    ...messages[63],
    execution: { ...messages[63].execution, usage: { ...zeroUsage, output_tokens: 18 } },
  };
  emit(messages[63]);
  await frames();
  assert.equal(
    await streaming.evaluate((node) => node.scrollTop),
    draggedReading,
    'Streaming updates preserve reading after dragging the process scrollbar',
  );
  await streaming.evaluate((node) => {
    node.scrollTop = node.scrollHeight;
    node.dispatchEvent(new Event('scroll'));
  });
  await frames();
  const selectedReading = await streaming.evaluate((node) => {
    const outside = node.closest('.conversation-entry').querySelector('.message-result').firstChild;
    const inside = node.querySelector('[data-part="stream-tail"] p').firstChild;
    getSelection().setBaseAndExtent(outside, 0, inside, inside.textContent.length);
    window.processSelection = { outside, inside };
    return node.scrollTop;
  });
  messages[63] = {
    ...messages[63],
    parts: [
      ...messages[63].parts.slice(0, -1),
      textPart(
        'stream-selected-tail',
        Array(20).fill('Streaming while selecting across the process boundary.').join('\n\n'),
      ),
      messages[63].parts.at(-1),
    ],
  };
  emit(messages[63]);
  await frames();
  assert.equal(
    await streaming.evaluate((node) => node.scrollTop),
    selectedReading,
    'A selection starting outside the process pauses following when it extends into the process',
  );
  assert.ok(
    await page.evaluate(() => {
      const selection = getSelection();
      return (
        selection.anchorNode === window.processSelection.outside &&
        selection.anchorOffset === 0 &&
        selection.focusNode === window.processSelection.inside &&
        selection.focusOffset === window.processSelection.inside.textContent.length
      );
    }),
    'Streaming preserves the original selection boundary nodes',
  );
  await page.evaluate(() => {
    const outside = window.processSelection.outside;
    getSelection().setBaseAndExtent(outside, 0, outside, outside.textContent.length);
  });
  messages[63] = {
    ...messages[63],
    execution: { ...messages[63].execution, usage: { ...zeroUsage, output_tokens: 18 } },
  };
  emit(messages[63]);
  await frames();
  assert.ok(
    await streaming.evaluate((node) => node.scrollHeight - node.clientHeight - node.scrollTop <= 1),
    'A selection wholly outside the process does not block its tail-following state',
  );
  await page.evaluate(() => getSelection().removeAllRanges());
  assert.equal(
    await page
      .locator('#message-row-63 .thought-block')
      .last()
      .evaluate((node) => node.hasAttribute('data-expanded')),
    true,
    'A live tail thought opens in a scrolling viewport',
  );
  await page.locator('#message-row-63 .thought-block .disclosure-trigger').last().press('Enter');
  await page.waitForFunction(
    () =>
      !document
        .querySelector('#message-row-63 .process-window')
        .getAnimations({ subtree: true })
        .some(
          (animation) =>
            animation.effect.getComputedTiming().iterations !== Infinity &&
            (animation.playState === 'running' || animation.pending),
        ),
  );
  await frames();
  assert.equal(
    await page
      .locator('#message-row-63 .thought-block')
      .last()
      .evaluate((node) => node.hasAttribute('data-expanded')),
    false,
    'Keyboard collapse during live thinking stays closed',
  );
  const keyboardReading = await streaming.evaluate((node) => node.scrollTop);
  const collapsedThought = messages[63].parts.at(-1);
  messages[63] = {
    ...messages[63],
    parts: [
      ...messages[63].parts.slice(0, -1),
      {
        ...collapsedThought,
        body: { ...collapsedThought.body, text: `${collapsedThought.body.text} more` },
      },
    ],
    execution: { ...messages[63].execution, usage: { ...zeroUsage, output_tokens: 19 } },
  };
  emit(messages[63]);
  await frames();
  assert.equal(
    await page
      .locator('#message-row-63 .thought-block')
      .last()
      .evaluate((node) => node.hasAttribute('data-expanded')),
    false,
    'Later reasoning does not reopen a manually collapsed thought',
  );
  assert.equal(
    await streaming.evaluate((node) => node.scrollTop),
    keyboardReading,
    'Keyboard disclosure activation pauses following without confusing it with restored state',
  );
  await page.locator('#message-input').focus();
  await reveal(79);
  await page.locator('#message-row-63').waitFor({ state: 'detached' });
  messages[63] = {
    ...messages[63],
    parts: [...messages[63].parts, textPart('stream-answer', '屏外完成后的最终回复。')],
    execution: {
      ...messages[63].execution,
      kind: 'finished',
      finished_at: new Date().toISOString(),
      result: { kind: 'stopped', reason: 'end_turn' },
    },
  };
  emit(messages[63]);
  await reveal(63);
  assert.equal(
    await page.locator('#message-row-63 .message-status').getAttribute('aria-expanded'),
    'false',
    'A process completed offscreen collapses on remount, including a manual running open choice',
  );
  assert.equal(
    await page.locator('#message-row-63 [data-retained] [data-part="stream-answer"]').innerText(),
    '屏外完成后的最终回复。',
  );
  await frames();
  const finishedGap = await slot(63).evaluate(
    (node) => node.getBoundingClientRect().height - node.firstElementChild.getBoundingClientRect().height,
  );
  assert.ok(finishedGap <= 1, 'A finished process releases its previous message shell height');
  assert.deepEqual(errors, []);
  assert.deepEqual(
    await page.evaluate(() => window.scrollErrors),
    [],
    'Layout observers do not trigger browser errors',
  );
  console.log(
    `Message virtualization (${mounted}/80 mounted), measured process heights, disclosures, process scroll restoration, focus and selection retention pass.`,
  );
} finally {
  await browser.close();
}
