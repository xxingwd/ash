import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  makeMessage,
  makeBranch,
  textPart,
  makeSession,
  mockRpc,
  setTheme,
  waitForApp,
  zeroUsage,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [],
  calls = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = { id: 'history-project', name: '历史检查', directory: '/fixture/history', archived: false };
const session = makeSession('history-session', project.id);
const short = makeSession('short-session', project.id, { title: '短会话' });
function entry(index, sessionId = session.id) {
  const user = index % 2 === 0;
  return makeMessage(
    `${sessionId}-${index}`,
    sessionId,
    [
      textPart(
        `text-${index}`,
        user
          ? `用户输入 ${index}\n**保留原样**\n第二行`
          : `回复 ${index}\n\n这是一段历史内容，用于检查向上展开后阅读位置保持不变。\n\n继续查看更早的记录。`,
      ),
    ],
    {
      parent_id: index ? `${sessionId}-${index - 1}` : null,
      ...(user
        ? {
            role: 'user',
            execution: null,
            queue_order: String(index + 1),
            queue: { kind: 'claimed', by: `${sessionId}-${index + 1}` },
          }
        : {}),
    },
  );
}
const history = Array.from({ length: 105 }, (_, index) => entry(index));
let registration = 0,
  detailSubscription;
await page.addInitScript(
  ({ project, session }) =>
    localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id })),
  { project, session },
);
const sockets = await mockRpc(page, (call) => {
  calls.push(call.method);
  if (call.method === 'initialize') return { protocol_version: 11, instance_id: 'fixture-instance' };
  if (call.method === 'model/list') return { current: '', choices: [] };
  if (call.method === 'subscription/unsubscribe') return null;
  if (call.method === 'subscription/subscribe') {
    const scope = call.params.scope,
      id = String(++registration);
    if (scope.kind === 'session' && scope.session_id === session.id) detailSubscription = id;
    return {
      subscription_id: id,
      snapshot: {
        scope,
        projects: scope.kind === 'projects' ? [project] : [],
        sessions: scope.kind === 'projects' ? [] : [session, short],
        messages:
          scope.kind !== 'session' ? [] : scope.session_id === session.id ? history : [entry(0, short.id)],
        branches:
          scope.kind === 'session'
            ? [
                makeBranch(
                  scope.session_id,
                  scope.session_id === session.id ? history.at(-1).id : `${short.id}-0`,
                ),
              ]
            : [],
        history:
          scope.kind === 'session'
            ? {
                range_id: `history-${id}`,
                branch_id: `${scope.session_id}-branch`,
                start_depth: 0,
                path_head: scope.session_id === session.id ? history.at(-1).id : `${short.id}-0`,
                message_ids: (scope.session_id === session.id ? history : [entry(0, short.id)]).map(
                  (message) => message.id,
                ),
                before: null,
                after: null,
              }
            : null,
      },
    };
  }
  throw new Error(`Unexpected RPC: ${call.method}`);
});
const frames = () =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const count = (value) =>
  page.waitForFunction(
    (n) => Number(document.querySelector('#conversation .conversation-list')?.dataset.messageCount) === n,
    value,
  );
const visibleReading = (host) => {
  const node = [...host.querySelectorAll('.conversation-step')].find(
    (node) => node.getBoundingClientRect().bottom > host.getBoundingClientRect().top,
  );
  return {
    message: node.closest('[data-message]').dataset.message,
    top: node.getBoundingClientRect().top,
    scrollTop: host.scrollTop,
  };
};
async function checkAnchor() {
  await frames();
  const anchor = await page.evaluate(() => ({
    connected: window.historyAnchor.node.isConnected,
    top: window.historyAnchor.node.getBoundingClientRect().top,
    expected: window.historyAnchor.top,
    scrollTop: document.querySelector('#conversation').scrollTop,
  }));
  assert.ok(
    anchor.connected && Math.abs(anchor.top - anchor.expected) < 1,
    `Prepending history preserves the same visible Step and its position: ${JSON.stringify(anchor)}`,
  );
}
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await page.locator('.app-shell').waitFor();
  await waitForApp(page);
  await count(40);
  await frames();
  assert.equal(
    await page.locator('#conversation .conversation-list').getAttribute('data-first-message'),
    'history-session-65',
  );
  assert.equal(
    await page.locator('#message-history-session-104 .prose').innerText(),
    '用户输入 104\n**保留原样**\n第二行',
  );
  for (const theme of ['light', 'dark']) {
    await setTheme(page, theme);
    for (const width of [1440, 375, 320]) {
      await page.setViewportSize({ width, height: 960 });
      await frames();
      const alignment = await page.locator('#message-history-session-104 .step-content').evaluate((node) => {
        const bubble = node.getBoundingClientRect(),
          composer = document.querySelector('.composer').getBoundingClientRect();
        return {
          right: Math.abs(bubble.right - composer.right),
          width: bubble.width / composer.width,
          radius: getComputedStyle(node).borderRadius,
          whitespace: getComputedStyle(node.querySelector('.prose')).whiteSpace,
        };
      });
      assert.ok(
        alignment.right < 1,
        'User input aligns to the actual right edge of the reading column and composer',
      );
      assert.ok(alignment.width <= 0.901);
      assert.equal(alignment.radius, '8px');
      assert.equal(alignment.whitespace, 'pre-wrap');
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    }
  }
  await page.setViewportSize({ width: 1440, height: 960 });
  await frames();
  await page.evaluate(() => {
    const host = document.querySelector('#conversation');
    host.scrollTop = 80;
    const node = [...host.querySelectorAll('.conversation-step')].find(
      (node) => node.getBoundingClientRect().bottom > host.getBoundingClientRect().top,
    );
    window.historyAnchor = { node, top: node.getBoundingClientRect().top };
    host.dispatchEvent(new Event('scroll'));
    for (let index = 0; index < 5; index++)
      host.dispatchEvent(new WheelEvent('wheel', { deltaY: -10, bubbles: true }));
  });
  await count(80);
  await checkAnchor();
  assert.equal(
    await page.locator('#conversation .conversation-list').getAttribute('data-first-message'),
    'history-session-25',
  );
  for (const socket of sockets)
    socket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'event',
        params: {
          subscription_id: detailSubscription,
          event: { kind: 'message_baseline', range_id: 'fixture-live', message: entry(105) },
        },
      }),
    );
  for (const socket of sockets)
    socket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'event',
        params: {
          subscription_id: detailSubscription,
          event: { kind: 'branch', branch: makeBranch(session.id, `${session.id}-105`) },
        },
      }),
    );
  history.push(entry(105));
  await count(81);
  await checkAnchor();
  await page.getByRole('button', { name: '更早的记录', exact: true }).evaluate((node) => node.click());
  await count(106);
  await checkAnchor();
  assert.equal(await page.getByRole('button', { name: '更早的记录', exact: true }).count(), 0);
  assert.equal(
    await page.locator('#conversation .conversation-list').getAttribute('data-first-message'),
    'history-session-0',
  );
  const readingBeforeSwitch = await page.locator('#conversation').evaluate(visibleReading);
  await page.locator('.session-row[data-session="short-session"]').first().click();
  await count(1);
  assert.equal(await page.getByRole('button', { name: '更早的记录', exact: true }).count(), 0);
  await page.locator('.session-row[data-session="history-session"]').first().click();
  await count(106);
  await frames();
  assert.deepEqual(
    await page.locator('#conversation').evaluate(visibleReading),
    readingBeforeSwitch,
    'Switching back restores the visible message and position',
  );
  await page.reload();
  await page.locator('.app-shell').waitFor();
  await waitForApp(page);
  await count(40);
  await frames();
  const viewport = page.locator('#conversation');
  const thumb = page.locator('#conversation > .scroll-overlay > .scroll-track .scroll-thumb');
  const thumbBox = await thumb.boundingBox();
  const viewportBox = await viewport.boundingBox();
  const pointerX = thumbBox.x + thumbBox.width / 2;
  const pointerY = viewportBox.y + thumbBox.height / 2 + 1;
  const retained = await page.locator('#message-history-session-66 .conversation-step').elementHandle();
  await page.mouse.move(pointerX, thumbBox.y + thumbBox.height / 2);
  await page.mouse.down();
  for (const y of [pointerY, pointerY + 1, pointerY, viewportBox.y - 50, viewportBox.y - 40, pointerY]) {
    await page.mouse.move(pointerX, y);
    await frames();
    assert.equal(
      Number(await viewport.locator('.conversation-list').getAttribute('data-message-count')),
      40,
      'Dragging near the top defers history expansion until release',
    );
    const current = await thumb.boundingBox();
    assert.ok(
      Math.abs(current.y + current.height / 2 - Math.max(viewportBox.y + current.height / 2, y)) < 1,
      'The thumb stays under the pointer throughout the drag',
    );
  }
  await viewport.evaluate((host) => {
    const node = [...host.querySelectorAll('.conversation-step')].find(
      (node) => node.getBoundingClientRect().bottom > host.getBoundingClientRect().top,
    );
    window.historyAnchor = { node, top: node.getBoundingClientRect().top };
  });
  await page.mouse.up();
  await count(80);
  await checkAnchor();
  assert.ok(await retained.evaluate((node) => node.isConnected), 'History expansion retains existing Steps');
  await frames();
  assert.equal(
    Number(await viewport.locator('.conversation-list').getAttribute('data-message-count')),
    80,
    'Releasing the thumb expands only one page',
  );

  await page.reload();
  await waitForApp(page);
  await count(40);
  await frames();
  const streamingThumb = await thumb.boundingBox();
  await page.mouse.move(
    streamingThumb.x + streamingThumb.width / 2,
    streamingThumb.y + streamingThumb.height / 2,
  );
  await page.mouse.down();
  const beforeAppend = await viewport.evaluate((host) => host.scrollTop);
  const appended = entry(106);
  appended.parts[0].body.text = Array(40).fill('拖动期间的新回复不应抢走阅读位置。').join('\n\n');
  for (const socket of sockets)
    socket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'event',
        params: {
          subscription_id: detailSubscription,
          event: { kind: 'message_baseline', range_id: 'fixture-live', message: appended },
        },
      }),
    );
  for (const socket of sockets)
    socket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'event',
        params: {
          subscription_id: detailSubscription,
          event: { kind: 'branch', branch: makeBranch(session.id, `${session.id}-106`) },
        },
      }),
    );
  await count(41);
  await frames();
  assert.equal(
    await viewport.evaluate((host) => host.scrollTop),
    beforeAppend,
    'Grabbing the thumb immediately pauses following, even before moving',
  );
  await page.mouse.move(
    streamingThumb.x + streamingThumb.width / 2,
    streamingThumb.y + streamingThumb.height / 2 - 1,
  );
  await frames();
  const afterMove = await viewport.evaluate((host) => host.scrollTop);
  assert.ok(
    afterMove < beforeAppend && beforeAppend - afterMove < 100,
    'A small pointer movement after content grows keeps scrolling from the current position',
  );
  await page.mouse.up();

  await page.reload();
  await waitForApp(page);
  await count(40);
  await page.evaluate(async () => {
    const { actions } = await import('/src/actions.ts');
    const { ui } = await import('/src/store.ts');
    if (!ui.opened) throw new Error('没有打开的会话');
    actions.jumpToMessage('history-session-0', { paneId: 'primary', view: ui.opened });
  });
  await page.locator('#message-history-session-0 .conversation-step').waitFor();
  await frames();
  assert.ok(
    await page.locator('#message-history-session-0 .conversation-step').evaluate((node) => {
      const rect = node.getBoundingClientRect(),
        host = document.querySelector('#conversation').getBoundingClientRect();
      return rect.top >= host.top && rect.bottom <= host.bottom;
    }),
    'Jumping to an older entry reveals it before scrolling',
  );
  assert.ok(
    calls.every((method) => !/session\/(content|pending)/.test(method)),
    'History uses the observation page interface without obsolete collection endpoints',
  );
  assert.deepEqual(errors, []);
  console.log(
    'Original user input, history expansion, scrollbar dragging, concurrent replies, stable reading anchors, session switching and older-entry navigation pass.',
  );
} finally {
  await browser.close();
}
